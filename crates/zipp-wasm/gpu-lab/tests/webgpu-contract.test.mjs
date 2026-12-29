// These are host API/lifecycle mocks. They do NOT compile shaders or establish GPU correctness.
import test from 'node:test';
import assert from 'node:assert/strict';
import {WebGPUBackend} from '../src/backends/webgpu.mjs';
import {ComputeRuntime} from '../src/runtime.mjs';
import {validateProgram} from '../src/graph.mjs';
import {checkBackend} from './browser-cases.mjs';
import {readFile} from 'node:fs/promises';
globalThis.GPUBufferUsage={MAP_READ:1,COPY_SRC:4,COPY_DST:8,UNIFORM:64,STORAGE:128};
globalThis.GPUMapMode={READ:1};
globalThis.GPUShaderStage={COMPUTE:4};
export function fakeDevice(){
  const d={buffers:[],codes:[],submits:0,scopes:0,writes:[],dispatches:[],events:[],copies:[],bindGroups:0,layouts:[],failCompile:false,failMap:false,
    limits:{maxStorageBufferBindingSize:4194304,maxBufferSize:4194304,maxComputeWorkgroupsPerDimension:65535},
    lost:new Promise(()=>{}),
    queue:{submit(){d.submits++;d.events.push('submit');},writeBuffer(buffer,offset,data){d.writes.push(buffer);d.events.push('write');},async onSubmittedWorkDone(){}},
    pushErrorScope(){d.scopes++;},async popErrorScope(){d.scopes--;return null;},
    createBuffer(descriptor){const data=new ArrayBuffer(descriptor.size);const b={...descriptor,mapState:descriptor.mappedAtCreation?'mapped':'unmapped',destroyed:false,
      getMappedRange(offset=0,size){return size===undefined?data:data.slice(offset,offset+size);},unmap(){this.mapState='unmapped';},async mapAsync(){if(d.failMap)throw Error('map rejected');this.mapState='mapped';},destroy(){this.destroyed=true;d.events.push('destroy');}};d.buffers.push(b);return b;},
    createShaderModule({code}){d.codes.push(code);return {code};},
    createBindGroupLayout(x){d.layouts.push(x);return x;},createPipelineLayout(x){return x;},
    async createComputePipelineAsync(){if(d.failCompile)throw Error('compile rejected');return {getBindGroupLayout(){return {};}};},
    createBindGroup(x){d.bindGroups++;return x;},
    createCommandEncoder(){return {beginComputePass(){return {setPipeline(){},setBindGroup(i,g,offsets){d.bound=g;d.offsets=offsets;},dispatchWorkgroups(...g){d.dispatches.push(g);},end(){}};},
      copyBufferToBuffer(src,so,dst,doff,bytes){d.copies.push({src,dst,bytes});d.events.push('copy');},finish(){return {};}};},destroy(){d.destroyed=true;},
  };return d;
}
const graph=(n,op='relu')=>({version:1,nodes:[{id:0,op:'input',shape:[n],data:Array(n).fill(1)},{id:1,op,a:0}],outputs:[{name:'result',id:1}]});
const plan=(n,op)=>validateProgram(graph(n,op)).nodes;
const storage=d=>d.buffers.filter(b=>b.usage&GPUBufferUsage.STORAGE);

