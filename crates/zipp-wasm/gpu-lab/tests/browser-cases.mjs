import {createRuntime} from '../src/runtime.mjs';
import {opCases, mlpTrainingStep, mlpSessionProgram, dropoutSessionProgram, embeddingSessionProgram, seeded} from './ml-cases.mjs';
import {llmCases, exactMatmuls, rowProducts, layerSession, decodeSession, generationCases, selfFedSession} from './llm-cases.mjs';
import {decodeQ4K, Q4_K_BLOCK, Q4_K_BYTES} from '../src/quant.mjs';
const input=(id,data,shape=[data.length])=>({id,op:'input',shape,data});
const program=nodes=>({version:1,nodes,outputs:[{name:'result',id:nodes.length-1}]});
function cases(){
  const result=[];
  for(const length of [1,3,63,64,65,129,1025]) {
    const a=Array.from({length},(_,i)=>(i%19-9)/3),b=Array.from({length},(_,i)=>(i%7-3)/5);
    result.push([`multiply/add/relu/sum length ${length}`,program([input(0,a),input(1,b),{id:2,op:'mul',a:0,b:1},{id:3,op:'add',a:2,b:0},{id:4,op:'relu',a:3},{id:5,op:'sum',a:4}])]);
  }
  result.push(['rectangular transpose',program([input(0,[1,2,3,4,5,6],[2,3]),{id:1,op:'transpose',a:0}])]);
  result.push(['ReLU gradient including zero',program([input(0,[-2,-0.0,0,1,3]),{id:1,op:'positive',a:0}])]);
  result.push(['scalar-left subtraction',program([input(0,[10],[]),input(1,[1,2,3,4,5]),{id:2,op:'sub',a:0,b:1}])]);
  result.push(['constant fill',program([{id:0,op:'full',shape:[7,9],value:0.125}])]);
  for(const [m,k,n] of [[1,1,1],[2,3,7],[17,13,9]])result.push([`matmul ${m}x${k}x${n}`,program([
    input(0,Array.from({length:m*k},(_,i)=>(i%11-5)*0.125),[m,k]),
    input(1,Array.from({length:k*n},(_,i)=>(i%5-2)*0.25),[k,n]),{id:2,op:'matmul',a:0,b:1}])]);
  for(const [h,w] of [[1,1],[3,5],[32,32]]){
    const data=Array.from({length:h*w},(_,i)=>(i*17%23)<7?1:0),nodes=[input(0,data,[h,w])];
    for(let id=1;id<=8;id++)nodes.push({id,op:'life',a:id-1});
    result.push([`Life torus ${h}x${w}, eight steps`,program(nodes)]);
  }
  // The two matmul shapes a checkpoint needs: a weight stored [N, K], and one
  // that is still Q4_K blocks on the device. Every backend decodes inside its
  // own matmul, so these exercise four separate decoders against the reference.
  for(const [m,k,n] of [[1,256,4],[2,512,7],[3,256,16]]){
    let state=(m*131+k+n)>>>0;const next=()=>(state=(Math.imul(state,1664525)+1013904223)>>>0);
    const w=new Uint8Array((k/Q4_K_BLOCK)*n*Q4_K_BYTES);
    for(let i=0;i<w.length/Q4_K_BYTES;i++){const at=i*Q4_K_BYTES;
      w[at]=next()&0xff;w[at+1]=0x20|(next()&7);w[at+2]=next()&0xff;w[at+3]=0x18|(next()&7);
      for(let j=4;j<Q4_K_BYTES;j++)w[at+j]=next()&0xff;}
    const values=new Float32Array(k*n);decodeQ4K(w,0,values.length,values);
    const a=Array.from({length:m*k},(_,i)=>((i*37)%19)/16-0.5);
    const v2=b=>({version:2,nodes:[{id:0,op:'input',shape:[m,k],data:a},b,{id:2,op:'matmul',a:0,b:1,transposed:true}],
      outputs:[{name:'result',id:2}]});
    result.push([`transposed matmul ${m}x${k}x${n}`,v2({id:1,op:'input',shape:[n,k],data:values})]);
    result.push([`Q4_K matmul ${m}x${k}x${n}`,v2({id:1,op:'input',shape:[n,k],dtype:'q4_k',data:w})]);
  }
  return [...result,...opCases(),...llmCases()];
}
/** Largest |actual - expected| over every named output; throws past a float32 GPU tolerance.
 * `exact`: the same float32 bits, a zero's sign included (integer-exact and selecting operations). */
