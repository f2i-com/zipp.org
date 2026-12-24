// Each case runs until its functions compile and logs one line.
const N = 60, R = 400;
const out=[];const log=(...a)=>out.push(a.join(' '));
const it=f=>({[Symbol.iterator]:f});
function warm(f,n=N){let r;for(let i=0;i<n;i++)r=f(i);return r;}
// getters in results, late
{ let reads=[]; const mk=(n,odd)=>it(()=>{let i=0;return{next(){i++;if(i===odd)return{get done(){reads.push('d'+i);return false;},get value(){reads.push('v'+i);return -i;}};if(i>n)return{done:true};return{value:i,done:false};}};});
  const f=()=>{let s=0;for(const v of mk(300,150))s+=v;return s;}; log('getters',warm(f),reads.length/N,reads.slice(0,4)); }
// done read as truthy values, missing value
{ const f=k=>{let i=0,s='';for(const v of it(()=>({next(){i++;return i>40?{done:[1,'x',{},true][k%4],value:'no'}:{value:i===5?undefined:i,done:[0,'',null,undefined,false][i%5]};}})))s+=v;return s;}; log('truthy',warm(f)); }
{ const f=()=>{let i=0,s='';for(const v of it(()=>({next(){return ++i>40?{done:true}:{done:false};}})))s+=v;return s.length;}; log('novalue',warm(f)); }
// inherited result, frozen, class instance, proxy, array result
{ class R{constructor(v,d){this.value=v;this.done=d;}} const f=k=>{let i=0,s=0;for(const v of it(()=>({next(){i++;if(k%3===0)return new R(i,i>50);if(k%3===1)return Object.create({value:i,done:i>50});return new Proxy({value:i,done:i>50},{});}})))s+=v;return s;}; log('odd results',warm(f)); }
// errors: non-object results, throws in next, next not callable
for(const bad of [1,null,undefined,'x',true,Symbol.iterator]) { const f=()=>{let i=0;try{for(const v of it(()=>({next(){return ++i>30?bad:{value:i,done:false};}})));}catch(e){return e instanceof TypeError?'TypeError '+i:String(e);}return 'none';}; log('bad',String(bad),warm(f)); }
{ const f=()=>{let i=0,c=0;try{for(const v of it(()=>({next(){if(++i>30)throw new RangeError('r'+i);return{value:i,done:false};},return(){c++;return{};}})));}catch(e){return e.message+c;}}; log('throws',warm(f)); }
// return() on break / throw / return; not on completion
{ let c=0; const src=()=>it(()=>{let i=0;return{next(){return i<20?{value:i++,done:false}:{value:undefined,done:true};},return(v){c++;return{done:true};}};}); const f=k=>{for(const v of src()){if(v===7&&k%4===0)break;if(v===8&&k%4===1)return v;if(v===9&&k%4===2){try{for(const w of src())throw new Error('q');}catch(e){}}}return -1;}; warm(f,N*4); log('return calls',c/N); }
// next replaced during the loop is not seen; next called with this
{ const f=()=>{const o={i:0,next(){if(this!==o)return{done:true};return{value:this.i++,done:this.i>40};},[Symbol.iterator](){return this;}};let s=0;for(const v of o){s+=v;if(v===10)o.next=()=>({done:true});}return s;}; log('cached next',warm(f)); }
// next read once by patterns, spreads, from
{ let gets=0; const src=it(()=>{let i=0;return{get next(){gets++;return()=>({value:i++,done:i>10});},return(){return{};}};}); const f=()=>{const [a,b,c]=src;const [...r]=src;const s=[...src];const t=Array.from(src);const [,x]=src;return a+b+c+r.length+s.length+t.length+x;}; log('one get',warm(f),gets/N); }
{ for(const nx of [undefined,1,{}]) for(const g of [o=>{const [a]=o;return a;},o=>{const []=o;return 'empty';},o=>[...o],o=>Array.from(o),o=>{for(const v of o);}]) { try{log('notfn',typeof nx,String(g(it(()=>({next:nx,return(){log('ret');return{};}})))));}catch(e){log('notfn',typeof nx,e.constructor.name);} } }
// state survives a direct entry that backs out: types change midway
{ const f=()=>{let a=0,b=1,log2='';for(const v of it(()=>({next(){const v=a;a=b;b=v+b;return{value:v,done:false};}}))){if(typeof v==='number'&&v>1e6){a='s';b=2;}if(typeof v==='string'){log2=v;if(v.length>4)break;}}return log2;}; log('types',warm(f)); }
{ class L{constructor(n){this.n=n;this.c=0;}next(){const n=this.n;if(!n)return{done:true,value:undefined};this.n=n.next;this.c++;return{done:false,value:n.v.x};}[Symbol.iterator](){return this;}}
  let h=null;for(let i=0;i<200;i++)h={v:{x:i},next:h}; let m=null;for(let i=0;i<200;i++)m={next:m,v:i%50===3?null:{x:-i}};
  const f=k=>{const l=new L(k%7===6?m:h);let s=0;try{for(const v of l)s+=v;}catch(e){return e.constructor.name+l.c+(l.n===null)+s;}return s+':'+l.c;}; const rs=[];for(let i=0;i<210;i++)rs.push(f(i)); log('list',rs.slice(200).join()); }
