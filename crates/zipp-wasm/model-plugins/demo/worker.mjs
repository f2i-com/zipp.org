// HOST code. Python plugins never get to supply these import URLs or this worker.
import init,* as zipp from '../../dist/all/zipp_wasm.js';
import {createRuntime} from '../../gpu-lab/src/runtime.mjs';
import {PluginRegistry,ModelSession,FileMapSource,downloadPluginSource,fetchBytes,readJSON,
        ggufSupport,openGGUF,WeightStore,CachedDecoder,resolveLimits} from '../src/index.mjs';
const root=new URL('../',import.meta.url);let running=false,pendingApproval=null;
const progress=message=>self.postMessage({type:'progress',message});
// The module of the regular Python build, once however many ask for it.
let engineModule=null;
const loadEngine=()=>engineModule??=init();
/** What any GGUF model needs and takes a while: the engine and its Python runtime. No plugin and no file is read. */
async function warmUp(){try{await Promise.all([ggufSupport(),loadEngine()]);zipp.prewarmPython?.();}catch{/* the run says what is missing */}}
async function builtInSource(selection,localModelEntries=null){
  const id=selection==='bigram'?'org.zipp.bigram':selection==='gpt-neo'?'org.zipp.gpt-neo':'org.zipp.tiny-causal';
  const catalogueSource=new FileMapSource(new Map([['catalog.v1.json',await fetchBytes(new URL('catalog.v1.json',root),{maxBytes:65536})]]));
  const catalogue=await readJSON(catalogueSource,'catalog.v1.json',65536);
  if(catalogue.version!==1||!Array.isArray(catalogue.plugins))throw Error('Unsupported catalogue');
  const choice=catalogue.plugins.find(p=>p.id===id);if(!choice)throw Error('Bundled plugin missing');
  // Known host-owned catalogue URLs only. downloadPluginSource validates hashes
  // and same-origin source fetches; no model field can cause this call.
  const manifestPath=selection==='bigram'?'plugins/bigram/plugin.json':selection==='gpt-neo'?'plugins/gpt-neo/plugin.json':'plugins/tiny-causal/plugin.json';
  if(choice.manifest!==manifestPath)throw Error('Unexpected catalogue entry');
  const plugin=await downloadPluginSource(new URL(manifestPath,root),choice.sha256);
  // Mixed mode downloads architecture support only. The checkpoint is supplied
  // by the user and never fetched from model metadata or a remote registry.
  if(localModelEntries!==null)return {pluginSource:plugin,modelSource:new FileMapSource(localModelEntries),expectedHash:choice.sha256};
  const modelRoot=new URL(`examples/${selection}/`,root),entries=new Map();
  for(const path of ['model.json','weights.safetensors'])entries.set(path,await fetchBytes(new URL(path,modelRoot),{maxBytes:4*1024*1024}));
  return {pluginSource:plugin,modelSource:new FileMapSource(entries),expectedHash:choice.sha256};
}
// ---- GGUF: a checkpoint that describes itself, read where it lies ----

const GB=1024*1024*1024;
// A GGUF checkpoint is gigabytes and its tensors are tens of millions of
// values; every default here is sized for a model a page can hold, so a host
// that means to read one raises them deliberately.
const GGUF_LIMITS={maxModelFileBytes:32*GB,maxModelBytes:32*GB,maxDecodedBytes:4*GB,
  maxBoundInputBytes:4*GB,maxTensorElements:2**31,maxDimension:1<<21,maxTensors:4096,
  maxNodes:8192,maxContext:4096};
const GGUF_COMPUTE={maxNodes:8192,maxElements:4194304,maxInputElements:200_000_000,
  // Every carried cache counts as an output even though none is read back;
  // 28 layers of keys and values at this context is far past the default.
  // The logical bytes are every node's as if none were fused or freed, which
  // for a chunk of a prompt is several times what the device ever holds.
  maxOutputElements:200_000_000,maxLogicalBytes:8*GB,maxWork:200_000_000_000,
  maxDimension:1<<21,maxSessions:4,maxStepsPerRun:64,
  // WebGL2 holds every tensor in a texture, so the model's own size has to fit
  // this budget; the default is sized for a page-sized model.
  maxWebGLTextureBytes:2*GB};