function compare(actual,expected,tolerance=2e-4,exact=false){
  let worst=0;
  for(const name of Object.keys(expected.outputs)){
    const a=actual.outputs[name]?.data,b=expected.outputs[name].data;
    if(!a||a.length!==b.length)throw Error(`Wrong result length for ${name}`);
    for(let i=0;i<a.length;i++){
      const delta=Math.abs(a[i]-b[i]);worst=Math.max(worst,delta);
      if(exact?!Object.is(a[i],b[i]):(!Number.isFinite(a[i])||delta>tolerance+tolerance*Math.abs(b[i])))throw Error(`Mismatch in ${name} at ${i}: ${a[i]} versus ${b[i]}`);
    }
  }
  return worst;
}
/**
 * A prepared dropout MLP (masks drawn on the device by `uniform`, a fresh one
 * per step) run for six steps on `runtime` and on cpu-js: the masks must be
 * the same bits, the losses and parameters within the float32 tolerance.
 */
async function dropoutSession(runtime,reference){
  const spec=dropoutSessionProgram(),batches=spec.batches(6),out={};
  for(const [key,rt] of [['actual',runtime],['expected',reference]]){
    const session=await rt.prepare(spec.program,{resident:spec.resident});
    try{
      const run=await session.run(batches,{readback:['loss','noise']});
      out[key]={steps:run.steps,params:(await session.download(spec.resident)).outputs};
    }finally{session.dispose();}
  }
  let worst=0;const masks=new Set();
  out.expected.steps.forEach((s,i)=>{
    const a=out.actual.steps[i].outputs;
    compare({outputs:{noise:a.noise}},{outputs:{noise:s.outputs.noise}},0,true);
    worst=Math.max(worst,compare({outputs:{loss:a.loss}},{outputs:{loss:s.outputs.loss}}));
    masks.add(Array.from(a.noise.data,v=>v>0?1:0).join(''));
  });
  if(masks.size!==batches.length)throw Error(`Dropout masks repeat across steps (${masks.size} distinct of ${batches.length})`);
  return Math.max(worst,compare({outputs:out.actual.params},{outputs:out.expected.params}));
}
/**
 * A prepared version-4 session (embedding lookup by a fed index, a last-token
 * slice, a column slice, and their gradients through slice_scatter and
 * index_add) for six steps on `runtime` and on cpu-js: the first step's
 * looked-up rows are the same bits, the losses and weights within tolerance.
 */
async function embeddingSession(runtime,reference){
  const spec=embeddingSessionProgram(),batches=spec.batches(6),out={};
  for(const [key,rt] of [['actual',runtime],['expected',reference]]){
    const session=await rt.prepare(spec.program,{resident:spec.resident});
    try{
      const run=await session.run(batches,{readback:['loss','rows']});
      out[key]={steps:run.steps,params:(await session.download(spec.resident)).outputs};
    }finally{session.dispose();}
  }
  compare({outputs:{rows:out.actual.steps[0].outputs.rows}},{outputs:{rows:out.expected.steps[0].outputs.rows}},0,true);
  let worst=0;
  out.expected.steps.forEach((s,i)=>{worst=Math.max(worst,compare({outputs:out.actual.steps[i].outputs},{outputs:s.outputs}));});
  return Math.max(worst,compare({outputs:out.actual.params},{outputs:out.expected.params}));
}
/**
 * A cached decode on `runtime` and on cpu-js: one token a step (one session
 * run each, then several in one run, whose caches must be read back as each
 * step left them), a chunk of three, caches stored by head, a cache fed
 * again half way, and writes that are not one-hot.
 */