// garbage collection with young values behind old holders
{ const keep=[];class Q{constructor(){this.head=null;this.tail=null;}push(v){const n={v,next:null};if(this.tail)this.tail.next=n;else this.head=n;this.tail=n;}next(){const n=this.head;if(!n)return{done:true,value:undefined};this.head=n.next;if(!this.head)this.tail=null;return{value:n.v,done:false};}[Symbol.iterator](){return this;}}
  const q=new Q();keep.push(q);let s=0,t=0;for(let r=0;r<R;r++){for(let i=0;i<500;i++){q.push({id:r*500+i,pad:[i,r]});t=(t+r*500+i+i-r)|0;}for(const o of q){s=(s+o.id+o.pad[0]-o.pad[1])|0;}}log('queue',s===t,q.head,q.tail); }
{ const src=n=>it(()=>{let i=0,cur=null;return{next(){if(i>=n)return{done:true};cur={prev:cur,i:i++};return{value:cur,done:false};}};}); let s=0;for(let r=0;r<R;r++){let last;for(const o of src(800))last=o;let d=0;while(last){d+=last.i;last=last.prev;}s+=d;}log('chain',s/R); }
// recursion through next, nested loops, inner iterators
{ class T{constructor(l,v,r){this.l=l;this.v=v;this.r=r;}[Symbol.iterator](){const st=[];let c=this;return{next(){while(c){st.push(c);c=c.l;}if(!st.length)return{value:undefined,done:true};const n=st.pop();c=n.r;return{value:n.v,done:false};}};}}
  const mk=(a,b)=>{if(a>b)return null;const m=(a+b)>>1;return new T(mk(a,m-1),m,mk(m+1,b));};const t=mk(1,500);const f=()=>{let s=0,p=0;for(const v of t){if(v<p)throw 1;p=v;s+=v;}return s;};log('tree',warm(f)); }
{ const map=(s,g)=>it(()=>{const i=s[Symbol.iterator]();return{next(){const r=i.next();return r.done?r:{value:g(r.value),done:false};},return(){return i.return?i.return():{};}};});const rg=n=>it(()=>{let i=0;return{next:()=>i<n?{value:i++,done:false}:{value:undefined,done:true}};});
  const f=()=>{let s=0;for(const v of map(map(rg(100),x=>x*2),x=>x+1))s+=v;return s;};log('map',warm(f),[...map(rg(5),x=>x*x)].join(),Array.from(rg(4),(x,i)=>x+i).join(),new Set(map(rg(9),x=>x%3)).size,new Map(map(rg(3),x=>[x,x*x])).get(2),Math.max(...rg(7)),Object.fromEntries(map(rg(2),x=>['k'+x,x])).k1); }
{ let depth=0; const rec=it(function(){let i=0;return{next(){if(i>=2)return{value:undefined,done:true};i++;let s=0;if(depth<6){depth++;for(const v of rec)s+=v;depth--;}return{value:s+1,done:false};}};}); const f=()=>{let s=0;for(const v of rec)s+=v;return s;};log('recursive',warm(f)); }
{ const f=()=>{const o={i:0,next(){this.i++;if(this.i%3===0)return this.next();return{value:this.i,done:this.i>50};},[Symbol.iterator](){return this;}};let s=0;for(const v of o)s+=v;return s;};log('self call',warm(f)); }
// frozen and sealed holders, const captures, args
{ const f=k=>{const o={i:0,next(){this.i++;return{value:this.i,done:this.i>20};},[Symbol.iterator](){return this;}};let s=0,n=0;if(k%2)Object.freeze(o);for(const v of o){s+=v;if(++n>60)break;}return s+':'+n;};warm(f);log('frozen',f(0),f(1)); }
{ 'use strict'; const f=()=>{let n=0;for(const v of it(()=>({next(){return{value:arguments.length,done:++n>30};}})))if(v!==0)return 'args '+v;return n;};log('arguments',warm(f)); }
{ const f=()=>{let s=0;for(const [a,{b=5}] of it(()=>{let i=0;return{next(){return i<30?{value:[i,i++%2?{b:1}:{}],done:false}:{done:true};}};}))s+=a*b;return s;};log('patterns',warm(f)); }
// a write of an object taken back: the guard after it fails, and the call runs again elsewhere
{ class Box{constructor(){this.cur=null;this.n=0;}take(o,k){const old=this.cur;this.cur=o;this.n+=k.step;return old;}}
  const f=r=>{const b=new Box();let s='';const ks=[{step:1},{step:1},{step:1}];for(let i=0;i<60;i++){const k=i===50&&r%5===4?{pad:0,step:2}:ks[i%3];const old=b.take({i},k);s=(old?old.i:'-')+':'+b.cur.i+':'+b.n;}return s;};const rs=[];for(let i=0;i<N+5;i++)rs.push(f(i));log('box',rs.slice(-5).join()); }
{ const mk=()=>{let last=null,n=0;return{put(o){const p=last;last=o;n=n+o.w;return p;},get:()=>last&&last.w+':'+n};};
  const f=r=>{const c=mk();let p;for(let i=0;i<60;i++)p=c.put(i===55&&r%4===3?{x:1,w:'s'}:{w:i});return c.get()+'/'+p.w;};const rs=[];for(let i=0;i<N+4;i++)rs.push(f(i));log('cell',rs.slice(-4).join()); }
{ const keep=[];class S{constructor(){this.a={v:0};this.b={v:0};}swap(o){const t=this.a;this.a=this.b;this.b=o;return t.v+o.d.e;}}const s=new S();keep.push(s);let t=0;
  for(let i=0;i<4000;i++){const o=i%997===0?{v:i,d:{z:0,e:i&3}}:{v:i,d:{e:i&3}};t=(t+s.swap(o)+s.a.v)|0;if((i&63)===0)keep.push([i,{i}]);}log('swap',t,s.a.v,s.b.v,keep.length); }
{ const f=async()=>{let s=0;for await(const v of it(()=>{let i=0;return{next(){return i<9?{value:Promise.resolve(i++),done:false}:{done:true};}};}))s+=v;return s;};(async()=>{for(let i=0;i<30;i++)await f();log('await',await f());function*g(){return yield*it(()=>{let i=0;return{next(v){return i++<9?{value:[i,v],done:false}:{value:'end',done:true};}};});}const k=g();let r=k.next(),z=[];while(!r.done){z.push(r.value.join(':'));r=k.next(z.length);}log('yield*',z.join(),r.value);console.log(out.join('\n'));})(); }