// Which architecture this lab has a plugin for. A checkpoint naming anything
// else is refused by name rather than run with the wrong arithmetic.
const GGUF_PLUGINS={qwen3:{id:'org.zipp.qwen3',manifest:'plugins/qwen3/plugin.json'}};
// How far back a repetition penalty looks. llama.cpp's default, and long
// enough to catch a repeating phrase without penalising ordinary grammar.
const REPETITION_WINDOW=64;
// Positions the caches hold. On WebGPU a step reads only those written so far,
// so a longer cache costs memory (230 KB a position for Qwen3-0.6B) and no
// time; elsewhere every step reads all of it.
const GGUF_CONTEXT={webgpu:1024};

/**
 * The last GGUF model that ran, still open: the page keeps this Worker for it,
 * and its next run needs nothing read, uploaded or compiled again. What its
 * caches hold of the next prompt is not run again either.
 */
let kept=null;
const isKept=(file,backend)=>kept&&kept.backend===backend&&kept.file.name===file.name&&kept.file.size===file.size&&kept.file.lastModified===file.lastModified;
function closeGguf(model){
  try{model.decoder?.dispose();}catch{}
  try{model.runtime?.dispose();}catch{}
  try{model.store?.dispose();}catch{}
  try{model.engine?.dispose();}catch{}
}
async function runGguf(data){
  if(!isKept(data.ggufFile,data.backend)){
    if(kept){closeGguf(kept);kept=null;}
    kept=await loadGguf(data);
  }
  self.postMessage({type:'info',info:kept.info});
  // A run that failed leaves nothing worth keeping.
  try{await generateGguf(kept,data);}catch(error){closeGguf(kept);kept=null;throw error;}
}
/** Opens the model a GGUF file describes: {decoder, tokenizer, …}, for as many runs as are asked for. */
async function loadGguf(data){
  const model={file:data.ggufFile,backend:data.backend};
  // A GPU takes a while to answer, in which the file's header can be read.
  const starting=createRuntime({backend:data.backend,
    wasmUrl:new URL('../../gpu-lab/wasm/kernels.wasm',import.meta.url),limits:GGUF_COMPUTE});
  starting.catch(()=>{});
  try{return await readGguf(model,data,starting);}
  catch(error){
    model.runtime??=await starting.catch(()=>null);
    closeGguf(model);throw error;
  }
}
async function readGguf(model,data,starting){
  // The GGUF reader is a separate WebAssembly module and an optional one.
  const support=await ggufSupport();
  if(!support.available)throw Error(`GGUF support is not present (${support.reason}). ${support.remedy}`);
  progress('Reading the checkpoint header…');
  const limits=resolveLimits(GGUF_LIMITS);
  // A File is read by range. Nothing loads the whole checkpoint, here or anywhere.
  const source=new FileMapSource(new Map([['model.gguf',data.ggufFile]]),{maxTotalBytes:32*GB});
  const index=await openGGUF(source,'model.gguf',support.module,limits);
  const metadata=index.metadata();
  const architecture=metadata['general.architecture'];
  const known=GGUF_PLUGINS[architecture];
  if(!known)throw Error(`This checkpoint is ${architecture}; this lab has no plugin for that architecture yet.`);
  // The Qwen3 plugin projects to logits through the tied token embedding. The
  // larger Qwen3 models (8B and up) carry their own output.weight instead, and
  // running one through the tied path gives plausible-looking wrong logits.
  if(index.tensors.has('output.weight'))
    throw Error('This checkpoint has a separate output.weight (untied embeddings); the Qwen3 plugin supports tied embeddings only.');

  progress(`Downloading ${known.id} architecture support…`);
  const catalogueSource=new FileMapSource(new Map([['catalog.v1.json',await fetchBytes(new URL('catalog.v1.json',root),{maxBytes:65536})]]));
  const catalogue=await readJSON(catalogueSource,'catalog.v1.json',65536);
  const choice=catalogue.plugins.find(entry=>entry.id===known.id);
  if(!choice||choice.manifest!==known.manifest)throw Error('Catalogue has no entry for that architecture');
  const plugin=await new PluginRegistry().install(
    await downloadPluginSource(new URL(known.manifest,root),choice.sha256),
    {approve:()=>true,expectedHash:choice.sha256});

  progress('Starting the Python engine…');
  await loadEngine();
  const engine=model.engine=new zipp.Engine();
  const store=model.store=new WeightStore([index],limits);
  engine.setSyncHostCapabilities([]);
  engine.setInstructionBudget(limits.instructionBudget);
  engine.initPythonProject({...plugin.files},plugin.entry,[]);
  const call=(name,args)=>{engine.renewInstructionBudget();return JSON.parse(engine.pythonCall(name,args));};

  const tokenizer=index.tokenizer();
  const config=call('zipp_model_config',[JSON.stringify(metadata),JSON.stringify(tokenizer.vocab_size)]);
  const described=call('zipp_model_describe',[JSON.stringify(config)]);
  const runtime=model.runtime=await starting;
  const context=Math.min(GGUF_CONTEXT[runtime.info().backend]??256,described.max_context);

  progress('Binding weights — quantized ones stay in their block format…');
  // Every layer of the model, over one position or a chunk of a prompt.
  const graph=tokens=>call('zipp_model_decode_stage',[config,context,null,null,null,tokens].map(value=>JSON.stringify(value)));
  const decoder=model.decoder=await CachedDecoder.open({runtime,weights:store,limits,graph,expect:tokenizer.encode(data.prompt).length});
  const plan=decoder.plan;
  let blocks=0,floats=0;
  for(const node of plan.program.nodes){
    if(node.op!=='input'||!node.data)continue;
    if(node.dtype)blocks+=node.data.length;else floats+=node.data.byteLength??node.data.length*4;
  }
  model.tokenizer=tokenizer;model.context=context;
  model.info={
    architecture,name:metadata['general.name']??architecture,
    family:described.family,vocabSize:described.vocab_size,context,
    residentMB:Number(((blocks+floats)/1048576).toFixed(0)),
    quantizedMB:Number((blocks/1048576).toFixed(0)),
    asFloat32MB:Number((plan.program.nodes.reduce((sum,n)=>
      sum+(n.op==='input'&&n.data?(n.dtype?n.data.length/144*256:n.data.length):0),0)*4/1048576).toFixed(0)),
    tokenizer:{pre:tokenizer.pre,vocab:tokenizer.vocab_size},
    backend:runtime.info().backend,compute:runtime.info()};
  return model;
}
async function generateGguf({decoder,runtime,tokenizer,context},data){
  const prompt=[...tokenizer.encode(data.prompt)],held=decoder.tokens;
  if(!prompt.length)throw Error('The prompt is empty once tokenized.');
  if(prompt.length>=context)throw Error(`The prompt is ${prompt.length} tokens and this cache holds ${context}.`);
  // How much of it the last run left in the caches.
  let reused=0;while(reused<prompt.length-1&&held[reused]===prompt[reused])reused++;
  const generated=[];
  // Greedy decoding on a 0.6B model repeats a phrase forever; the tail cut
  // off and a penalty on what has just been said is what stops that, and
  // it is the model's quality being sampled rather than anything about the
  // backend. The window is the last 64 tokens, as llama.cpp defaults to.
  const run=decoder.generate(prompt,{maxNewTokens:data.maxNewTokens,stop:[tokenizer.eos],
    temperature:data.temperature??0,topK:data.topK??0,topP:data.topP??1,
    repetitionPenalty:data.repetitionPenalty??1,penaltyWindow:REPETITION_WINDOW,
    // Between chunks the page hears from the run, or a long prompt on a CPU looks hung.
    between:()=>{if(decoder.position<prompt.length)progress(`Reading the prompt: ${decoder.position} of ${prompt.length} tokens…`);}});
  const began=performance.now();let first=null,last=began,finishReason;
  for(;;){
    const {value,done}=await run.next();
    if(done){finishReason=value;break;}
    last=performance.now();first??=last;
    generated.push(...value.tokens);
    self.postMessage({type:'token',text:tokenizer.decode(Uint32Array.from(generated)),
      count:generated.length,backend:runtime.info().backend});
  }
  const promptMs=(first??performance.now())-began;
  // The prompt is timed apart: it runs in chunks. A GPU gives several tokens
  // at a time, so the speed is all those after the first over all their time.
  const each=generated.length>1?(last-first)/(generated.length-1):promptMs;
  self.postMessage({type:'done',result:{text:tokenizer.decode(Uint32Array.from(generated)),tokens:generated,
    finishReason,promptTokens:prompt.length,...(reused?{promptReused:reused}:{}),promptMs:Number(promptMs.toFixed(1)),
    msPerToken:Number(each.toFixed(1)),
    tokensPerSecond:Number((1000/each).toFixed(1)),
    backend:'prepared decode'}});
}

