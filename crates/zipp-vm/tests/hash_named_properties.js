// A property whose name begins with "#" is an ordinary one, whatever private
// names the class has: one line per case, each run often enough to compile.
const N = 60;
const t=(n,f)=>{let r;try{for(let i=0;i<N;i++)r=f(i);r=typeof r==="string"?r:JSON.stringify(r);}catch(e){r="THROW "+e.constructor.name;}console.log(n+": "+r);};
const err=f=>{try{return f();}catch(e){return e.constructor.name;}};
class S { static #m(){return 1} static #f=2; static get #g(){return 3} static set #g(v){S.#f=v} static t(){return [S.#m(),S.#f,S.#g]} static w(){S.#g=9;return S.#f} static has(o){return #m in o} }
t("static public then private call",()=>{S["#m"]="pub";S["#f"]="p2";S["#g"]="p3";S.f0?.();return S.t()});
t("static public read",()=>[S["#m"],S["#f"],S["#g"]]);
t("static names",()=>Object.getOwnPropertyNames(S)); t("static keys",()=>Object.keys(S)); t("ownKeys",()=>Reflect.ownKeys(S));
t("hasOwn",()=>[S.hasOwnProperty("#m"),"#g" in S,"#zz" in S]); t("write",()=>S.w());
t("delete",()=>{const a=delete S["#m"];return [a,S["#m"],S.t()]});
t("untouched read",()=>{class Q{static #m(){return 1} static t(){return Q.#m()}} return [String(Q["#m"]),"#m" in Q,Q.hasOwnProperty("#m"),Q.t()]});
class I { #m(){return 1} #f=2; get #g(){return 3} t(){return [this.#m(),this.#f,this.#g]} }
t("inst",()=>{const i=new I;i["#m"]="a";i["#f"]="b";i["#g"]="c";return [i.t(),i["#m"],i["#f"],i["#g"],Object.keys(i),JSON.stringify(i),{...i}]});
t("proto",()=>{I.prototype["#m"]="z";const i=new I;return [i["#m"],i.t(),Object.keys(I.prototype)]});
t("plain",()=>{const o={"#fff":"w","#x":1};o["#y"]=2;let k=[];for(const q in o)k.push(q);return [Object.keys(o),Object.entries(o),k,JSON.stringify(o),{...o},o.hasOwnProperty("#fff"),"#x" in o,Object.assign({},o),Object.getOwnPropertyNames(o)]});
t("fn",()=>{function f(){} f["#a"]=1;return [Object.keys(f),f["#a"],"#a" in f]});
t("arr",()=>{const a=[1];a["#a"]=1;return [Object.keys(a),a["#a"],"#a" in a]});
t("class pub literal",()=>{class C{["#p"]=1;"#q"=2;static "#r"=3;"#s"(){return 4}static "#t"(){return 5}} const c=new C;return [Object.keys(c),c["#s"](),C["#t"](),C["#r"],Object.keys(C),Object.getOwnPropertyNames(C.prototype),Object.getOwnPropertyNames(C)]});
t("inherit static",()=>{class B extends S{} S["#k"]=7;return [B["#k"],"#k" in B]});
t("proxy",()=>{const p=new Proxy({"#a":1},{});return [Object.keys(p),p["#a"],"#a" in p]});
t("json parse",()=>{const o=JSON.parse('{"#a":1,"b":2}');return [o,Object.keys(o)]});
t("defineProperty",()=>{const o={};Object.defineProperty(o,"#a",{value:1,enumerable:true});return [o,Object.getOwnPropertyDescriptor(o,"#a")]});
t("map groupBy",()=>Object.groupBy(["#a","b"],x=>x)); t("destruct",()=>{const {"#a":q,...r}={"#a":1,"#b":2};return [q,r]});
class H { #a=1; #b=2; "#a"=10; ["#b"]=20; "#c"=30; get(){return this.#a+this["#a"]*100+this["#c"]} bump(){this.#a++;this["#a"]--;return [this.#a,this["#a"],this.#b,this["#b"]]} "#m"(k){return "pub"+k} #m(k){return "priv"+k} both(k){return this.#m(k)+this["#m"](k)} get "#v"(){return "gp"} get #v(){return "gq"} vs(){return this.#v+this["#v"]} static has(o){return [#a in o,"#a" in o,#m in o,"#m" in o]} static "#s"(){return 1} static #s(){return 2} static ss(){return [H["#s"](),H.#s()]} set "#w"(v){this.w=v} ws(v){this["#w"]=v;return this.w}}
{const h=new H;t("hot both",i=>h.both(i));t("hot get",()=>h.get());t("hot vs",()=>h.vs());t("hot ss",()=>H.ss());t("hot ws",i=>h.ws(i));t("hot has",()=>[H.has(h),H.has({"#a":1,"#m":2}),H.has(H.prototype)]);t("bump",()=>new H().bump());t("own",()=>[Object.keys(h),Object.getOwnPropertyNames(H.prototype),Object.getOwnPropertyNames(H)]);}
t("loop own",()=>{const o={"#x":0};for(let i=0;i<300;i++)o["#x"]+=i;return o});
t("loop computed",()=>{const o={},k=["#p","#q","r"];for(let i=0;i<300;i++)o[k[i%3]]=(o[k[i%3]]||0)+i;return o});
t("loop inherit",()=>{const p={"#i":3},o=Object.create(p);let s=0;for(let i=0;i<200;i++)s+=o["#i"];return [s,"#i" in o,Object.hasOwn(o,"#i")]});
t("loop method",()=>{const o={"#f"(x){return x+1}};let s=0;for(let i=0;i<200;i++)s=o["#f"](s);return s});
t("loop array",()=>{const a=[1,2];a["#n"]=0;for(let i=0;i<200;i++)a["#n"]+=a[i&1];return [a["#n"],a.length,Object.keys(a)]});
t("loop miss",()=>{const o={a:1};let s=0;for(let i=0;i<200;i++)s+=o["#zz"]===undefined?1:0;return s});
t("ctor",()=>{class K{constructor(i){this["#i"]=i;this.j=1;}}let s=0;for(let i=0;i<200;i++)s+=new K(i)["#i"];return [s,new K(4)]});
t("function ctor",()=>{function F(i){this["#i"]=i;}F.prototype["#g"]=function(){return this["#i"]};let s=0;for(let i=0;i<200;i++)s+=new F(i)["#g"]();return [s,Object.keys(new F(1))]});
t("delete own",()=>{const h=new H;const r=[delete h["#a"],"#a" in h,h.bump()];return r});
t("frozen",()=>{const h=Object.freeze(new H);h["#a"]=5;h.bump;return [h["#a"],h.get(),Object.isFrozen(h)]});
t("frozen class",()=>{class K{static #n=1;static "#n"=2;static #m(){return 1}static g(){K.#n++;return [K.#n,K["#n"],K.#m()]}}Object.freeze(K);return [K.g(),err(()=>{"use strict";K["#n"]=5}),Object.isFrozen(K)]});
t("sub",()=>{class D extends H{"#c"=7;#a=9;own(){return [this.#a,this["#a"],this["#c"],super["#m"](1)]}}const d=new D;return [d.own(),d.get(),Object.keys(d)]});
t("forin",()=>{const r=[];for(const k in new H)r.push(k);return r});
t("descriptors",()=>[Object.keys(Object.getOwnPropertyDescriptors(new H)),Object.getOwnPropertyDescriptor(H.prototype,"#v").get.name,Object.getOwnPropertyDescriptor(H,"#s").value.name,Object.getOwnPropertySymbols(H).length,Object.getOwnPropertySymbols(new H).length,Reflect.ownKeys(H)]);
t("names",()=>{class K{#f=()=>1;"#g"=()=>1;#h=function(){};n(){return [this.#f.name,this["#g"].name,this.#h.name,this.#m.name]}#m(){}}return new K().n()});
t("proxy traps",()=>{const seen=[];const p=new Proxy(new H,{get(o,k,r){seen.push(k);return Reflect.get(o,k)},has(o,k){seen.push("has "+String(k));return k in o}});p["#a"];p["#m"](1);"#a" in p;return [seen,err(()=>H.prototype.get.call(p))]});
t("reflect",()=>[Reflect.has(new H,"#a"),Reflect.get(new H,"#a"),Reflect.get(new H,"#v"),Reflect.set(new H,"#w",1),Reflect.has(H,"#s"),Reflect.has(H,"#t"),Reflect.deleteProperty(new H,"#a")]);
t("at names",()=>{const o={"@@#a":1,"@@#3:0":2,"@@iterator":3};class K{#a=5;"@@#a"=6;static "@@#s"=7;static #s=8;r(){return [this.#a,this["@@#a"],K.#s,K["@@#s"]]}}const k=new K;return [o,k.r(),Object.keys(k),Object.keys(K),k["@@#3:0"],"@@#s" in K]});
t("eval",()=>{class K{#a=1;"#a"=2;r(){return eval("[this.#a,this['#a'],#a in this,'#a' in this]")}}return new K().r()});
t("undeclared",()=>err(()=>eval("class K{r(){return this.#q}}")));
t("json reviver",()=>JSON.parse('{"#a":{"#b":[1]}}',(k,v)=>k==="#b"?2:v));
t("messages",()=>{const m=[];class K{#p=1;static g(o){return o.#p}static c(o){return o.#q()}#q(){}}for(const f of [()=>K.g({}),()=>K.c({}),()=>K.g(null)])try{f()}catch(e){m.push(e instanceof TypeError,e.message.includes("@@"))}return m});