async function decode(runtime,reference){
  let worst=0;
  for(const options of [{},{byHead:true},{tokens:3},{tokens:3,byHead:true,dim:12},{context:600,layers:1}]){
    const out=[];
    for(const rt of [runtime,reference]){
      const spec=decodeSession(options),session=await rt.prepare(spec.program),got=[];
      const mixed=Float32Array.from({length:spec.context*spec.tokens},(_,i)=>i%7===3?0.5:i%11===2?1:0);
      const again=Float32Array.from({length:spec.context*spec.hidden},(_,i)=>((i*37)%19)/16-0.5);
      const refed=spec.feeds(4);refed.inputs[spec.cacheInputs[1]]=again;
      try{
        for(let step=0;step<2;step++)got.push((await session.run(spec.feeds(step))).outputs);
        got.push(...(await session.run([spec.feeds(2),spec.feeds(3),refed])).steps.map(s=>s.outputs));
        got.push((await session.run(spec.feeds(5,{write:mixed}))).outputs,(await session.run(spec.feeds(6,{write:new Float32Array(mixed.length)}))).outputs);
        got.push((await session.run(spec.feeds(7),{readback:['logits']})).outputs);
      }finally{session.dispose();}
      out.push(got);
    }
    out[0].forEach((outputs,i)=>{
      try{worst=Math.max(worst,compare({outputs},{outputs:out[1][i]}));}
      catch(error){throw Error(`${JSON.stringify(options)} run ${i}: ${error.message}`);}
    });
  }
  return worst;
}
/**
 * Runs submitted before the ones before them are read -- of two sessions in
 * turn, long and short, some reading nothing -- against the same runs each
 * awaited: every bit the same, and the next plain run goes on from them.
 */
async function submitted(runtime){
  const chunk=decodeSession({tokens:3}),one=decodeSession({like:chunk}),got=[];
  const runs=[[chunk,[0,1]],[chunk,[2]],[one,[9,10,11]],[one,[12]],[one,[13,14],[]],[chunk,[5]],[one,[18,19]]].map(([spec,steps,readback])=>[spec,steps.map(s=>spec.feeds(s)),readback]);
  const final=one.feeds(20);
  for(const ahead of [0,1,3]){
    const first=await runtime.prepare(chunk.program,{resident:chunk.caches}),second=await runtime.prepare(one.program,{share:first,resident:one.caches});
    const under=[],results=[],session=spec=>spec===chunk?first:second;
    try{
      for(const [spec,feeds,readback] of runs){
        if(ahead===0){results.push(await session(spec).run(feeds,{readback}));continue;}
        if(under.length>ahead)results.push(await under.shift().result);
        under.push(await session(spec).submit(feeds,{readback}));
      }
      while(under.length)results.push(await under.shift().result);
      results.push(await second.run(final),{steps:[await first.download(chunk.caches)]});
    }finally{second.dispose();first.dispose();}
    got.push(results.map(r=>r.steps.map(s=>s.outputs)));
  }
  const same=(a,b,at)=>{
    if(a instanceof Float32Array){for(let i=0;i<a.length;i++)if(!Object.is(a[i],b[i]))throw Error(`${at}[${i}]: ${a[i]} awaited, ${b[i]} submitted ahead`);if(a.length!==b.length)throw Error(`${at}: length`);return;}
    if(a!==null&&typeof a==='object'){if(Object.keys(a).join()!==Object.keys(b).join())throw Error(`${at}: ${Object.keys(a)} against ${Object.keys(b)}`);for(const k of Object.keys(a))same(a[k],b[k],`${at}.${k}`);return;}
    if(a!==b)throw Error(`${at}: ${a} against ${b}`);
  };
  same(got[0],got[1],'one ahead');same(got[0],got[2],'three ahead');
  return 0;
}
/**
 * A prompt three tokens at a time and then a decode of one, two sessions
 * sharing weights and caches: what each writes the other reads.
 */
