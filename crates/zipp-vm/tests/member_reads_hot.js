// Hot member reads whose receiver is a class, a function, a built-in object
// or `new.target`, before and after what answers them changes.
const out = [];
const show = (v) => typeof v === 'function' ? 'f:' + v.name : typeof v === 'object' && v ? 'o' : String(v);
const hot = (f, ...a) => { let v; for (let i = 0; i < 300; i++) v = f(...a); return v; };
const attempt = (f) => { try { return show(f()); } catch (e) { return e.constructor.name; } };
const say = (tag, ...v) => out.push(tag + ' ' + v.map(show).join(','));

// new.target
{
  class Shape { static made = 0; static kind = 'shape'; constructor(n) { Shape.made++; this.kind = new.target.kind; this.n = n; } }
  class Circle extends Shape { static kind = 'circle'; }
  class Square extends Shape { static kind = 'square'; constructor(n) { super(n); this.own = new.target === Square; } }
  class Tile extends Square { }
  const one = (C) => { let s = ''; for (let i = 0; i < 400; i++) { const o = new C(i); if (i % 80 === 0) s += o.kind + o.n + (o.own ?? '-') + ' '; } return s; };
  const direct = () => { let s = ''; for (let i = 0; i < 400; i++) { const a = new Shape(i), b = new Circle(i), c = new Square(i), d = new Tile(i); if (i % 130 === 0) s += a.kind + b.kind + c.kind + d.kind + c.own + d.own + ' '; } return s; };
  const plain = () => { let o; for (let i = 0; i < 400; i++) o = new Shape(i); return o.kind + o.n; };
  say('shapes', one(Shape), one(Circle), one(Square), one(Tile), direct(), plain());
  Shape.kind = 'SHAPE'; delete Circle.kind;
  say('changed', one(Shape), one(Circle), direct(), plain());
  let gets = 0;
  Object.defineProperty(Shape, 'kind', { get() { gets++; return 'g' + (this === Shape); }, configurable: true });
  say('getter', one(Shape), one(Circle), direct(), plain(), gets);
  delete Shape.kind;
  say('gone', one(Shape), one(Square), direct(), plain(), Shape.made);
  const viaReflect = () => { let o; for (let i = 0; i < 300; i++) o = Reflect.construct(Shape, [i], Square); return o; };
  say('reflect', viaReflect().kind, viaReflect() instanceof Square, viaReflect().own);
  function Old() { this.t = new.target && new.target.tag; }
  Old.tag = 'T';
  const mk = () => { let o; for (let i = 0; i < 300; i++) o = new Old(); return o.t; };
  const call = () => { const o = {}; for (let i = 0; i < 300; i++) Old.call(o); return o.t; };
  say('function', mk(), call()); Old.tag = 'U'; say('function', mk(), call());
}

// this.constructor
{
  class A { static n = 1; static f() { return this.n; } viaCtor() { return this.constructor.n; } call() { return this.constructor.f(); } ctor() { return this.constructor; } }
  class B extends A { static n = 2; }
  const all = (...os) => os.map((o) => [hot((x) => x.viaCtor(), o), hot((x) => x.call(), o), show(hot((x) => x.ctor(), o))].join('/')).join(' ');
  const a = new A, b = new B, c = new B; c.constructor = A;
  say('constructor', all(a, b, c));
  A.n = 5; say('written', all(a, b, c));
  B.f = function () { return 'own' + this.n; }; say('override', all(a, b, c));
  delete B.f; delete B.n; say('inherited', all(a, b, c));
  B.prototype.constructor = { n: 9, f() { return 'obj'; } }; say('replaced', all(a, b, c));
  delete B.prototype.constructor; say('deleted', all(a, b, c));
  Object.defineProperty(A.prototype, 'constructor', { get() { return B; }, configurable: true }); say('accessor', all(a, b, c));
}