// An unpinned checkpoint's digests are only known here, after the folder has
// been read; the page decides with them in hand.
function askApproval(identity){
  return new Promise(resolve=>{pendingApproval=resolve;self.postMessage({type:'approve',identity});});
}
self.onmessage=async({data})=>{
  if(data.type==='approved'){const resolve=pendingApproval;pendingApproval=null;resolve?.(data.ok===true);return;}
  if(data.type==='warm'){if(!running)await warmUp();return;}
  if(running||data.type!=='run')return;running=true;
  let session=null,runtime=null;
  try{
    if(data.selection==='gguf'){await runGguf(data);return;}
    if(!['tiny-char','bigram','local','catalogue-local','hf-checkpoint'].includes(data.selection))throw Error('Unknown source selection');
    if(data.selection==='catalogue-local'&&!['tiny-causal','bigram'].includes(data.cataloguePlugin))throw Error('Unknown catalogue architecture');
    if(data.selection==='hf-checkpoint'&&data.cataloguePlugin!=='gpt-neo')throw Error('Only the gpt-neo plugin reads a checkpoint folder');
    progress(data.selection==='local'?'Reading explicitly supplied local assets…':['catalogue-local','hf-checkpoint'].includes(data.selection)?'Downloading approved architecture source only; using your local checkpoint…':'Downloading approved same-origin example assets…');
    const catalogueSelection=data.selection==='catalogue-local'?(data.cataloguePlugin==='bigram'?'bigram':'tiny-char'):data.selection==='hf-checkpoint'?'gpt-neo':data.selection;
    const inputs=data.selection==='local'?{pluginSource:new FileMapSource(data.pluginEntries),modelSource:new FileMapSource(data.modelEntries)}:await builtInSource(catalogueSelection,['catalogue-local','hf-checkpoint'].includes(data.selection)?data.modelEntries:null);
    const registry=new PluginRegistry();
    const plugin=await registry.install(inputs.pluginSource,{approve:()=>true,expectedHash:inputs.expectedHash});
    progress('Initializing the Python-enabled ZIPP engine and compute backend…');
    // dist/all is the regular Python build, NOT the trusted-code interop build.
    await loadEngine();
    // A real checkpoint is deeper and heavier than the bundled fixtures, and the
    // compute runtime keeps its own budget: both have to admit the graph.
    runtime=await createRuntime({backend:data.backend,wasmUrl:new URL('../../gpu-lab/wasm/kernels.wasm',import.meta.url),
      limits:{maxNodes:4096,maxWork:2_000_000_000}});
    const open={source:inputs.modelSource,plugin,engineFactory:()=>new zipp.Engine(),runtime};
    if(data.selection==='hf-checkpoint'){
      progress('Reading the checkpoint folder and hashing what it contains…');
      session=await ModelSession.openNative({...open,approve:askApproval});
    }else{
      session=await ModelSession.open(open);
    }
    self.postMessage({type:'info',info:{...session.info,compute:runtime.info()}});
    const result=await session.generate(data.prompt,{maxNewTokens:data.maxNewTokens,temperature:0,onToken:token=>self.postMessage({type:'token',...token})});
    session.dispose();session=null;runtime.dispose();runtime=null;
    self.postMessage({type:'done',result});
  }catch(error){self.postMessage({type:'error',code:error.code||'MODEL',message:String(error.message||error)});}
  finally{try{session?.dispose();}catch{}try{runtime?.dispose();}catch{}running=false;}
};