async function sharedDecode(runtime,reference){
  let worst=0;
  for(const byHead of [false,true]){
    const out=[];
    for(const rt of [runtime,reference]){
      const chunk=decodeSession({tokens:3,byHead}),one=decodeSession({byHead,like:chunk}),got=[];
      const prompt=await rt.prepare(chunk.program),decode=await rt.prepare(one.program,{share:prompt});
      got.push((await prompt.run(chunk.feeds(0))).outputs,(await prompt.run(chunk.feeds(1))).outputs);
      got.push((await decode.run(one.feeds(6))).outputs,(await prompt.run(chunk.feeds(0,{position:7}))).outputs);
      prompt.dispose();
      got.push((await decode.run(one.feeds(10))).outputs);decode.dispose();
      out.push(got);
    }
    out[0].forEach((outputs,i)=>{worst=Math.max(worst,compare({outputs},{outputs:out[1][i]}));});
  }
  return worst;
}
/** Every output within half a float32 rounding step of the double-precision product, measured by the size of what was added up. */
function nearProduct(name,got,{nodes:[a,w]}){
  const [m,k]=a.shape,n=w.shape[0];
  for(let r=0;r<m;r++)for(let c=0;c<n;c++){let sum=0,size=0;
    for(let i=0;i<k;i++){const v=a.data[r*k+i]*w.data[c*k+i];sum+=v;size+=Math.abs(v);}
    const off=Math.abs(got[r*n+c]-sum)/size;if(!(off<=2**-24))throw Error(`${name} over blocks: [${r}, ${c}] is ${got[r*n+c]}, not ${sum} (${off} of its terms)`);}
}
/**
 * The same product with its weight as blocks, as floats, stored the other way round and through transposes: the same bits,
 * but for one or two rows over blocks on WebGPU, whose scales are applied to sums: those are as near the product as float32 gets.
 */
async function matmulForms(runtime){
  for(const [name,forms] of exactMatmuls()){
    let first=null;
    for(const [form,p] of Object.entries(forms)){
      const got=await runtime.execute(p,{typedOutputs:true});
      if(form==='blocks'&&p.nodes[0].shape[0]<=2&&runtime.impl.llm){nearProduct(name,got.outputs.result.data,forms.decoded);continue;}
      if(first===null)first=got;else try{compare(got,first,0,true);}catch(error){throw Error(`${name}, ${form}: ${error.message}`);}
    }
  }
  return 0;
}
/**
 * Fed inputs a backend may upload by their nonzero values alone: from all
 * zeros to too dense for it, sizes that change from step to step in both
 * directions, a -0, and one filled to its very last value. Bit for bit.
 */
async function sparseFeeds(runtime){
  const rows=300,cols=257,size=rows*cols,most=size>>5;
  const session=await runtime.prepare({version:2,nodes:[{id:0,op:'input',shape:[rows,cols]},{id:1,op:'transpose',a:0}],outputs:[{name:'result',id:1}]},{typedOutputs:true});
  try{
    const feeds=[0,1,700,most-1,most,most+1,5,size,600,0].map((count,f)=>{const x=new Float32Array(size);
      for(let i=0;i<count;i++)x[count===size?i:size-1-Math.floor(i*(size-1)/Math.max(count-1,1))]=((i*7+f)%23)/8-1.375||-0;return x;});
    const check=(outputs,x)=>{const y=outputs.result.data;for(let r=0;r<rows;r++)for(let c=0;c<cols;c++)if(!Object.is(y[c*rows+r],x[r*cols+c]))throw Error(`[${r}, ${c}]: ${y[c*rows+r]} versus ${x[r*cols+c]}`);};
    for(const x of feeds)check((await session.run({inputs:{0:x}})).outputs,x);
    (await session.run(feeds.map(x=>({inputs:{0:x}})))).steps.forEach((s,i)=>check(s.outputs,feeds[i]));
    if(runtime.impl.sparseFeeds&&![...runtime.impl.pipelines.keys()].includes('scatter'))throw Error('no scatter kernel ran');
  }finally{session.dispose();}
  return 0;
}
/** Explicit backend selection: unsupported is a skip; a numerical/shader failure is a failure. */
/**
 * The same bits every time. A kernel whose invocations race for workgroup
 * memory passes every check above most of the time: it takes many workgroups,
 * and the same work again, to see one. Returns 0 or throws.
 */