// functions and classes as the receiver of a call
{
  function F() { } F.m = function (x) { return [this === F, x].join(); };
  class C { static m(x) { return [this === C || this.name, x].join(); } static #p = 3; static p() { return this.#p; } }
  class D extends C { }
  const m = (r, x) => hot((q, y) => q.m(y), r, x);
  say('m', m(F, 1), m(C, 2), m(D, 3), hot((q) => q.p(), C), attempt(() => hot((q) => q.p(), D)));
  F.m = (x) => 'arrow' + x; C.m = (x) => 'set' + x; say('m set', m(F, 1), m(C, 2), m(D, 3));
  D.m = 5; say('m bad', attempt(() => m(D, 1))); delete D.m;
  let gets = 0; Object.defineProperty(F, 'm', { get() { gets++; return (x) => 'got' + x; }, configurable: true });
  say('m getter', m(F, 1), gets >= 300);
  delete F.m; say('m gone', attempt(() => m(F, 1)));
  Function.prototype.m = function (x) { return 'proto' + x; }; delete C.m; say('m proto', m(F, 1), m(C, 1), m(D, 1)); delete Function.prototype.m;
  say('m none', attempt(() => m(F, 1)), attempt(() => m(D, 1)));
  F.call = () => 'mycall'; say('call', hot((q) => q.call(), F)); delete F.call; say('call', hot((q) => q.call(), F));
  F.apply = 1; say('apply', attempt(() => hot((q) => q.apply(), F))); delete F.apply;
  const inh = Object.setPrototypeOf(function () { }, { m: (x) => 'chain' + x }); say('chain', m(inh, 4));
  const fz = Object.freeze(Object.assign(() => { }, { m: (x) => 'frozen' + x })); say('frozen', m(fz, 5));
  // The same static read at several places, one after another.
  const K = C; K.k = 7;
  const s1 = () => { let s = 0; for (let i = 0; i < 300; i++) s += K.k; return s; };
  const s2 = () => { let s = 0; for (let i = 0; i < 300; i++) s += K.k; return s; };
  say('sites', s1(), s2()); K.k = 8; say('sites', s1(), s2()); delete K.k; say('sites', s1(), s2());
}

// built-in objects
{
  const objs = { arr: [1, 2], map: new Map([[1, 2]]), set: new Set([1]), wm: new WeakMap, ws: new WeakSet, date: new Date(5), prom: Promise.resolve(1), str: 'abc', re: /a/g, num: 5 };
  const reads = [(o) => o.constructor, (o) => o.foo, (o) => o.then, (o) => o.size, (o) => o.length, (o) => o.toString, (o) => o.at];
  const snap = (tag) => { for (const k in objs) { let s = tag + ' ' + k; for (const f of reads) s += ' ' + show(hot(f, objs[k])); out.push(s); } };
  snap('start');
  Object.prototype.foo = 'O'; snap('object');
  Array.prototype.foo = 'A'; Map.prototype.foo = 'M'; String.prototype.foo = 'S'; snap('own level');
  delete Object.prototype.foo; snap('less');
  delete Array.prototype.foo; delete Map.prototype.foo; delete String.prototype.foo; snap('none');
  objs.arr.foo = 'own'; objs.map.foo = 'own'; objs.date.constructor = 1; objs.prom.then = 2; snap('own');
  delete objs.arr.foo; delete objs.map.foo; delete objs.date.constructor; delete objs.prom.then; snap('own gone');
  Object.setPrototypeOf(objs.arr, { foo: 'P' }); Object.setPrototypeOf(objs.set, null); snap('prototype');
  Object.setPrototypeOf(objs.arr, Array.prototype); Object.setPrototypeOf(objs.set, Set.prototype); snap('back');
  for (const P of [Array, String, Map]) Object.defineProperty(P.prototype, 'foo', { get() { return typeof this + this.length; }, configurable: true });
  snap('getter');
  for (const P of [Array, String, Map]) delete P.prototype.foo;
  snap('no getter');
  Array.prototype.constructor = Map; snap('constructor'); Array.prototype.constructor = Array;
  Object.setPrototypeOf(Map.prototype, { foo: 'link' }); snap('link'); Object.setPrototypeOf(Map.prototype, Object.prototype); snap('unlink');
  (function () { say('arguments', ...reads.map((f) => hot(f, arguments))); })(1, 2);
  const match = 'xay'.match(/a/);
  say('match', hot((o) => o.index, match), hot((o) => o.input, match), hot((o) => o.groups, match), hot((o) => o.foo, match));
  class L extends Array { get size() { return 9; } foo() { } }
  say('subclass', ...reads.map((f) => hot(f, new L(3))));
}
// Classes evaluated again while code that relies on them, and on others, is hot.
{
function load(tag){
 class Base{static n=tag+'n';m(){return tag+'m';}get g(){return tag+'g';}set s(v){this.w=tag+v;}}
 class Der extends Base{constructor(){super();this.t=new.target===Der;}m(){return super.m()+'>';}get g(){return super.g+'>';}set s(v){super.s=v+'>';}name1(){return Der.n;}self(){return new Der().t;}}
 return Der;
}
class Fix{static k=1;m(){return Fix.k;}} class Fix2 extends Fix{m(){return super.m()+1;}}
const use=(D,n)=>{let r='';const d=new D();for(let i=0;i<n;i++){d.s=i;r=d.m()+d.g+d.w+d.name1()+d.self()+new Fix2().m();}return r;};
const res=[];const A=load('a');res.push(use(A,3000));const B=load('b');res.push(use(A,3000),use(B,3000));const C=load('c');
for(let i=0;i<6;i++)res.push(use(A,400),use(B,400),use(C,400));Fix.k=5;res.push(use(A,400));
out.push(...res);
}

// Classes built in one loop through one base constructor, their statics changing.
{
class Base{static made=0;constructor(v){Base.made++;this.k=new.target.kind;this.v=v;}}
class P extends Base{static kind='p';}class Q extends Base{static kind='q';}class R extends Q{}class S extends Base{static get kind(){return 's'+(this===S);}}
const run=()=>{let o='';for(let i=0;i<600;i++){const a=new P(i),b=new Q(i),c=new R(i),d=new S(i);if(i%150===149)o+=a.k+b.k+c.k+d.k+a.v+' ';}return o;};
const L=[run(),run()];P.kind='P';L.push(run());Q.kind={toString(){return 'obj'}};L.push(run());R.kind='r';L.push(run());delete Q.kind;L.push(run());
Base.kind='base';L.push(run());Object.setPrototypeOf(R,P);L.push(run());Object.defineProperty(P,'kind',{get(){return 'gp'}});L.push(run());
function mk(K){const M=class extends Base{static kind=K;};return ()=>{let s='';for(let i=0;i<300;i++){const o=new M(i);if(i%100===0)s+=o.k;}return s;};}
L.push(mk('m1')(),mk('m2')(),mk('m3')());L.push(Base.made);out.push(...L);
}
const print1 = typeof console !== 'undefined' ? (s) => console.log(s) : print;
print1(out.join('\n'));
