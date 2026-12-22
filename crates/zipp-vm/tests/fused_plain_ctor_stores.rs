//! `function Node() { this.a = x; this.b = y; }`: the stores of a plain
//! constructor function are checked once and committed together, as a
//! class's are (`Op::AddRun`, `tests/fused_ctor_stores.rs`), proved for the
//! object's [[Prototype]] in place of a class. `Object.create(null)` and
//! `Array(n)` with a short length take direct routes too. The rules around
//! them: setters and read-only properties that come and go at every level
//! of the chain, prototypes changed between the stores or dying, every kind
//! of receiver, keys already there, sloppy functions on the global object.
//! `EXPECTED` is Node 24's output, and every mode must print it.

const PROGRAM: &str = r##"'use strict';
// Constructors that are plain functions: `function Node() { this.a = x; this.b = y; }`.
const N = 1500, out = [];
const say = (k, v) => console.log(k + ': ' + v);
const keysOf = (o) => Reflect.ownKeys(o).map((k) => typeof k === 'symbol' ? '@' + k.description : k).join(',');
const desc = (o) => Reflect.ownKeys(o).map((k) => { const d = Object.getOwnPropertyDescriptor(o, k); return (d.writable ? 'w' : '-') + (d.enumerable ? 'e' : '-') + (d.configurable ? 'c' : '-'); }).join('');
const SA = Symbol('sa'), SB = Symbol('sb');
function sub(F, Base, props) { F.prototype = Object.create(Base.prototype, props || {}); F.prototype.constructor = F; return F; }
const err = (f) => { try { return f(); } catch (e) { return e.constructor.name; } };
{ // the DOM shape: five levels, each with its own run, under a dozen leaves
  function Target() {}
  function Node0() { Target.call(this); this.parentNode = null; this._next = this._prev = this; this._index = undefined; }
  function Container() { Node0.call(this); this._first = this._kids = null; }
  function Elem(doc, name) { Container.call(this); this.type = 1; this.doc = doc; this.name = name; this.ns = null; this.byName = Object.create(null); this.byLocal = Object.create(null); this.keys = []; }
  function Text(doc, data) { Node0.call(this); this.type = 3; this.doc = doc; this.data = data; this._index = undefined; }
  sub(Node0, Target); sub(Container, Node0, { kids: { get() { return this._kids || 0; } } }); sub(Elem, Container); sub(Text, Node0, { size: { get() { return this.data.length; } } });
  const leaves = Array.from({ length: 12 }, (_, i) => sub(i % 3 ? function (d, n) { Elem.call(this, d, n); } : function (d, n) { Elem.call(this, d, n); this.extra = i; this.more = n; }, Elem));
  let s = 0, last = [];
  for (let i = 0; i < N * 4; i++) {
    const L = leaves[i % 12], e = new L('doc', 'n' + (i & 7)), t = new Text('doc', 'text' + i);
    e._first = t; t.parentNode = e; e.byName['k' + (i & 3)] = i;
    s += e.type + t.type + e.kids + t.size + (e._next === e ? 1 : 0) + (e.byLocal.toString === undefined ? 1 : 0) + e.keys.length + (e instanceof L ? 1 : 0) + (t instanceof Node0 ? 1 : 0);
    if (i >= N * 4 - 12) last.push(keysOf(e).length + '/' + desc(t).length);
    if (i === N * 4 - 1) { say('dom', s + ' ' + keysOf(e) + ' | ' + keysOf(t) + ' | ' + last.join()); say('dom json', JSON.stringify(t, (k, v) => k === 'parentNode' || k[0] === '_' ? undefined : v) + desc(e)); }
  }
}
{ // one constructor under many prototypes, some answering a store themselves
  function P() { this.a = 1; this.b = 2; this[SA] = 3; this.c = 4; }
  for (const [name, count] of [['many', 40], ['crowd', 900]]) {
    const log = [];
    const protos = Array.from({ length: count }, (_, i) => {
      const p = Object.create(i % 5 === 1 ? { inherited: 1 } : i % 5 === 2 ? null : P.prototype);
      if (i % 7 === 3) Object.defineProperty(p, 'b', { set(v) { this.viaB = v * 10; }, get() { return -1; }, configurable: true });
      if (i % 11 === 5) Object.defineProperty(p, SA, { set(v) { this.viaSA = v * 100; }, configurable: true });
      if (i % 13 === 6) p.c = 'inherited';
      return p;
    });
    let s = 0; const kinds = new Set();
    for (let i = 0; i < N * 2; i++) { const o = Object.create(protos[(i * 7) % count]); P.call(o); s += o.a + (o.viaB || o.b) + (o.viaSA || o[SA]) + o.c; kinds.add(keysOf(o)); }
    say(name, s + ' ' + [...kinds].sort().join(' | '));
  }
}
{ // a setter and a read-only property that come and go, at every level
  function Base() {} function Mid() { this.x = 1; this.y = 2; this.z = 3; } sub(Mid, Base); const Leaf = sub(function Leaf() { Mid.call(this); this.p = 4; this.q = 5; }, Mid);
  const log = []; let s = 0;
  const levels = { base: Base.prototype, mid: Mid.prototype, leaf: Leaf.prototype, object: Object.prototype };
  const run = (tag) => { let o, e = ''; for (let i = 0; i < 300; i++) { try { o = new Leaf(); s += keysOf(o).length; } catch (x) { e = x.constructor.name; } } log.push(tag + ':' + (e || keysOf(o))); };
  run('start');
  for (const [n, p] of Object.entries(levels)) for (const k of ['y', 'q']) {
    Object.defineProperty(p, k, { set(v) { Object.defineProperty(this, 'via' + k, { value: v, configurable: true, enumerable: true, writable: true }); }, get() { return 0; }, configurable: true }); run(n + ' set ' + k);
    delete p[k]; run(n + ' gone');
    Object.defineProperty(p, k, { value: 7, writable: false, configurable: true }); run(n + ' ro ' + k);
    Object.defineProperty(p, k, { value: 7, writable: true, configurable: true }); run(n + ' rw ' + k);
    Object.defineProperty(p, k, { get() { return 1; }, configurable: true }); run(n + ' get ' + k);
    delete p[k]; run(n + ' back');
  }
  say('setters', s + ' ' + log.join(' | '));
}
{ // the prototype changed: on the constructor, on the object before and between the stores
  function A() { this.a = 1; this.b = 2; if (A.mode === 1) Object.setPrototypeOf(this, A.alt); if (A.mode === 2 && A.count++ % 3 === 0) Object.setPrototypeOf(this, null); this.c = 3; this.d = 4; }
  function B() { if (B.mode) Object.setPrototypeOf(this, B.mode); this.a = 1; this.b = 2; this.c = 3; }
  A.mode = 0; A.count = 0; A.alt = { set d(v) { this.viaAlt = v; } };
  const log = []; let s = 0;
  const run = (tag, F) => { let o; for (let i = 0; i < 400; i++) { o = new F(); s += (o.a | 0) + (o.d | 0) + keysOf(o).length; } log.push(tag + ':' + keysOf(o) + (Object.getPrototypeOf(o) === F.prototype ? '=' : '!')); };
  run('A', A); A.mode = 1; run('A alt', A); A.mode = 2; run('A null', A); A.mode = 0; run('A', A);
  run('B', B); B.mode = A.alt; run('B alt', B); B.mode = { get b() { return 1; }, set b(v) { this.viaB = v; } }; run('B set', B); B.mode = new Proxy({}, { set(t, k, v, r) { return Reflect.defineProperty(r, 'px' + String(k), { value: v, configurable: true, enumerable: true, writable: true }); } }); run('B proxy', B);
  B.mode = null; run('B', B);
  for (const p of [[], function f() {}, class K { set b(v) { this.viaK = v; } }.prototype, Object.create(null), 5, null, new Map(), Object.freeze({ z: 1 })]) { B.prototype = p; run(typeof p + (Array.isArray(p) ? '[]' : ''), B); }
  say('reproto', s + ' ' + log.join(' | '));
}
{ // every kind of receiver
  function F(v) { this.a = v; this.b = v + 1; this.c = 'c'; }
  const mk = [() => ({}), () => Object.create(null), () => ({ pre: 1 }), () => ({ b: 0 }), () => [], () => [1, 2], () => function g() {}, () => new (class K { k = 1; })(), () => new Map(), () => Object.create(F.prototype), () => { const o = Object.create(F.prototype); o.x = 1; delete o.x; return o; }, () => { const o = Object.create(F.prototype); o[3] = 1; return o; }, () => new Date(0), () => /x/, () => new Uint8Array(2), () => (function () { return arguments; })(1, 2)];
  const log = []; let s = 0;
  for (let i = 0; i < N * 3; i++) { const o = mk[i % mk.length](); F.call(o, i); s += o.a + o.b + o.c.length; if (i >= N * 3 - mk.length) log.push(keysOf(o)); }
  for (const bad of [() => Object.freeze({}), () => Object.preventExtensions(Object.create(F.prototype)), () => Object.seal({ a: 1 }), () => undefined, () => 5, () => 'str', () => Symbol('q')]) { let e = 0, o; for (let i = 0; i < 200; i++) { o = bad(); try { F.call(o, i); } catch (x) { e += x instanceof TypeError ? 1 : 1000; } } log.push('bad ' + e + (Object(o) === o ? keysOf(o) + o.a : '')); }
  say('receivers', s + ' ' + log.join(' | '));
}
{ // prototypes that die and whose places others take
  let s = 0; const kinds = {};
  for (let i = 0; i < N * 2; i++) {
    function T() { this.m = i; this.n = i + 1; this.o = null; }
    const how = i % 4;
    if (how === 1) Object.defineProperty(T.prototype, 'n', { set(v) { this.viaN = v; } });
    if (how === 2) T.prototype = { set o(v) { this.viaO = v; } };
    if (how === 3) T.prototype = Object.create({ set m(v) { this.viaM = v; } });
    const o = new T(), q = new T(); s += (o.m | 0) + (q.viaN | 0); const k = keysOf(o) + '/' + keysOf(q); kinds[k] = (kinds[k] || 0) + 1;
  }
  say('dying', s + ' ' + JSON.stringify(kinds));
}
{ // values of every kind, objects grown old first, a call between, one key twice, arithmetic
  let hold = [];
  function V(v, w) { this.v = v; this.w = w; this.me = this; this.t = true; this.u = undefined; this.f = 0.5; this.big = 2 ** 40; this.i = this.f + 1 | 0; }
  function Old(kid) { if (Old.wait) { hold = []; for (let i = 0; i < 200; i++) hold.push({ i }); } this.kid = kid; this.list = [kid]; this.tag = 't' + kid.n; this.sum = kid.n * 2 + 0.5; }
  function Twice() { this.a = 1; this.b = 2; this.a = 3; delete this.b; this.b = 4; this.c = this.a + this.b; }
  const vals = [1, -0, NaN, 'str', null, undefined, {}, [], () => 1, 10n, SA, 1e300]; const olds = []; let s = '', n = 0;
  for (let i = 0; i < N * 2; i++) {
    const o = new V(vals[i % 12], vals[(i * 5) % 12]); n += keysOf(o).length + (o.me === o ? 1 : 0) + o.i; if (i < 12) s += Object.is(o.v, vals[i]) && Object.is(o.w, vals[(i * 5) % 12]) ? 'y' : 'n';
    Old.wait = i % 50 === 0; olds.push(new Old({ n: i })); const w = new Twice(); n += w.c + keysOf(w).length;
  }
  let bad = 0; olds.forEach((o, i) => { if (o.kid.n !== i || o.list[0] !== o.kid || o.tag !== 't' + i || o.sum !== i * 2 + 0.5) bad++; });
  say('values', n + ' ' + s + ' ' + bad + ' ' + keysOf(new Twice()));
}
{ // sloppy functions: `this` may be the global object
  const S = new Function('v', 'this.zz1 = v; this.zz2 = v + 1; this.zz3 = null; return this;');
  let s = 0; for (let i = 0; i < N; i++) { const o = i % 10 ? new S(i) : S(i); s += o.zz1 + o.zz2; }
  const g = globalThis.zz1 + ',' + globalThis.zz2 + ',' + globalThis.zz3; delete globalThis.zz1; delete globalThis.zz2; delete globalThis.zz3;
  for (let i = 0; i < N; i++) { const o = S(i); s += o.zz2; if (i % 100 === 0) { delete globalThis.zz2; } }
  say('sloppy', s + ' ' + g + ' ' + globalThis.zz2); delete globalThis.zz1; delete globalThis.zz2; delete globalThis.zz3;
}
{ // empty dictionaries and short arrays by length
  const d = []; let s = 0;
  for (let i = 0; i < N * 2; i++) { const o = Object.create(null); o['k' + (i % 5)] = i; const p = Object.create(i % 2 ? null : F0); s += Object.keys(o).length + ('toString' in o ? 100 : 0) + (p.marker || 0) + (Object.getPrototypeOf(o) === null ? 1 : 0); d[i % 7] = o; }
  const lens = [0, 1, 2, 3, 4, 5, 8, -0, '3', 2.5, -1, NaN, 2 ** 32]; const log = [];
  for (let i = 0; i < N * 2; i++) { const n = lens[i % 13]; const r = err(() => { const a = Array(n), b = new Array(n); a.push(i); b[1] = 9; return a.length + ':' + (0 in a) + ':' + b.length + ':' + b.indexOf(undefined) + ':' + Object.keys(b).join('') + (a === b); }); if (i >= N * 2 - 13) log.push(r); }
  say('empties', s + ' ' + d.map((o) => JSON.stringify(o)).join('') + ' ' + log.join(' | '));
}
function F0() {} F0.marker = 1;
"##;