async function steady(runtime){
  const same=async(name,times,run)=>{let first;for(let i=0;i<times;i++){const bits=new Uint32Array(Float32Array.from(await run()).buffer);first??=bits;
    for(let j=0;j<bits.length;j++)if(bits[j]!==first[j])throw Error(`${name}: run ${i} differs from the first at ${j}`);}};
  // 1,024 rows of attention, RMSNorm, cache writes and a quantized product.
  const spec=decodeSession({tokens:128,context:256,heads:8,dim:64,layers:1}),feeds=spec.feeds(0),session=await runtime.prepare(spec.program);
  try{await same('a prompt chunk',12,async()=>(await session.run(feeds,{readback:['logits']})).outputs.logits.data);}finally{session.dispose();}
  const rnd=seeded(3),data=Float32Array.from({length:1024*300},()=>rnd(-4,4));
  for(const op of ['softmax','log_softmax']){
    const program={version:2,nodes:[{id:0,op:'input',shape:[1024,300],data},{id:1,op,a:0,axis:-1}],outputs:[{name:'r',id:1}]};
    await same(op,12,async()=>(await runtime.execute(program,{typedOutputs:true})).outputs.r.data);
  }
  return 0;
}
/** The largest error in any output, against that output's largest value: random blocks give sums in the thousands. */
function relative(actual,expected,limit){
  let worst=0;
  for(const [name,{data}] of Object.entries(expected)){
    const a=actual[name]?.data;if(a?.length!==data.length)throw Error(`Wrong result length for ${name}`);
    let most=1e-6,off=0,at=0;data.forEach((v,i)=>{most=Math.max(most,Math.abs(v));const d=Math.abs(a[i]-v);if(!(d<=off)){off=d;at=i;}});
    if(!(off/most<=limit))throw Error(`Mismatch in ${name} at ${at}: ${a[at]} versus ${data[at]} (the largest is ${most})`);
    worst=Math.max(worst,off/most);
  }
  return worst;
}
/** Products of one row, computed together where the backend does that and each on its own: the same bits, and the reference's values. */
async function productsTogether(runtime,reference){
  let worst=0;const impl=runtime.impl,settable='beside' in impl;
  try{for(const [name,p] of rowProducts())try{
    if(settable)impl.beside=true;
    const got=await runtime.execute(p,{typedOutputs:true});
    if(settable){impl.beside=false;compare(await runtime.execute(p,{typedOutputs:true}),got,0,true);}
    worst=Math.max(worst,relative(got.outputs,(await reference.execute(p,{typedOutputs:true})).outputs,1e-5));
  }catch(error){throw Error(`${name}: ${error.message}`);}}finally{if(settable)impl.beside=true;}
  if(settable&&impl.llm!==false)for(const kind of ['rows_','rowchain_'])if(![...impl.pipelines.keys()].some(k=>k.startsWith(kind)))throw Error(`no ${kind} kernel ran`);
  return worst;
}
/** A whole layer of a decode step, over steps that write one row, several, none and mixtures of them. */
async function layer(runtime,reference){
  let worst=0;
  for(const options of [{},{dtype:'q6_k',dim:128,heads:4,shared:4},{dtype:'f32',dim:16,shared:1},{expose:true},{tokens:3},{tokens:3,dim:64,expose:true},{dim:8,heads:32,context:300},{context:700,at:600}]){
    const out=[];
    for(const rt of [runtime,reference]){
      const spec=layerSession(options),session=await rt.prepare(spec.program),got=[],{tokens,context}=spec,size=tokens*context,at=options.at??0;
      const mixed=Float32Array.from({length:size},(_,i)=>i%7===3?0.5:i%11===2?1:0);
      // Rows in place, but beginning with the chunk's second token, or none past its first.
      const late=Float32Array.from({length:size},(_,i)=>+(i%tokens>0&&Math.floor(i/tokens)===20+i%tokens)),early=Float32Array.from({length:size},(_,i)=>+(i===20*tokens));
      try{
        got.push((await session.run(spec.feeds(at))).outputs,...(await session.run([1,2,3].map(i=>spec.feeds(at+i*tokens)))).steps.map(s=>s.outputs));
        for(const write of [new Float32Array(size),mixed,late,early,undefined])got.push((await session.run(spec.feeds(at+4*tokens,write))).outputs);
      }finally{session.dispose();}
      out.push(got);
    }
    out[0].forEach((outputs,i)=>{
      try{worst=Math.max(worst,relative(outputs,out[1][i],1e-4));}
      catch(error){throw Error(`${JSON.stringify(options)} step ${i}: ${error.message}`);}
    });
  }
  const impl=runtime.impl;
  if('beside' in impl&&impl.llm!==false)for(const kind of [/^heads$/,/^rows_.*>/])if(![...impl.pipelines.keys()].some(k=>kind.test(k)))throw Error(`no ${kind} kernel ran`);
  return worst;
}
/** Eight steps in one run choose what eight runs of one step do, and what the reference does. */
async function selfFed(runtime,reference){
  for(const dtype of ['q4_k','q6_k','f32'])for(const settings of [[0,0,1,1,0],[0,0,1,1.5,0],[0.9,20,0.9,1.2,0.4]]){
    const spec=selfFedSession({dtype}),start={token:7,recent:[7,-1,-1,-1]},feeds=Array.from({length:8},(_,i)=>spec.step(i,settings,i===0?start:undefined)),said=[];
    for(const [rt,together] of [[reference,true],[runtime,true],[runtime,false]]){
      const session=await rt.prepare(spec.program),tokens=[];
      try{for(const steps of together?[feeds]:feeds.map(f=>[f]))for(const step of (await session.run(steps,{readback:['token']})).steps)tokens.push(step.outputs.token.data[0]);}
      finally{session.dispose();}
      said.push(tokens.join(' '));
    }
    if(new Set(said).size!==1||new Set(said[0].split(' ')).size<3)throw Error(`${dtype} ${settings}: ${said.join(' | ')}`);
  }
  return 0;
}
export async function checkBackend(backend,options={}){
  let runtime,reference;
  try{runtime=await createRuntime({backend,...options});}
  catch(error){return {backend,status:'unavailable',passed:0,error:String(error.message),checks:[]};}
  const report={backend,status:'passed',passed:0,info:runtime.info(),checks:[]};
  try{
    reference=await createRuntime({backend:'cpu-js'});
    const generates=!runtime.impl.unsupported?.().has('next_token');
    for(const [name,p] of [...cases(),...(generates?generationCases():[])]) {
      try {
        const actual=await runtime.execute(p),expected=await reference.execute(p),maxAbsError=compare(actual,expected,2e-4,name.startsWith('exact '));
        report.checks.push({name,status:'passed',maxAbsError,totalWallMs:actual.stats.totalWallMs});report.passed++;
      }catch(error){report.status='failed';report.checks.push({name,status:'failed',error:String(error.message)});}
    }
    for(const [name,run] of [['prepared dropout MLP: fresh device masks per step, bit-identical to cpu-js',dropoutSession],
      ['prepared embedding/slice step (version 4): fed index, exact lookups, trains like cpu-js',embeddingSession],
      ['prepared cached decode: caches written a step at a time, in chunks and fed again',decode],
      ['prepared prompt chunks and decode steps sharing weights and caches',sharedDecode],
      ['runs submitted before the last ones are read give what they give one by one',submitted],
      ['matmuls agree in every bit whatever form their weight has',matmulForms],
      ['products of one row agree in every bit together and apart',productsTogether],
      ['a fed input arrives as it is, however few of its values are not zero',sparseFeeds],
      ['a whole layer of a decode step, whatever rows its caches are written at',layer],
      // Only where invocations run side by side: a single thread has nothing to race.
      ...(generates?[['a session that feeds itself its own tokens, in one run and in many',selfFed]]:[]),
      ...(['webgpu','webgl2'].includes(backend)?[['a prompt chunk and long softmaxes give the same bits every time',steady]]:[])]){
      try{const maxAbsError=await run(runtime,reference);report.checks.push({name,status:'passed',maxAbsError});report.passed++;}
      catch(error){report.status='failed';report.checks.push({name,status:'failed',error:String(error.message)});}
    }
  }finally{reference?.dispose();runtime.dispose();}
  return report;
}
/**
 * One MLP classification training step (forward, cross-entropy, backward and
 * Adam in one graph) on `backend`: per-output max abs error against cpu-js,
 * then cold and warm wall-clock times. `steps` chains real updates.
 *
 * Then the same step through prepared sessions, all with typed outputs: (a)
 * `execute()` reading every output back, (b) a session run one step at a
 * time (parameters and moments resident, x and targets fed, the loss read
 * back) and (c) a session run eight steps per `run`, plus the largest
 * difference between five session steps and five chained executes on this
 * backend fed the same batches.
 */
