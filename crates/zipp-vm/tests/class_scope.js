// The scope a class gives to the functions written in it: private names, the
// class's own name and `super`, from nested functions, evals, static fields
// and static blocks, for a class evaluated once and more than once.

{ // rep
function mk(n){return class C{static n=n;static who=function(){return C.n;};static arr=()=>C.n;static{const t=this;this.blk=function(){return C.n;};this.sup=()=>super.zz;}static obj={m(){return C.n;}};static cls=class{static q(){return C.n;}};static ev=eval("(function(){return C.n;})");}}
const A=mk(1),B=mk(2);
console.log(A.who(),B.who(),A.arr(),B.arr(),A.blk(),B.blk(),A.obj.m(),B.obj.m(),A.cls.q(),B.cls.q(),A.ev(),B.ev());
function par(p){class D extends p{static a=function(){return D;};static b=super.v;static c=()=>super.v;static d=[1].map(()=>super.v)[0];}return D;}
const D1=par(class{static v=1}),D2=par(class{static v=2});console.log(D1.a()===D1,D2.a()===D2,D1.b,D2.b,D1.c(),D2.c(),D1.d,D2.d);
}
{ // in2
const err=f=>{try{return f();}catch(e){return e.constructor.name;}};
class X{#f=9;#m(){return 'xm';}static #s=8;}
class A{#f=1;#m(){return 'am';} static #s=1;
 t(o){function inner(x){return [#m in x,#f in x,err(()=>x.#f),err(()=>x.#m()),err(()=>x.#s)];}return inner(o);}
 u(o){const k=3;const h=function(x){return [k,#m in x,#f in x];};return h(o);}
 v(o){class In{static q(x){return [#m in x,#f in x];}}return In.q(o);}
 w(o){return {z(x){return [#m in x,#f in x]}}.z(o);}
 y(o){function* g(x){yield #m in x;yield #f in x;}return [...g(o)];}
 z(o){return [o].map(function(x){return err(()=>x.#f)})[0];}}
const a=new A(),x=new X();
for(const k of 'tuvwyz')console.log(k,JSON.stringify(a[k](a)),JSON.stringify(a[k](x)));
}
{ // in3
const err=f=>{try{return f();}catch(e){return e.constructor.name;}};
class X{#f=9;#m(){return 'xm';}static #s=8;get #g(){return 'xg';}}
const x=new X();
class A{#f=1;#m(){return 'am';}static #s=1;get #g(){return 'ag';}
 e1(o){return eval("function q(y){return [#m in y,err(()=>y.#f)]} q(o)");}
 e2(o){return eval("(function q(y){return [#m in y,err(()=>y.#f)]})(o)");}
 e3(o){return eval("({q(y){return [#m in y,err(()=>y.#g)]}}).q(o)");}
 e4(o){return eval("function q(y){function r(z){return #f in z} return r(y)} q(o)");}
 e5(o){let k=1;return eval("function q(y){return [k,#m in y]} q(o)");}
 a1(o){async function g(y){return #m in y} return g(o);}
 g1(o){const ob={get v(){return function(y){return #m in y}}};return ob.v(o);}
 n5(o){function a(y){function b(y){function c(y){function d(y){function e(y){return #m in y}return e(y)}return d(y)}return c(y)}return b(y)}return a(o);}
 fld=function(y){return [#f in y,err(()=>y.#m())];};
 static sf=function(y){return [#s in y,err(()=>y.#s)];};
 static{this.sb=function(y){return [#s in y,#f in y];};}
 static h=[].concat(function(y){return #f in y});
 [(function(){return 'ck'})()](y){return #f in y;}
 df(o,p=function(y){return #m in y}){return p(o);}
}
const a=new A();const out=[];
for(let r=0;r<40;r++)for(const n of ['e1','e2','e3','e4','e5','g1','n5','fld','ck','df'])if(r%39==0||n[0]!='e'||r<3)out.push(n+JSON.stringify([a[n](a),a[n](x)]));
out.push(JSON.stringify([A.sf(A),A.sf(X),A.sb(A),A.sb(X),A.sb(a),A.h[0](a),A.h[0](x)]));
class Mk{static make(){return class{#p=1;t(o){function i(y){return #p in y}return i(o)}}}}
const [P,Q]=[Mk.make(),Mk.make()];const p=new P,q=new Q;
for(let r=0;r<40;r++)out.push([p.t(p),p.t(q),q.t(p),q.t(q)].join());
console.log([...new Set(out)].join('\n'));
Promise.all([a.a1(a),a.a1(x)]).then(v=>console.log('async',v.join()));
}
{ // st
class S{static #s=0;static f=function(y){return #s in y};static g=(()=>{const k=1;return function(y){return [k,#s in y]}})();static{const j=2;this.h=function(y){return [j,#s in y]};}}
class T{static #s=0;}
console.log(S.f(S),S.f(T),S.g(S),S.g(T),S.h(S),S.h(T));
}
{ // nm
const sy=Symbol('q');let n=0;const k={toString(){n++;return 'kk'}};
class A{static ['a'+1]=()=>{};static [sy]=function(){};static [k]=class{};static [2]=()=>{};['i'+1]=()=>{};[sy]=()=>{};[k]=function(){};static ['named']=function nn(){};static ['cs']=class{static name='own'};}
const a=new A();console.log(JSON.stringify([A.a1.name,A[sy].name,A.kk.name,A[2].name,a.i1.name,a[sy].name,a.kk.name,A.named.name,A.cs.name,n]));
}
{ // st2
const err=f=>{try{return f();}catch(e){return e.constructor.name;}};
function mk(n,B){
  let loc=n*10, cnt=0;
  return class C extends (B||Object){
    static n=n; static plain=loc+1; static self=C; static selfn=C.n; static thisn=this.n;
    static bump=(cnt++,loc+=1,()=>cnt+loc);
    static inc=()=>{cnt++;loc++;return [cnt,loc,C.n,this===C];};
    static nt=new.target; static nt2=(()=>new.target)();
    static #p=C.n+100; static getp(o){return o.#p;} static has=o=>#p in o; static pp=this.#p+this.#p; static upd=(this.#p+=1,C.#p++);
    static nested=class{static q=C.n;static r=()=>C.n;m(){return C.n;}static #z=C.#p;static z(){return this.#z;}};
    static ob={m(){return C.n;},get g(){return C.n;},f:function(){return C.n;},a:()=>C.n,s:super.toString===super.toString};
    static ['c'+n]=(()=>C.n)(); static ['d']=super.name; static ev=eval('C.n+loc'); static ev2=eval('(()=>C.n)')();
    static anon=function(){}; static anonA=()=>{}; static anonC=class{}; static ['anon'+1]=()=>{};
    static gen=function*(){yield C.n;}; static as=async()=>C.n;
    static{this.blk=C.n;this.bf=()=>C.n;this.bsup=super.name;this.nb=function(){return [C.n,#p in C];};}
    static arr=[1,2,3].map(x=>x*C.n); static tpl=`${C.n}-${(()=>C.n)()}`;
    static cur=()=>[cnt,loc];
  };
}
const out=[];
const show=c=>[c.n,c.plain,c.self===c,c.selfn,c.thisn,c.bump(),c.inc(),c.nt===undefined,c.nt2===undefined,c.getp(c),c.has(c),c.pp,c.upd,c.nested.q,c.nested.r(),new c.nested().m(),c.nested.z(),c.ob.m(),c.ob.g,c.ob.f(),c.ob.a(),c.ob.s,c['c'+c.n],c.d,c.ev,c.ev2,c.anon.name,c.anonA.name,c.anonC.name,c.anon1.name,[...c.gen()],c.blk,c.bf(),c.bsup,c.nb(),c.arr,c.tpl,c.cur()];
const cs=[mk(1),mk(2),mk(3,class Base{static name='bb';})];cs.push(mk(4,cs[1]));
for(const c of cs)out.push(JSON.stringify(show(c)));
for(const a of cs)for(const b of cs)out.push([a.has(b),err(()=>a.getp(b))].join());
out.push(Object.getOwnPropertyNames(cs[0]).join());
function dec(v,c){return c.kind==='class'?v:undefined;}
var glob=5;class G{static a=glob;static b=()=>glob;static c=this.b()+1;static d=(()=>{var q=1;return q+G.c;})();static #s=[1].concat(2);static e=G.#s?.length;static f=G?.#s;static g=typeof G;static h=delete G.zz;static i=(G.a=9,G.a);}
out.push(JSON.stringify([G.a,G.b(),G.c,G.d,G.e,G.f,G.g,G.h,G.i]));
out.push(err(()=>class Z{static x=(()=>Z.y.z)();}));
out.push(err(()=>{class Y{static x=Y2;} let Y2=1;}));
let fails=0;for(let i=0;i<300;i++){const c=mk(i);if(c.inc()[2]!==i||c.ob.f()!==i||c.nested.r()!==i)fails++;}out.push('fails '+fails);
function* gen(){class Q{static a=()=>Q;static b=1;}yield Q.a()===Q;}out.push([...gen()].join());
console.log(out.join('\n'));
Promise.all(cs.map(c=>c.as())).then(v=>console.log(v.join()));
}