test('WebGPU contract mock: an execution records every dispatch into one submitted command buffer',async()=>{
  const d=fakeDevice(),rt=new ComputeRuntime(new WebGPUBackend(d));
  const r=await rt.execute({version:2,nodes:[{id:0,op:'input',shape:[65],data:Array(65).fill(1)},{id:1,op:'relu',a:0},{id:2,op:'exp',a:1},
    {id:3,op:'sum',a:2},{id:4,op:'mean',a:1}],outputs:[{name:'s',id:3},{name:'m',id:4}]});
  assert.equal(d.submits,1);assert.deepEqual(Object.keys(r.outputs),['s','m']);assert.equal(d.scopes,0);
  // Uniforms are uploaded before the one submit; nothing was destroyed while the commands were pending.
  assert.ok(d.events.indexOf('submit')>d.events.lastIndexOf('write'));assert.equal(d.buffers.filter(b=>b.destroyed&&b.usage&GPUBufferUsage.STORAGE).length,0);
  rt.dispose();
});
test('WebGPU contract mock: pipelines are keyed by kernel, not by shape, and carry no graph values',async()=>{
  const d=fakeDevice(),rt=new ComputeRuntime(new WebGPUBackend(d));
  for(const n of [65,1000,3])await rt.execute(graph(n,'relu'));
  await rt.execute({version:2,nodes:[{id:0,op:'full',shape:[5],value:1234.5},{id:1,op:'tanh',a:0}],outputs:[{name:'r',id:1}]});
  assert.equal(d.codes.length,2);assert.ok(d.codes.every(code=>!/\b(65|1000|1234\.5)u?\b/.test(code)));
  // Every invocation stops at the tensor's end: one element, or (vectorised) four.
  assert.ok(d.codes.every(code=>code.includes('if (i >= P.n) { return; }')||code.includes('if (i >= (P.n + 3u) / 4u) { return; }')));assert.ok(d.codes.some(code=>code.includes('@workgroup_size(256)')));
  rt.dispose();
});
test('WebGPU contract mock: storage buffers are pooled across executions',async()=>{
  const d=fakeDevice(),rt=new ComputeRuntime(new WebGPUBackend(d));
  await rt.execute(graph(300));const created=storage(d).length;
  for(let i=0;i<5;i++)await rt.execute(graph(300));
  assert.equal(storage(d).length,created);rt.dispose();assert.ok(storage(d).every(b=>b.destroyed));
});
test('WebGPU contract mock: a buffer freed during an execution is reused for outputs but never written as an input',async()=>{
  const d=fakeDevice(),b=new WebGPUBackend(d);await b.begin();
  const nodes=validateProgram({version:2,nodes:[{id:0,op:'input',shape:[8],data:Array(8).fill(1)},{id:1,op:'relu',a:0},
    {id:2,op:'input',shape:[8],data:Array(8).fill(2)},{id:3,op:'neg',a:1}],outputs:[{name:'r',id:3}]}).nodes;
  const a=await b.run(nodes[0],[]),r=await b.run(nodes[1],[a]);b.free(a);
  const c=await b.run(nodes[2],[]);assert.notEqual(c.buffer,a.buffer,'input must not land in a buffer the pending encoder reads');
  const o=await b.run(nodes[3],[r]);assert.equal(o.buffer,a.buffer,'outputs may reuse it in stream order');
  await b.readAll([o]);for(const h of [r,c,o])b.free(h);await b.finish();
  // A queue write lands before everything recorded and not submitted yet: only
  // the two inputs' own buffers are written, each once, when it was new.
  assert.deepEqual(d.writes.filter(w=>w.usage&GPUBufferUsage.STORAGE).map(w=>d.buffers.indexOf(w)),[a,c].map(h=>d.buffers.indexOf(h.buffer)));b.dispose();
});
test('WebGPU contract mock: a run is submitted while the values of the one before it are on their way',async()=>{
  const d=fakeDevice(),b=new WebGPUBackend(d),rt=new ComputeRuntime(b),maps=[];
  // Every map waits until it is let through; `fails` turns one down.
  const create=d.createBuffer;d.createBuffer=x=>{const made=create(x);made.mapAsync=()=>new Promise((done,fail)=>maps.push({made,done:()=>{made.mapState='mapped';done();},fail}));return made;};
  const session=await rt.prepare({version:2,nodes:[{id:0,op:'input',shape:[4],data:[1,2,3,4],carry:'s'},{id:1,op:'relu',a:0},{id:2,op:'neg',a:1}],outputs:[{name:'s',id:1},{name:'r',id:2}]});
  const order=[],one=await session.submit([{},{}],{readback:['r']});one.result.then(()=>order.push(1));
  assert.equal(maps.length,1);assert.equal(rt.busy,false);assert.equal(d.submits,1);
  const two=await session.submit({},{readback:['r']});two.result.then(()=>order.push(2));
  assert.equal(maps.length,2);assert.notEqual(maps[0].made,maps[1].made,'each has a buffer of its own to arrive in');assert.equal(d.submits,2);assert.equal(d.scopes,0,'error scopes close with what they watch');
  assert.equal(b.staging,null);maps[0].done();await one.result;assert.deepEqual(order,[1]);assert.equal(b.staging,maps[0].made);
  // Free again, it serves the next; nothing more is ever made.
  const three=await session.submit({},{readback:['r']});assert.equal(maps[2].made,maps[0].made);
  maps[1].done();await two.result;maps[2].done();await three.result;assert.equal((await three.result).steps[0].step,4);
  // One that reads nothing says when its work is done.
  const none=await session.submit({},{readback:[]});assert.deepEqual(Object.keys((await none.result).outputs),[]);assert.equal(maps.length,3);
  // After one fails, so does every later one, and the session with them.
  const bad=await session.submit({},{readback:['r']}),after=await session.submit({},{readback:['r']});assert.equal(session.poisoned,false);
  maps[4].done();maps[3].fail(Error('lost on the way'));
  await assert.rejects(()=>bad.result,/lost on the way/);assert.equal(session.poisoned,true);
  await assert.rejects(()=>session.submit({}),e=>e.code==='STATE');
  await after.result.catch(e=>assert.equal(e.code,'STATE'));
  // Disposed with a run under way whose result nobody asks for: nothing is left unhandled.
  const other=await rt.prepare({version:2,nodes:[{id:0,op:'input',shape:[4]},{id:1,op:'relu',a:0}],outputs:[{name:'r',id:1}]});
  await other.submit({inputs:{0:[1,2,3,4]}});rt.dispose();maps.at(-1).fail(Error('the device is gone'));await new Promise(done=>setTimeout(done,5));
});
test('WebGPU contract mock: pairwise sum records guarded tails and returns scratch to the pool',async()=>{
  const d=fakeDevice(),b=new WebGPUBackend(d),nodes=plan(65,'sum');await b.begin();
  // Past 2048 values (or unfused), a pass per level; up to 2048, one workgroup does the same tree.
  b.fuse=false;
  const a=await b.run(nodes[0],[]),o=await b.run(nodes[1],[a]);await b.settle();
  assert.equal(d.dispatches.length,7);assert.ok(d.codes.some(code=>code.includes('if (j + 1u < P.len)')));
  assert.equal(b.recycled.length,6);b.free(a);b.free(o);await b.finish();assert.equal(b.recycled.length,0);
  b.fuse=true;await b.begin();const a2=await b.run(nodes[0],[]),o2=await b.run(nodes[1],[a2]);await b.settle();
  assert.equal(d.dispatches.length,8,'one more dispatch');assert.equal(b.recycled.length,0);b.free(a2);b.free(o2);await b.finish();b.dispose();
});
test('WebGPU contract mock: rejected compilation fails the run, releases its allocations and is tried again',async()=>{
  const d=fakeDevice(),b=new WebGPUBackend(d),rt=new ComputeRuntime(b);d.failCompile=true;
  await assert.rejects(()=>rt.execute(graph(3)),/compile rejected/);assert.equal(d.submits,0);assert.equal(d.scopes,0);assert.equal(b.pipelines.size,0);
  assert.ok(storage(d).every(x=>x.destroyed||[...b.idle.values()].flat().includes(x)),'every buffer is back in the pool');
  d.failCompile=false;await rt.execute(graph(3));assert.equal(d.submits,1);
  b.debug=true;d.failCompile=true;b.pipelines.clear();await b.begin();const nodes=plan(3),a=await b.run(nodes[0],[]);
  await assert.rejects(()=>b.run(nodes[1],[a]),/compile rejected/);assert.equal(b.recycled.length,1);b.free(a);await b.finish();rt.dispose();
});
test('WebGPU contract mock: the kernels of a first step compile together, and its commands keep their order',async()=>{
  const d=fakeDevice(),b=new WebGPUBackend(d),rt=new ComputeRuntime(b),log=[],open=[];let most=0;
  d.createComputePipelineAsync=({label})=>new Promise(done=>{open.push(()=>done({label}));most=Math.max(most,open.length);setTimeout(()=>open.pop()?.(),1);});
  const encoder=d.createCommandEncoder;d.createCommandEncoder=()=>{const e=encoder(),pass=e.beginComputePass,copy=e.copyBufferToBuffer;
    e.beginComputePass=()=>{const p=pass();return {...p,setPipeline(x){assert.ok(x);log.push(x.label);}};};
    e.copyBufferToBuffer=(...a)=>{log.push('copy');return copy(...a);};return e;};
  const program={version:3,nodes:[{id:0,op:'input',shape:[8],data:Array(8).fill(1),carry:'next'},{id:1,op:'softmax',a:0,axis:-1},{id:2,op:'sum',a:1,axis:0,keepdim:true},
    {id:3,op:'add',a:1,b:2},{id:4,op:'relu',a:3}],outputs:[{name:'next',id:4},{name:'sum',id:2}]};
  b.fuse=false;const s=await rt.prepare(program,{resident:['next']});
  await s.run([{}],{readback:['sum']});const first=log.splice(0);
  await s.run([{}],{readback:['sum']});
  assert.ok(most>2,`${most} at once`);assert.ok(first.length>4&&first.includes('copy'));assert.deepEqual(log,first);
  rt.dispose();
});
test('WebGPU contract mock: mapping rejection destroys staging allocations',async()=>{
  const d=fakeDevice(),b=new WebGPUBackend(d),nodes=plan(3);await b.begin();const a=await b.run(nodes[0],[]);d.failMap=true;
  await assert.rejects(()=>b.readAll([a]),/map rejected/);assert.ok(d.buffers.filter(x=>x.usage&GPUBufferUsage.MAP_READ).every(x=>x.destroyed));
  b.free(a);await b.finish();b.dispose();
});
test('WebGPU contract mock: limit rejection happens before buffer creation',()=>{
  const d=fakeDevice(),b=new WebGPUBackend(d);assert.throws(()=>b.alloc(1048577),e=>e.code==='LIMIT');assert.equal(d.buffers.length,0);
  assert.equal(b.limitHints().maxElements,1048576);b.dispose();
});
test('WebGPU contract mock: large element counts dispatch in two dimensions',async()=>{
  const d=fakeDevice();d.limits.maxComputeWorkgroupsPerDimension=4;const b=new WebGPUBackend(d),nodes=plan(2000);await b.begin();
  const a=await b.run(nodes[0],[]);await b.run(nodes[1],[a]);await b.settle();
  // Vectorised: 2000 elements are 500 invocations, two workgroups.
  assert.deepEqual(d.dispatches[0],[2,1,1]);
  b.vectorize=false;await b.run(nodes[1],[a]);await b.settle();assert.deepEqual(d.dispatches[1],[4,2,1]);b.dispose();
});
test('WebGPU contract mock: lost device fails closed',async()=>{
  const d=fakeDevice(),b=new WebGPUBackend(d);b.lost='test loss';await assert.rejects(()=>b.begin(),e=>e.code==='DEVICE_LOST');b.dispose();
});
for(const backend of ['cpu-js','wasm'])test(`portable browser acceptance cases also pass in Node: ${backend}`,async()=>{
  const wasmBytes=await readFile(new URL('../wasm/kernels.wasm',import.meta.url));const report=await checkBackend(backend,{wasmBytes});
  assert.equal(report.status,'passed',JSON.stringify(report.checks.filter(c=>c.status!=='passed')));
  assert.equal(report.passed,report.checks.length);assert.ok(report.passed>150);
});

