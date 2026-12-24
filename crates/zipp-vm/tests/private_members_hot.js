// Private members, hot: what a program can see of them. One line per case.
const N = 60;
const clone = globalThis.structuredClone ?? (o => ({ ...o }));
const out=[];const log=(...a)=>out.push(a.map(x=>typeof x==='string'?x:JSON.stringify(x)).join(' '));
const err=f=>{try{return f();}catch(e){return e.constructor.name;}};
function warm(f,n=N){let r;for(let i=0;i<n;i++)r=f(i);return r;}
class A{#x=1;y=2;#z;constructor(z){this.#z=z;}get(){return [this.#x,this.y,this.#z];}set(v){this.#x=v;return this;}inc(){return [this.#x++,++this.#z,this.#x];}static has(o){return #x in o;}static peek(o){return o.#x;}static poke(o,v){o.#x=v;}#m(k){return this.#x*k;}call(k){return this.#m(k);}get #acc(){return this.#z;}set #acc(v){this.#z=v*2;}acc(v){this.#acc=v;return this.#acc;}static isM(o){return #m in o;}static mOf(o){return o.#m;}}
log('basic',warm(i=>new A(i).get()),warm(i=>new A(i).set(5).inc()),warm(i=>new A(i).call(3)),warm(i=>new A(i).acc(4)));
// hidden from every kind of reflection
{ const a=new A(7); const sym=Symbol('s'); a[sym]=1;
  const seen=()=>[Object.keys(a),Object.getOwnPropertyNames(a),Object.getOwnPropertySymbols(a).length,Reflect.ownKeys(a).length,JSON.stringify(a),Object.entries(a),Object.keys(Object.getOwnPropertyDescriptors(a)),Object.keys({...a}),Reflect.ownKeys(Object.assign({},a)).length,Object.values(a)];
  log('reflect',warm(seen)); const k=[];for(const p in a)k.push(p);log('forin',k); const {y,...rest}=a;log('rest',Reflect.ownKeys(rest).length,rest.y===undefined);
  log('names',a['#x']===undefined,a.hasOwnProperty('#x'),'#x' in a,a['@@#3:0']===undefined,Object.hasOwn(a,'y'),Object.getOwnPropertyDescriptor(a,'#x')===undefined); a['#x']='pub';log('public #x',a['#x'],a.get(),Object.keys(a));
  log('eq',err(()=>clone(a).y)); }
// copies are not branded
{ const a=new A(1);for(const c of [{...a},Object.assign({},a),Object.create(a),clone(a),new Proxy(a,{}),Object.create(A.prototype)])log('copy',A.has(c),err(()=>A.peek(c)),err(()=>A.poke(c,1)),A.isM(c),err(()=>typeof A.mOf(c))); log('orig',A.has(a),A.isM(a),A.peek(a)); }
log('non-objects',[1,'s',null,undefined,true].map(v=>err(()=>A.peek(v))+err(()=>A.has(v))));
// every form of write, on a branded object and on others
{ class P{#x=1;static f=[(o)=>{o.#x=2;},o=>{o.#x+=2;},o=>{o.#x++;},o=>{--o.#x;},o=>{o.#x??=3;},o=>{o.#x||=3;},o=>{o.#x&&=3;},o=>{[o.#x]=[4];},o=>{({a:o.#x}={a:5});},o=>{[...o.#x]=[6];},o=>{for(o.#x of [7,8]);},o=>{for(o.#x in {z:1});},o=>{o.#x**=2;},o=>{o.#x=o.#x;}];static v(o){return o.#x;}}
  const f=()=>P.f.map(w=>{const p=new P(),t={};return [err(()=>{w(p);return P.v(p);}),err(()=>w(t)),Reflect.ownKeys(t).length,err(()=>w(Object.create(p)))];});log('write forms',warm(f)); }
// integrity levels do not reach them
{ const f=()=>{const a=new A(3);Object.freeze(a);a.set(9);const r=[a.get(),a.inc(),Object.isFrozen(a),Object.isSealed(a)];'use strict';a.y=5;return [r,a.y];};log('frozen',warm(f)); const s=Object.seal(new A(4));s.set(8);log('sealed',s.get(),Object.isSealed(s),Object.isFrozen(s),err(()=>{'use strict';return delete s.y;})); class O{#p=1;g(){return ++this.#p;}}const o=Object.preventExtensions(new O());log('only private',Object.isFrozen(o),o.g(),Object.isFrozen({})); }
// deletes and dictionary mode
{ const f=()=>{const a=new A(3);for(let i=0;i<40;i++)a['k'+i]=i;delete a.k3;delete a.y;a.set(6);return [a.get(),A.has(a),Object.keys(a).length];};log('dict',warm(f)); }
// one class evaluated many times: each its own names
{ const mk=()=>class K{#v;constructor(v){this.#v=v;}get(){return this.#v;}static of(o){return o.#v;}static has(o){return #v in o;}#p(){return this.#v+1;}p(){return this.#p();}inc(){return ++this.#v;}}; const K1=mk();const k1=new K1(1);
  const rd=(K,o)=>err(()=>K.of(o));warm(()=>rd(K1,k1));warm(()=>k1.get()); const K2=mk(),k2=new K2(2); const f=()=>[rd(K1,k1),rd(K2,k2),rd(K1,k2),rd(K2,k1),K1.has(k1),K1.has(k2),K2.has(k1),K2.has(k2),err(()=>K1.prototype.get.call(k2)),err(()=>K2.prototype.get.call(k1)),k1.p(),k2.p(),err(()=>K1.prototype.p.call(k2)),err(()=>K2.prototype.p.call(k1)),err(()=>K1.prototype.inc.call(k2))];log('twice',warm(f)); }
{ // the second evaluation while a compiled loop over the first runs
  const mk=()=>class{#v=1;static of(o){return o.#v;}static get(o){return o.#v+0;}}; const K1=mk(),k1=new K1();let K2,k2,bad=0,ok=0;const run=(n,at)=>{for(let i=0;i<n;i++){if(i===at){K2=mk();k2=new K2();}const K=K2&&(i&1)?K2:K1;const o=K2&&(i&2)?k2:k1;try{ok+=K.of(o);}catch(e){bad++;}}};run(20000,-1);run(20000,10000);log('mid-loop',ok,bad); }
// hierarchies: same name at two levels, base reads through many layouts
{ class B{#n=1;b(){return this.#n;}sb(v){this.#n=v;}}class C extends B{#n=2;c(){return this.#n;}both(){return [this.b(),this.#n];}}class D extends C{#n=3;q=1;d(){return [this.b(),this.c(),this.#n];}}class E extends B{e=1;f=2;}class F extends B{f=2;e=1;#k=4;g(){return this.#k;}}
  const f=i=>{const o=[new B(),new C(),new D(),new E(),new F()];let s=0;for(const x of o){x.sb(i);s+=x.b();}return [s,o[1].both(),o[2].d(),o[4].g()];};log('levels',warm(f)); }
// return override: stamping any object, twice is an error
{ class R{constructor(o){return o;}}class S extends R{#p=1;static g(o){return o.#p;}static s(o,v){o.#p=v;}static h(o){return #p in o;}}
  const f=()=>{const t={a:1};new S(t);S.s(t,5);const u=[1,2];new S(u);const v=()=>1;new S(v);const w=new Map([[1,2]]);new S(w);return [S.g(t),Object.keys(t),S.g(u),u.length,S.g(v),S.g(w),err(()=>new S(t)),err(()=>new S(u)),S.h({}),S.h(t)];};log('override',warm(f)); log('override frozen',err(()=>new S(Object.freeze({}))),err(()=>new S(Object.preventExtensions([]))));
  class S2 extends R{#q(){return 7;}static c(o){return o.#q();}}const t={};new S2(t);log('override method',S2.c(t),err(()=>new S2(t)),err(()=>S2.c({}))); const p=new Proxy({},{});new S(p);log('proxy',S.g(p),S.h(p)); }
// sub-classes of built-ins
{ class M extends Map{#c=0;set(k,v){this.#c++;return super.set(k,v);}get c(){return this.#c;}}class L extends Array{#c=0;add(v){this.#c++;this.push(v);return this.#c;}}class X extends Error{#code;constructor(m,c){super(m);this.#code=c;}get code(){return this.#code;}}
  log('built-ins',warm(()=>{const m=new M();m.set(1,2);m.set(2,3);const l=new L();l.add(1);return [m.c,m.size,l.add(2),l.length,new X('q',4).code,Object.keys(new X('q',4))];})); }
// initializer order, reads before the add
{ const tr=[];class I{a=tr.push('a');#b=tr.push('b'+(#b in this));c=tr.push('c'+(#b in this));#d=this.#b;constructor(){tr.push('ctor'+this.#d);}}new I();log('order',tr); class J{x=err(()=>this.#y);#y=1;}log('early',new J().x); class Q{#a=(Object.preventExtensions(this),1);}log('closed',err(()=>new Q())); }
// static members
{ class T{static #n=0;static #f(){return T.#n;}static bump(){T.#n+=2;return ++T.#n;}static get #g(){return T.#n*10;}static g(){return T.#g;}static f(){return this.#f();}static r(o){return o.#n;}}class U extends T{}const f=()=>[T.bump(),T.g(),T.f(),err(()=>U.f()),err(()=>T.r(U)),T.r(T)];warm(f);log('static',f(),Object.getOwnPropertyNames(T)); }
// closures, eval, nested classes
{ class W{#v=3;mk(){return()=>this.#v;}ev(){return eval('this.#v+1');}nest(){const o=this;return new class{#w=4;t(){return o.#v+this.#w;}}().t();}each(l){return l.map(x=>x+this.#v);}opt(o){return [o?.#v,this?.#v];}}const f=()=>{const w=new W();return [w.mk()(),w.ev(),w.nest(),w.each([1,2]),w.opt(null),w.opt(w)];};log('scopes',warm(f)); }
// values of every kind, kept across collections
{ class H{#o;#n;#s;constructor(i){this.#o={i};this.#n=i/3;this.#s='s'+i;}sum(){return this.#o.i+this.#n+this.#s.length;}swap(h){const t=this.#o;this.#o=h.#o;h.#o=t;}}const l=[];for(let i=0;i<5000;i++)l.push(new H(i));for(let r=0;r<20;r++)for(let i=0;i<5000;i++)l[i].swap(l[(i*7+r)%5000]);let s=0;for(const h of l)s+=h.sum();log('gc',Math.round(s)); }
{ class Z{#a=0;#b=0n;#c=[];step(i){this.#a+=i;this.#a|=0;this.#b+=1n;this.#c.push(i);this.#a??=1;this.#a&&=this.#a;return this.#c.length;}end(){return [this.#a,String(this.#b),this.#c.at(-1)];}}const z=new Z();for(let i=0;i<20000;i++)z.step(i);log('compound',z.end()); }
{ class V{#k=1;toJSON(){return {k:this.#k};}toString(){return 'V'+this.#k;}valueOf(){return this.#k;}[Symbol.toPrimitive](h){return h==='string'?'p'+this.#k:this.#k+1;}}const v=new V();log('protocols',JSON.stringify({v}),`${v}`,v+1,v*3); }
// constructions a compiled caller makes in line: every shape of class, and what they leave
{ class V2{#x;#y;constructor(x,y){this.#x=x;this.#y=y;}len(){return this.#x*this.#x+this.#y*this.#y;}add(o){return new V2(this.#x+o.#x,this.#y+o.#y);}static is(o){return #x in o&&#y in o;}}
  class C1{#a=1;b=2;#c=this.#a+this.b;constructor(k){this.#a+=k;this.d=this.#c;this.#c=k;}s(){return this.#a*100+this.b*10+this.#c+this.d;}}
  class C2 extends C1{#a=5;e=this.#a;constructor(k,z){super(k+1);this.#a=z;this.f=this.#a;}t(){return this.#a+this.e*10+this.f*100;}}
  class C3 extends C2{#m(){return 9;}get #g(){return this.#z;}#z=4;u(){return this.#m()+this.#g;}static is(o){return #m in o;}}
  class C4{#m(k){return k+1;}#v;constructor(v){this.#v=this.#m(v);}v(){return this.#v;}}
  class C5{#n=0;constructor(k){if(k&1)this.#n=k;else this.odd=1;}n(){return this.#n;}}
  class C6 extends C5{}class C7 extends C6{#n=7;m(){return this.#n;}}
  class C8{#p=(this.q=3);#r=this.#p;constructor(){this.init();}init(){this.w=this.#r;this.#r=8;}r(){return this.#r;}}
  class C9{constructor(){try{this.#late;}catch(e){this.e=e.constructor.name;}}get x(){return this.#late;}#late=2;}
  const f=(n)=>{let s=0,k=[];for(let i=0;i<n;i++){const v=new V2(i,1).add(new V2(1,i));s+=v.len();const a=new C1(i),b=new C2(i,3),c=new C3(1,i),d=new C4(i),e=new C5(i),g=new C7(i),h=new C8(),j=new C9();s+=a.s()+b.s()+b.t()+c.s()+c.t()+c.u()+d.v()+e.n()+g.n()+g.m()+h.r()+j.x;if(i===n-1)k=[a,b,c,d,e,g,h,j].map(o=>Object.keys(o).join()+JSON.stringify(o)).concat([V2.is(v),V2.is(a),C3.is(c),C3.is(b),j.e]);}return [s,k];};
  f(300);log('made in line',f(3000)); }
{ class Q1{#a;#b;constructor(a,b){this.#a=a;this.#b=b;}get(){return [this.#a,this.#b];}}const keep=[];const f=(o)=>{for(let i=0;i<4000;i++){const q=new Q1({i},'s'+i);if(i%500===0)keep.push(q);}return keep.length;};f();f();log('kept',keep.map(q=>q.get()[0].i+q.get()[1]).join()); }
{ const mk=()=>class{#a=1;#b;constructor(b){this.#b=b;}g(){return this.#a+this.#b;}static h(o){return #a in o;}};const A1=mk();const run=(K,n)=>{let s=0;for(let i=0;i<n;i++)s+=new K(i).g();return s;};const r=[run(A1,3000)];const A2=mk();r.push(run(A2,3000),run(A1,3000));const a1=new A1(1),a2=new A2(2);r.push(A1.h(a1),A1.h(a2),A2.h(a1),A2.h(a2),err(()=>A1.prototype.g.call(a2)),a1.g(),a2.g());log('two of one class',r); }
{ class N1{#x=1;constructor(o){if(o)return o;}static r(o){return o.#x;}}class N2 extends N1{#y=2;static r2(o){return [N1.r(o),o.#y];}static h(o){return #y in o;}}const f=()=>{const p=new N2(),t={},u=new N2(t);return [N2.r2(p),err(()=>N2.r2(u)),N2.h(u),Reflect.ownKeys(t).length];};log('returned objects',warm(f,3000)); }
// methods read before their arguments, one body for many subclasses, branches that run late
{ class G0{#n=0;#lim=50;kind='g';#add(k,m){this.#n+=k*m;return this.#n;}#pick(o){return o.#n;}step(k,o){const r=this.#add(k&3,k%2+1);if(this.#n>this.#lim){this.#lim+=this.#lim>>1;this.#n=-this.#n;}return r+this.#pick(o??this);}
    static probe(o,k){return o.#add(k|0,1);}static has(o){return #add in o;}lim(){return this.#lim;}}
  class G1 extends G0{a=1;step(k){return super.step(k+1)*2;}}class G2 extends G1{#n=9;b=2;#add(k){return k*this.#n--;}step(k,o){return super.step(k,o)+this.#add(k&1);}}
  class G3 extends G0{c=1;}class G4 extends G0{d=1;}class G5 extends G0{e=1;}class G6 extends G0{f=1;}class G7 extends G0{g=1;}class G8 extends G0{h=1;}class G9 extends G0{i=1;}class G10 extends G0{j=1;}class G11 extends G0{k=1;}
  const all=[G0,G1,G2,G3,G4,G5,G6,G7,G8,G9,G10,G11];
  const run=(m,n)=>{const os=all.slice(0,m).map(K=>new K());let h=0;for(let i=0;i<n;i++){const o=os[i%m];h=(h*31+o.step(i,os[(i*7)%m]))|0;if(G0.has(o))h++;}return [h,os.map(o=>o.lim())];};
  for(const m of [1,2,3,12,5])log('subclasses',m,run(m,2000),run(m,3000));
  const bad=[{},null,3,[],Object.create(new G0),new Proxy(new G0,{}),G0];const g=new G0();let e=0;for(let i=0;i<4000;i++){const o=i%5?g:bad[(i/5|0)%bad.length];try{G0.probe(o,1);}catch(x){e+=x instanceof TypeError;}}log('wrong receivers',e,G0.probe(g,0));
  const dk=()=>{const o=new G3();for(let i=0;i<60;i++)o['p'+i]=i;delete o.p7;return o;};const ds=[dk(),new G3(),dk(),new G4()];let t=0;for(let i=0;i<4000;i++)t=(t+ds[i&3].step(i))|0;log('dictionaries',t,ds.map(o=>o.lim())); }
// an initializer that reads its own fields, run twice over one object
{ class O1{constructor(o){return o;}}class O2 extends O1{#a=1;#b=this.#a+1;#c=this.#a+this.#b;static g(o){return [o.#a,o.#b,o.#c];}static s(o,v){o.#a=v;}}
  const f=()=>{const o={};new O2(o);O2.s(o,40);const r=err(()=>new O2(o));return [r,O2.g(o)];};log('initialized twice',warm(f,3000)); 
  let stop=false;class O3 extends O1{#a=1;#b=(()=>{if(stop)throw new RangeError('x');return this.#a;})();static g(o){return err(()=>o.#a)+','+err(()=>o.#b);}}
  const h=()=>{const o={};stop=true;const r=err(()=>new O3(o));stop=false;const r2=err(()=>new O3(o));return [r,r2,O3.g(o)];};log('initialized in part',warm(h,3000)); }
{ class T0{#v=1;#w=2;static in3(o){return [#v in o,#w in o];}static flip(o,k){if(k>1500)o.#w++;return k>1500?o.#v+o.#w:o.#v;}}const xs=[new T0(),{a:1},new (class extends T0{z=1;})(),[1],()=>1,Object.create(null),{b:1},{c:1},{d:1},{e:1},{f:1},{g:1},{h:1}];let c=0;for(let i=0;i<6000;i++){const r=T0.in3(xs[i%xs.length]);c+=r[0]+2*r[1];}log('in over many',c);let z=0;for(let i=0;i<3000;i++)z+=T0.flip(xs[i&1?0:2],i);log('late branch',z); }
// private methods that are no plain functions, called and read
{ class G{*#g(n){for(let i=0;i<n;i++)yield i;}async #a(){return 1;}async *#b(){yield 1;}#p=(x)=>x+1;static #s(){return this===G;}g(n){return [...this.#g(n)];}r(){return [typeof this.#g,this.#g.name,this.#g===this.#g,(()=>this)().#g(2).next().value];}a(){const p=this.#a();return p instanceof Promise;}b(){const i=this.#b();return typeof i.next;}p(i){return this.#p(i);}static s(){return G.#s();}}class G2 extends G{z=1;}
  const f=i=>{const o=i&1?new G():new G2();return [o.g(3),o.r(),o.a(),o.b(),o.p(1),G.s()];};log('kinds of method',warm(f)); }
console.log(out.join('\n'));