const EXPECTED: &str = r##"dom: 94890 parentNode,_prev,_next,_index,_kids,_first,type,doc,name,ns,byName,byLocal,keys | parentNode,_prev,_next,_index,type,doc,data | 90/21,79/21,79/21,90/21,79/21,79/21,90/21,79/21,79/21,90/21,79/21,79/21
dom json: {"type":3,"doc":"doc","data":"text5999"}wecwecwecwecwecwecwecwecwecwecwecwecwec
many: 127200 a,b,c,@sa | a,b,viaSA,c | a,viaB,c,@sa | a,viaB,viaSA,c
crowd: 120666 a,b,c,@sa | a,b,viaSA,c | a,viaB,c,@sa | a,viaB,viaSA,c
setters: 96300 start:x,y,z,p,q | base set y:x,viay,z,p,q | base gone:x,y,z,p,q | base ro y:TypeError | base rw y:x,y,z,p,q | base get y:TypeError | base back:x,y,z,p,q | base set q:x,y,z,p,viaq | base gone:x,y,z,p,q | base ro q:TypeError | base rw q:x,y,z,p,q | base get q:TypeError | base back:x,y,z,p,q | mid set y:x,viay,z,p,q | mid gone:x,y,z,p,q | mid ro y:TypeError | mid rw y:x,y,z,p,q | mid get y:TypeError | mid back:x,y,z,p,q | mid set q:x,y,z,p,viaq | mid gone:x,y,z,p,q | mid ro q:TypeError | mid rw q:x,y,z,p,q | mid get q:TypeError | mid back:x,y,z,p,q | leaf set y:x,viay,z,p,q | leaf gone:x,y,z,p,q | leaf ro y:TypeError | leaf rw y:x,y,z,p,q | leaf get y:TypeError | leaf back:x,y,z,p,q | leaf set q:x,y,z,p,viaq | leaf gone:x,y,z,p,q | leaf ro q:TypeError | leaf rw q:x,y,z,p,q | leaf get q:TypeError | leaf back:x,y,z,p,q | object set y:x,viay,z,p,q | object gone:x,y,z,p,q | object ro y:TypeError | object rw y:x,y,z,p,q | object get y:TypeError | object back:x,y,z,p,q | object set q:x,y,z,p,viaq | object gone:x,y,z,p,q | object ro q:TypeError | object rw q:x,y,z,p,q | object get q:TypeError | object back:x,y,z,p,q
reproto: 55200 A:a,b,c,d= | A alt:a,b,c,viaAlt! | A null:a,b,c,d! | A:a,b,c,d= | B:a,b,c= | B alt:a,b,c! | B set:a,viaB,c! | B proxy:pxa,pxb,pxc! | B:a,b,c= | object[]:a,b,c= | function:a,b,c= | object:a,viaK,c= | object:a,b,c= | number:a,b,c! | object:a,b,c! | object:a,b,c= | object:a,b,c=
receivers: 20254500 length,a,b,c | 0,1,length,a,b,c | length,name,prototype,a,b,c | k,a,b,c | a,b,c | a,b,c | a,b,c | 3,a,b,c | a,b,c | lastIndex,a,b,c | 0,1,a,b,c | 0,1,length,callee,a,b,c,@Symbol.iterator | a,b,c | a,b,c | pre,a,b,c | b,a,c | bad 200undefined | bad 200undefined | bad 200a199 | bad 200 | bad 200 | bad 200 | bad 200
dying: 4497750 {"m,n,o/m,n,o":750,"m,viaN,o/m,viaN,o":750,"m,n,viaO/m,n,viaO":750,"viaM,n,o/viaM,n,o":750}
values: 96000 yyyyyyyyyyyy 0 a,b,c
sloppy: 3375750 1490,1491,null 1500
empties: 6000 {"k1":2996}{"k2":2997}{"k3":2998}{"k4":2999}{"k3":2993}{"k4":2994}{"k0":2995} RangeError | RangeError | RangeError | 1:true:2:-1:1false | 2:false:2:-1:1false | 3:false:2:-1:1false | 4:false:3:-1:1false | 5:false:4:-1:1false | 6:false:5:-1:1false | 9:false:8:-1:1false | 1:true:2:-1:1false | 2:true:2:-1:01false | RangeError"##;

#[test]
fn fused_plain_ctor_stores_answer_as_node() {
    let out = zipp_vm::run(PROGRAM).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    for (i, want) in EXPECTED.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), EXPECTED.lines().count());
}

#[test]
fn fused_plain_ctor_stores_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no helper thread", "ZIPP_NO_OPT_THREAD", "1"),
        ("separate stores", "ZIPP_NO_ADD_RUN_PLAIN", "1"),
        ("verify barriers", "ZIPP_NURSERY_VERIFY", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["fused_plain_ctor_stores_answer_as_node", "--exact", "--nocapture"])
            .env(key, value)
            .output()
            .expect("spawn child");
        assert!(
            out.status.success(),
            "{name}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