// ---- sessions: what a prepared plan must and must not do on the device ------------------
import {mlpSessionProgram} from './ml-cases.mjs';
const sessionProgram=()=>mlpSessionProgram({sizes:[20,16,5],batch:8});
const idle=b=>[...b.idle.values()].flat();
test('WebGPU session mock: an eight-step run is one submit, one map, carries as in-stream copies, scopes balanced',async()=>{
  const d=fakeDevice(),rt=new ComputeRuntime(new WebGPUBackend(d)),spec=sessionProgram();
  const s=await rt.prepare(spec.program,{resident:['p0','m0','v0','p1','m1','v1','p2','m2','v2','p3','m3','v3']});
  const x=new Float32Array(8*20),y=new Float32Array(8);
  d.submits=0;d.copies=[];d.events=[];
  const r=await s.run(Array.from({length:8},()=>({inputs:{0:x,1:y}})),{readback:['loss']});
  assert.equal(d.submits,1,'one command buffer for eight steps');
  assert.equal(r.steps.length,8);assert.equal(d.scopes,0);
  // Adam updates the held p, m and v in place (webgpu.mjs `adam`), so the
  // only copies are one loss per step into the staging buffer.
  assert.equal(d.copies.length,8);
  assert.equal(d.copies.filter(c=>c.dst.usage&GPUBufferUsage.MAP_READ).length,8,'eight scalar losses into one staging buffer');
  assert.ok(d.events.indexOf('submit')>d.events.lastIndexOf('copy'),'copies are recorded before the submit');
  assert.ok(d.events.indexOf('submit')>d.events.lastIndexOf('write'),'uniforms upload before the submit');
  // Without the fused pass: 12 carries per step as in-stream copies.
  rt.impl.fuseAdam=false;d.submits=0;d.copies=[];
  await s.run(Array.from({length:8},()=>({inputs:{0:x,1:y}})),{readback:['loss']});
  assert.equal(d.submits,1);assert.equal(d.copies.length,8*12+8);
  rt.dispose();
});
test('WebGPU mock: warm knows the kernel of every matmul, by itself or read through a transpose',async()=>{
  const full=shape=>({op:'input',shape,data:new Float32Array(shape[0]*shape[1]).fill(1)}),T=a=>({op:'transpose',a}),by=(a,b)=>({op:'matmul',a,b});
  // One row of a chunk of 16 picked out, a square, a long K split in parts, and transposes of A, of B and of the result.
  for(const [name,...nodes] of [['row',full([1,16]),full([16,1024]),by(0,1)],['square',full([48,48]),full([48,48]),by(0,1)],['deep',full([2,4099]),full([4099,2]),by(0,1)],
    ['a',full([48,40]),T(0),full([48,40]),by(1,2)],['b',full([40,48]),full([30,48]),T(1),by(0,2)],['out',full([40,48]),full([48,30]),by(0,1),T(2)]]){
    const d=fakeDevice(),b=new WebGPUBackend(d),rt=new ComputeRuntime(b),used=kernels(b),program={version:2,nodes:nodes.map((n,id)=>({id,...n})),outputs:[{name:'y',id:nodes.length-1}]};
    rt.warm(program);const started=[...b.pipelines.keys()];
    await rt.execute(program);
    assert.ok(used.some(k=>k.startsWith('matmul')),`${name}: ${used}`);
    assert.deepEqual([...new Set(used)].filter(k=>k.startsWith('matmul')&&!started.includes(k)),[],`${name}: compiled only when first run`);
    rt.dispose();
  }
});
test('WebGPU mock: warm starts every kernel a session of the program goes on to run, and touches nothing else',async()=>{
  for(const options of [{},{tokens:64}]){
    const d=fakeDevice(),b=new WebGPUBackend(d),rt=new ComputeRuntime(b,{maxNodes:2048}),used=kernels(b),spec=layerSession(options);
    assert.equal(rt.compiles,true);rt.warm(spec.program);
    const started=[...b.pipelines.keys()];
    assert.ok(started.some(k=>k.startsWith(options.tokens?'tile_':'rows_')),`${started}`);
    assert.equal(d.buffers.length+d.dispatches.length+d.submits+d.scopes,0);
    const session=await rt.prepare(spec.program);await session.run(spec.feeds(0));
    assert.deepEqual([...new Set(used)].filter(k=>!started.includes(k)),[],'compiled only when first run');
    session.dispose();rt.dispose();assert.throws(()=>rt.warm(spec.program),e=>e.code==='DISPOSED');
  }
});
test('WebGPU session mock: resident buffers never enter the idle pool and bind groups stop being created once warm',async()=>{
  const d=fakeDevice(),b=new WebGPUBackend(d),rt=new ComputeRuntime(b),spec=sessionProgram();
  const s=await rt.prepare(spec.program,{resident:['p0']});
  const x=new Float32Array(8*20),y=new Float32Array(8),step={inputs:{0:x,1:y}};
  const resident=[...s.retained.keys()].map(h=>h.buffer);
  assert.ok(resident.length>=10);
  for(let i=0;i<3;i++)await s.run(step,{readback:['loss']});
  for(const buffer of resident)assert.ok(!idle(b).includes(buffer)&&!buffer.destroyed,'a resident buffer stays out of the pool');
  const warm=d.bindGroups;await s.run(step,{readback:['loss']});await s.run(step,{readback:['loss']});
  assert.equal(d.bindGroups,warm,'warm runs reuse every bind group');
  assert.ok(d.offsets&&d.offsets.length===1,'uniforms are bound through a dynamic offset');
  assert.equal(d.buffers.filter(x=>x.usage&GPUBufferUsage.MAP_READ&&!x.destroyed).length,1,'one staging buffer is kept');
  // Disposing the session returns its buffers to the pool without destroying them; disposing the runtime destroys everything.
  s.dispose();
  for(const buffer of resident)assert.ok(idle(b).includes(buffer)&&!buffer.destroyed);
  rt.dispose();assert.ok(d.buffers.every(x=>x.destroyed));
});
test('WebGPU session mock: download is a round trip of its own and a failed map leaves the backend usable',async()=>{
  const d=fakeDevice(),rt=new ComputeRuntime(new WebGPUBackend(d)),spec=sessionProgram();
  const s=await rt.prepare(spec.program,{resident:['p0']}),x=new Float32Array(8*20),y=new Float32Array(8);
  await s.run({inputs:{0:x,1:y}},{readback:['loss']});
  d.submits=0;const got=await s.download(['p0']);assert.equal(d.submits,1);assert.equal(got.outputs.p0.data.length,320);assert.equal(d.scopes,0);
  d.failMap=true;await assert.rejects(()=>s.run({inputs:{0:x,1:y}},{readback:['loss']}),/map rejected/);assert.equal(d.scopes,0);assert.equal(rt.busy,false);
  // The map failed after the step advanced its carries on the device, so this session is poisoned
  // and refuses further work; the backend itself is unharmed, so a fresh session on it still runs.
  assert.equal(s.poisoned,true);await assert.rejects(()=>s.run({inputs:{0:x,1:y}},{readback:['loss']}),e=>e.code==='STATE');
  d.failMap=false;const fresh=await rt.prepare(spec.program,{resident:['p0']});
  assert.equal((await fresh.run({inputs:{0:x,1:y}},{readback:['loss']})).steps.length,1);
  rt.dispose();
});