export async function benchmarkTraining(backend,{sizes=[784,256,10],batch=64,warm=10,steps=5,...options}={}){
  const runtime=await createRuntime({backend,...options}),reference=await createRuntime({backend:'cpu-js'});
  try{
    const {program,parameters}=mlpTrainingStep({sizes,batch});
    const cold=performance.now(),first=await runtime.execute(program),coldMs=performance.now()-cold;
    const expected=await reference.execute(program),errors={};
    for(const name of Object.keys(expected.outputs)){let worst=0;expected.outputs[name].data.forEach((v,i)=>{worst=Math.max(worst,Math.abs(v-first.outputs[name].data[i]));});errors[name]=worst;}
    const median=async p=>{const times=[];for(let i=0;i<warm;i++){const t=performance.now();await runtime.execute(p);times.push(performance.now()-t);}
      times.sort((x,y)=>x-y);return times;};
    const times=await median(program);
    // The same step reading back only the loss (the device work plus a readback's
    // latency), and at batch 512 where arithmetic, not transfer, dominates.
    const lossOnly=await median({...program,outputs:[program.outputs[0]]});
    let batch512;
    try{const big=mlpTrainingStep({sizes,batch:512}).program;await runtime.execute({...big,outputs:[big.outputs[0]]});
      batch512=(await median({...big,outputs:[big.outputs[0]]}))[Math.floor(warm/2)];}
    catch(error){batch512=error.code||String(error.message);}
    // A short training run fed by each step's outputs: losses must fall.
    let params=null,state=null;const losses=[];
    for(let step=1;step<=steps;step++){
      const next=mlpTrainingStep({sizes,batch,params,state,step,lr:0.002}).program,out=(await runtime.execute(next)).outputs;
      losses.push(out.loss.data[0]);params=Array.from({length:parameters},(_,i)=>out[`p${i}`].data);state=params.map((_,i)=>[out[`m${i}`].data,out[`v${i}`].data]);
    }
    const sessions=await benchmarkSessions(runtime,{sizes,batch,warm,parameters});
    return {backend,info:runtime.info(),sizes,batch,estimatedWork:first.stats.estimatedWork,uploadElements:first.stats.uploadElements,
      readbackElements:first.stats.readbackElements,maxAbsErrorVsCpuJs:errors,maxAbsError:Math.max(...Object.values(errors)),
      coldMs,warmMedianMs:times[Math.floor(times.length/2)],warmMinMs:times[0],lossOnlyWarmMedianMs:lossOnly[Math.floor(lossOnly.length/2)],
      batch512LossOnlyWarmMedianMs:batch512,losses,...sessions};
  }finally{reference.dispose();runtime.dispose();}
}

