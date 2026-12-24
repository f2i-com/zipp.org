// Private static members, hot: what a program can see of them. One line per case.
// Private static members, hot: one line per case.
const N = 60;
const out=[];const log=(...a)=>out.push(a.map(x=>typeof x==='string'?x:JSON.stringify(x)).join(' '));
const err=f=>{try{return f();}catch(e){return e.constructor.name;}};
function warm(f,n=N){let r;for(let i=0;i<n;i++)r=f(i);return r;}
class E{static #serial=0;static #names=[];#id;constructor(n){this.#id=++E.#serial;this.n=n;}get id(){return this.#id;}static count(){return E.#serial;}static reset(){E.#serial=0;}}
log('serial',(()=>{E.reset();let s=0;for(let i=0;i<3000;i++)s+=new E(i).id;return [s,E.count()];})());
class F extends E{static #serial=100;#own;constructor(n){super(n);this.#own=F.#serial++;}get own(){return this.#own;}static count2(){return [F.#serial,F.count(),super.count()];}}
log('derived',(()=>{E.reset();let s=0;for(let i=0;i<3000;i++){const f=new F(i);s+=f.id*2+f.own;}return [s,F.count2()];})());
class M{static #c=0;static #m(k){return M.#c+=k;}static #g(){return this.#c;}static call(k){return M.#m(k);}static viaThis(){return this.#g();}static get #acc(){return M.#c*2;}static set #acc(v){M.#c=v;}static acc(v){M.#acc=v;return M.#acc;}static has(o){return [#c in o,#m in o,#acc in o];}static raw(){return M.#m;}static fn=null;static wr(){M.#m=1;}static peek(o){return o.#c;}static poke(o,v){return o.#c=v;}}
log('methods',warm(i=>[M.call(1)>0,M.viaThis()>0,M.acc(i),typeof M.raw(),M.raw().name,M.raw()===M.raw()]),err(()=>M.wr()));
class Sub extends M{}
log('receivers',warm(()=>[err(()=>Sub.viaThis()),err(()=>M.peek(Sub)),err(()=>M.poke(Sub,1)),err(()=>M.peek({})),err(()=>M.peek(new M)),err(()=>M.peek(null)),M.has(M),M.has(Sub),M.has(new M),M.peek(M)>0]));
log('late sub',(()=>{const r=[];for(let i=0;i<400;i++){const K=i<300?M:Sub;r[i]=err(()=>M.peek(K));}return [typeof r[299],r[300],r[399]];})());
// writes of every kind, and values of every type
class W{static #v=1;static f=[()=>W.#v=2,()=>W.#v+=2,()=>W.#v++,()=>--W.#v,()=>W.#v**=2,()=>W.#v??=9,()=>W.#v||=9,()=>W.#v&&=3,()=>[W.#v]=[4],()=>({a:W.#v}={a:5}),()=>W.#v='s',()=>W.#v+='t',()=>W.#v={z:1},()=>W.#v=null,()=>W.#v??=[7],()=>W.#v=1.5,()=>W.#v=10n,()=>W.#v=()=>W.#v.name,()=>W.#v()];static get(){return typeof W.#v==='bigint'?'n'+W.#v:typeof W.#v==='function'?W.#v():W.#v;}}
log('writes',warm(()=>W.f.map(f=>{f();return W.get();})));
// a function in a static field, called and replaced
class C{static #cb=x=>x+1;static run(x){return C.#cb(x);}static set(f){C.#cb=f;}}
log('callback',(()=>{C.set(x=>x+1);let s=0;for(let i=0;i<3000;i++){if(i===2000)C.set(x=>x*2);s+=C.run(i);}return s;})(),err(()=>{C.set(3);C.run(1);}));
// hidden from reflection, out of reach of integrity levels
class R{static a=1;static #p=2;static #q(){}static g(){return ++R.#p;}}
log('reflect',[Object.keys(R),Object.getOwnPropertyNames(R),Object.getOwnPropertySymbols(R).length,Reflect.ownKeys(R).length,Object.keys(Object.getOwnPropertyDescriptors(R)),Object.keys({...R}),JSON.stringify(Object.assign({},R)),'#p' in R]);
{const k=[];for(const x in R)k.push(x);log('forin',k);}
Object.freeze(R);log('frozen',warm(()=>R.g()),Object.isFrozen(R),err(()=>{'use strict';R.a=5;}),R.a);
log('sealed first',err(()=>class S{static #s=(Object.preventExtensions(this),1);static g(){return S.#s;}}));
log('too early',err(()=>class S{static a=S.#s;static #s=1;}),(()=>{const r=[];class S{static x=r.push(err(()=>S.#s));static #s=5;static y=r.push(S.#s);static{r.push(++S.#s);this.#s=9;}static g(){return S.#s;}}r.push(S.g());return r;})());
// the class grows, shrinks and is frozen while compiled code runs
class G{static #n=0;static tick(){return ++G.#n;}static n(){return G.#n;}}
log('changing',(()=>{for(let i=0;i<6000;i++){if(i===1000)G.extra=1;if(i===2000)delete G.extra;if(i===3000)for(let j=0;j<20;j++)G['k'+j]=j;if(i===4000)Object.defineProperty(G,'z',{get(){return 1;}});if(i===5000)Object.freeze(G);G.tick();}return G.n();})());
// one class evaluated many times: each its own members
{ const mk=()=>class K{static #v=0;static #w(){return 'w'+K.#v;}static inc(){return ++K.#v;}static of(k){return k.#v;}static w(){return K.#w();}static set(v){K.#v=v;}#i=K.inc();i(){return this.#i;}};
  const K1=mk();for(let i=0;i<500;i++)K1.inc();const a=[K1.of(K1),K1.w()];const K2=mk();for(let i=0;i<500;i++){K1.inc();K2.inc();K2.inc();}
  log('twice',a,K1.of(K1),K2.of(K2),err(()=>K1.of(K2)),err(()=>K2.of(K1)),K1.w(),K2.w(),new K1().i(),new K2().i(),(K2.set('q'),K1.of(K1)),K2.w());
  const Ks=[];for(let i=0;i<30;i++){const K=mk();for(let j=0;j<=i;j++)K.inc();Ks.push(K);}log('thirty',Ks.map(K=>K.of(K)),warm(()=>Ks.reduce((s,K)=>s+K.of(K),0))); }
{ const mk=()=>class{static #v=1;static bump(k){k.#v++;return k.#v;}};const K1=mk();let K2,n=0,bad=0;for(let i=0;i<20000;i++){if(i===10000)K2=mk();try{n+=K1.bump(K2&&(i&1)?K2:K1)&1;}catch{bad++;}}log('mid-loop',n,bad); }
// nested classes reach the outer one's
class O{static #total=0;static Inner=class I{static #made=0;constructor(){O.#total++;I.#made++;}static made(){return I.#made;}};static total(){return O.#total;}}
log('nested',(()=>{for(let i=0;i<3000;i++)new O.Inner();return [O.total(),O.Inner.made()];})());
// kinds of method and of code
class A{static #n=0;static async #a(){return ++A.#n;}static *#g(k){for(let i=0;i<k;i++)yield A.#n;}static #r=(...xs)=>xs.length+A.#n;static go(){const p=A.#a();return [p instanceof Promise,[...A.#g(3)].length,A.#r(1,2)-A.#n];}static ev(){return eval('A.#n>0&&#n in A');}static try_(){try{A.#n++;throw 1;}catch{return A.#n>0;}finally{A.#n--;}}}
log('kinds',warm(()=>A.go()),warm(()=>A.ev()),warm(()=>A.try_()));
// a constructor that gives back a class value: private elements of an instance on it
class Ret{constructor(o){return o;}}class Tag extends Ret{#t;static #t2=7;#m(){return 'm';}constructor(o,t){super(o);this.#t=t;}static t(o){return o.#t;}static m(o){return o.#m();}static t2(o){return o.#t2;}}
{ const v=class V{static x=1;};new Tag(v,3);new Tag(Tag,4);log('tagged classes',warm(()=>[Tag.t(v),Tag.m(v),Tag.t(Tag),Tag.m(Tag),Tag.t2(Tag),err(()=>Tag.t2(v)),Object.keys(v),Object.getOwnPropertyNames(Tag)])); }
// many objects through the static, collected in between
class P{static #last=null;static #all=new Map();static put(i){P.#last={i,p:null};P.#all.set(i&63,P.#last);return P.#last.i;}static sum(){let s=0;for(const v of P.#all.values())s+=v.i;return s;}}
log('objects',(()=>{for(let i=0;i<200000;i++)P.put(i);return P.sum();})());
class Cnt{static #a=0;static #b=0;static loop(n){for(let i=0;i<n;i++){Cnt.#a+=i;Cnt.#b^=Cnt.#a;}return [Cnt.#a,Cnt.#b];}}
log('loop',Cnt.loop(100000),Cnt.loop(10));
console.log(out.join('\n'));