// ---- a language model's step (src/backends/webgpu-llm.mjs) ------------------
import {llmCases, decodeSession,layerSession} from './llm-cases.mjs';
import {openColumns, writtenRows, rowPlan, llmKernel} from '../src/backends/webgpu-llm.mjs';
const kernels=b=>{const used=[],run=b.dispatch;b.dispatch=function(name,...rest){used.push(name);return run.call(this,name,...rest);};return used;};
test('WebGPU language-model mock: norms, attention and long softmaxes each run as one dispatch, and only where nothing reads inside them',async()=>{
  const d=fakeDevice(),b=new WebGPUBackend(d),rt=new ComputeRuntime(b),used=kernels(b);
  const expected=name=>name.startsWith('rms norm of [')?/\[2,7\]|1030/.test(name)?null:'rms_':/over 1 columns|elsewhere/.test(name)?null:name.startsWith('attention')?'attention_':'softmax_wide';
  for(const [name,program] of llmCases()){
    used.length=0;await rt.execute(program);
    const own=used.filter(k=>k!=='fill4'),want=expected(name);
    // A few rows over more than 256 open columns: in pieces, and those joined.
    const many=/^(q\d_k) matmul of many rows/.exec(name);
    if(many){assert.deepEqual(own,[`tile_${many[1]}`,'tile_join'],`${name}: ${own}`);continue;}
    if(/^attention: (64|16|72|24|32) rows|of (some of )?many rows/.test(name)){assert.deepEqual(own.map(k=>k.replace(/_\d+(_open)?$/,'')),['attention_band','attention_join'],`${name}: ${own}`);continue;}
    const long=/over (300|385|600|700|900) columns|of 420 columns/.test(name);
    if(long){assert.deepEqual(own.map(k=>k.replace(/_\d+$/,'')),['attention_piece','attention_join'],`${name}: ${own}`);continue;}
    if(want)assert.ok(own.length===1&&own[0].startsWith(want),`${name}: ${own}`);else assert.ok(own.length>1,`${name}: ${own}`);
  }
  b.deep=false;used.length=0;for(const [,program] of llmCases())await rt.execute(program);
  assert.ok(!used.some(k=>k.startsWith('attention'))&&used.includes('softmax_wide')&&used.includes('rms_64')&&used.includes('rms_256'),'no attention kernel where a large one compiles slowly');
  b.llm=false;used.length=0;for(const [,program] of llmCases())await rt.execute(program);
  assert.ok(!used.some(k=>/^(rms|attention|softmax_wide|row_|tile_)/.test(k)),'and none of them with `llm` off');
  rt.dispose();
});
test('WebGPU language-model mock: a cached step writes its caches in place, whatever the context',async()=>{
  for(const options of [{},{byHead:true},{tokens:3},{context:600}]){
    const d=fakeDevice(),b=new WebGPUBackend(d),rt=new ComputeRuntime(b),used=kernels(b),spec=decodeSession(options);
    const session=await rt.prepare(spec.program);
    await session.run(spec.feeds(0),{readback:['logits']});
    d.copies=[];used.length=0;b.readFed=false;await session.run(spec.feeds(1),{readback:['logits']});
    assert.equal(d.copies.length,1,'only the logits are copied, to be read');
    assert.equal(used.filter(k=>k==='cache_rows').length,4);assert.equal(used.filter(k=>k.startsWith('attention_')).length,2);
    assert.equal(b.readFed,true,'a host replaying recorded steps is told this one depended on its feeds');
    // Two steps' caches read back from one run: each as its own step left it.
    d.copies=[];await session.run([spec.feeds(2),spec.feeds(3)],{readback:['k0']});
    assert.equal(d.copies.length,3,'the first step\'s cache is copied aside before the second writes it');
    rt.dispose();
  }
});
test('WebGPU language-model mock: a layer of a decode step is eight dispatches, and what is read elsewhere keeps its own',async()=>{
  const run=async(options,set={},write)=>{
    const b=Object.assign(new WebGPUBackend(fakeDevice()),set),rt=new ComputeRuntime(b),used=kernels(b),spec=layerSession(options),session=await rt.prepare(spec.program);
    await session.run(spec.feeds(0),{readback:['out']});used.length=0;b.readFed=false;
    await session.run(spec.feeds(1,write),{readback:['out']});assert.equal(b.readFed,true);rt.dispose();
    return used.map(k=>k.replace(/ \d.*$/,''));
  };
  const rest=['attention_256_8','rowchain_16:q4_k','rms_64','rowchain_16:q4_k,q4_k','rowchain_16:q4_k'];
  assert.deepEqual(await run({}),['rms_64','rows_16:q4_k q4_k q4_k>','heads',...rest]);
  assert.deepEqual(await run({dtype:'f32'}),['rms_64','rows_16:f32 f32 f32>','heads',...rest.map(k=>k.replaceAll('q4_k','f32'))]);
  // Rows the host cannot say are whole and new: the values on their own, then the graph's arithmetic.
  assert.deepEqual(await run({},{},new Float32Array(40).fill(0.5)),['rms_64','rows_16:q4_k q4_k q4_k>','cache_mix','heads','cache_mix',...rest]);
  assert.deepEqual(await run({},{},new Float32Array(40)),['rms_64','rows_16:q4_k q4_k q4_k>','heads',...rest],'nothing written, everything else computed');
  // The query product, the turned keys, the values and the gate are outputs: none may vanish into a group.
  const exposed=await run({expose:true});
  assert.ok(!exposed.includes('heads')&&exposed.includes('rows_16:q4_k q4_k q4_k')&&!exposed.some(k=>k.endsWith('>'))&&!exposed.includes('rowchain_16:q4_k,q4_k'),`${exposed}`);
  const apart=await run({},{beside:false});
  assert.ok(apart.length===19&&!apart.some(k=>/^(heads|rows_|rowchain_)/.test(k)),`${apart.length}: ${apart}`);
});
test('WebGPU contract mock: a long step is submitted in parts, each with its own uniforms, and still read back once',async()=>{
  const d=fakeDevice(),b=new WebGPUBackend(d),rt=new ComputeRuntime(b),written=[];
  const write=d.queue.writeBuffer;d.queue.writeBuffer=function(buffer,offset,data,from,size){if(buffer===b.uniformBuffer)written.push([offset/256,size/256]);return write.call(this,buffer,offset,data);};
  const nodes=[{id:0,op:'input',shape:[8],data:Array(8).fill(1)}];for(let id=1;id<=10;id++)nodes.push({id,op:'relu',a:id-1});
  const program={version:2,nodes,outputs:[{name:'r',id:10}]};
  // Whole while its kernels are still compiling, in parts from then on.
  b.fuse=false;b.submitEvery=4;await rt.execute(program);assert.deepEqual(written.splice(0),[[0,10]]);assert.equal(d.submits,1);
  await rt.execute(program);
  assert.deepEqual(written,[[0,4],[4,4],[8,2]]);assert.equal(d.submits,4);assert.equal(d.scopes,0);assert.equal(d.copies.length,2);
  rt.dispose();
});
test('WebGPU language-model helpers: open columns, written rows, and which products run by rows',()=>{
  const o=-1e9;
  assert.equal(openColumns(undefined,8),8);
  assert.equal(openColumns(Float32Array.of(0,0,o,o),4),2);
  assert.equal(openColumns(Float32Array.of(o,0,o,o, 0,0,0,o),4),3);
  assert.equal(openColumns(Float32Array.of(0,o,o,o, o,o,o,o),4),4,'a row with nothing open weighs every column');
  const rows=(...w)=>writtenRows(Float32Array.from(w),4,w.length/4);
  assert.deepEqual(rows(0,0,1,0),{first:2,last:3,plain:true,from:0});
  assert.equal(rows(0,0,0,0),null);
  assert.equal(rows(0,0.5,0,0).plain,false);
  assert.deepEqual(rows(0,0, 1,0, 0,1, 0,0),{first:1,last:3,plain:true,from:0});
  assert.deepEqual(rows(0,0, 0,1, 0,0, 0,0),{first:1,last:2,plain:true,from:1});
  assert.equal(rows(0,0, 0,1, 1,0, 0,0).plain,false,'columns out of order');
  assert.equal(rows(1,0, 0,0, 0,1, 0,0).plain,false,'a row between them is not written');
  assert.equal(rows(1,1, 0,0, 0,0, 0,0).plain,false,'two columns into one row');
  const n={batch:1,m:1,k:1024,n:151936};
  for(const [form,kernel] of [[{},'row_f32_1_16'],[{bQuant:{dtype:'q4_k'}},'row_q4_k_1_16'],[{m:2},'row_f32_2_16'],
    // Up to one invocation an output for each unit of 64 of K, and no more than keep a device busy.
    [{k:3072},'row_f32_1_16'],[{k:1088,n:1024},'row_f32_1_32'],[{k:3072,n:1024},'row_f32_1_48'],[{k:8192,n:640},'row_f32_1_64'],[{k:8192,n:2560},'row_f32_1_16'],[{k:1024,n:16},'row_f32_1_16']])assert.equal(rowPlan({...n,...form},true,65535).kernel,kernel);
  assert.equal(rowPlan(n,false,65535).kernel,'row_plain_1_16');
  // Outputs a workgroup: two teams with four of Q4_K each, two of anything else and of two rows.
  for(const [form,outputs] of [[{},4],[{bQuant:{dtype:'q4_k'}},8],[{bQuant:{dtype:'q6_k'}},4],[{bQuant:{dtype:'q4_k'},m:2},4]]){
    const {groups,kernel}=rowPlan({...n,...form},true,65535);assert.equal(groups[0],Math.ceil(n.n/outputs));assert.ok(llmKernel(kernel)[1].includes(`g * ${outputs}u`));
  }
  for(const other of [{m:3},{k:1000},{batch:2}])for(const bQuant of [undefined,{dtype:'q4_k'}])assert.equal(rowPlan({...n,...other,bQuant},true,65535),null);
});