const medianOf=times=>{const t=[...times].sort((x,y)=>x-y);return t[Math.floor(t.length/2)];};
/** The typed-output timings and the session-versus-chained check `benchmarkTraining` reports. */
async function benchmarkSessions(runtime,{sizes,batch,warm,parameters}){
  const spec=mlpSessionProgram({sizes,batch,lr:0.002}),rnd=seeded(11),classes=sizes[sizes.length-1];
  const batchOf=()=>({inputs:{0:Float32Array.from({length:batch*sizes[0]},()=>rnd(0,1)),1:Float32Array.from({length:batch},()=>Math.floor(rnd(0,classes)))}});
  // (a) execute() as today, but with typed outputs: every output (weights, m, v) read back per step.
  const step=mlpTrainingStep({sizes,batch,lr:0.002}).program,typed=[];
  await runtime.execute(step,{typedOutputs:true});
  for(let i=0;i<warm;i++){const t=performance.now();await runtime.execute(step,{typedOutputs:true});typed.push(performance.now()-t);}
  // (b) one step per run: only x and the targets go up, only the loss comes back.
  const session=await runtime.prepare(spec.program,{resident:spec.resident}),one=[],eight=[];
  await session.run(batchOf(),{readback:['loss']});
  for(let i=0;i<warm;i++){const b=batchOf();const t=performance.now();await session.run(b,{readback:['loss']});one.push(performance.now()-t);}
  // (c) eight steps per run in one submission, eight losses read back at the end.
  for(let i=0;i<Math.max(3,Math.ceil(warm/2));i++){const bs=Array.from({length:8},batchOf);const t=performance.now();await session.run(bs,{readback:['loss']});eight.push((performance.now()-t)/8);}
  const residentBytes=session.residentBytes;session.dispose();
  // Five session steps against five chained executes on this backend, fed the same batches.
  const data=Array.from({length:5},batchOf),check=await runtime.prepare(spec.program,{resident:spec.resident});
  const run=await check.run(data,{readback:['loss']}),sessionLoss=run.steps.map(s=>s.outputs.loss.data[0]),sessionP0=(await check.download(['p0'])).outputs.p0.data;
  check.dispose();
  let params=null,state=spec.state,chainedP0=null;const chainedLoss=[];
  for(let s=1;s<=5;s++){
    const next=mlpTrainingStep({sizes,batch,seed:spec.seed,lr:0.002,params,state,step:s,x:Array.from(data[s-1].inputs[0]),targets:Array.from(data[s-1].inputs[1])}).program;
    const out=(await runtime.execute(next,{typedOutputs:true})).outputs;
    chainedLoss.push(out.loss.data[0]);params=Array.from({length:parameters},(_,i)=>out[`p${i}`].data);state=params.map((_,i)=>[out[`m${i}`].data,out[`v${i}`].data]);chainedP0=out.p0.data;
  }
  let sessionVsChainedMaxAbsError=0;
  sessionLoss.forEach((v,i)=>{sessionVsChainedMaxAbsError=Math.max(sessionVsChainedMaxAbsError,Math.abs(v-chainedLoss[i]));});
  chainedP0.forEach((v,i)=>{sessionVsChainedMaxAbsError=Math.max(sessionVsChainedMaxAbsError,Math.abs(v-sessionP0[i]));});
  return {executeTypedWarmMedianMs:medianOf(typed),sessionOneStepWarmMedianMs:medianOf(one),sessionEightStepsPerStepMedianMs:medianOf(eight),
    sessionResidentBytes:residentBytes,sessionLosses:sessionLoss,sessionVsChainedMaxAbsError};
}
