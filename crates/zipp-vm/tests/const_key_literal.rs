//! A literal whose computed keys are constants another module declares,
//! `{ [NEXT]: null, [PREV]: this, [START]: this, nodeType: -1 }`: the end
//! marker a DOM library makes for every element.
//!
//! Tier O folds a module's initialized `const` to its value. The literal's
//! keys were then constants in the compiled code, and still each went
//! through a helper twice. The key conversion's inline path knows a string
//! by its mirror word and sent every symbol to the general helper, though
//! a symbol is its own conversion; and the literal was a call that compared
//! each key's text with the shape its site had made before allocating. Now
//! the conversion of a constant that is already a property key makes no op,
//! and a literal whose keys are all such constants, spelling the keys of a
//! shape the site has made, is the static literal's inline allocation with
//! that shape and its key list. `ZIPP_NO_CONST_KEY_LITERAL=1` turns both
//! off. A literal of three symbol keys and three written ones took 55 ns
//! and takes 10, what one of six written keys takes.
//!
//! The constants must come from another module: a module's own are not
//! known to be final while its body still runs.
//!
//! Asked here, with Node 24's answers: the end marker made in a constructor
//! three classes deep; keys of every kind a constant can be (symbols, well
//! known and registered ones, strings, an index, numbers, `null`,
//! `undefined`, a boolean, a BigInt, the empty string); one key twice and a
//! computed key that spells a written one; `__proto__` computed and
//! written; a binding that is not a constant and changes to a symbol, a
//! string, a number and another literal's key; constants that are objects,
//! whose conversion runs code, and the order keys and values are evaluated
//! in; the same constants as class member names, in destructuring, `in`,
//! `delete` and stores on `null`; that what is made is an ordinary object
//! of its own; literals of eight, nine, seventeen and twenty constant keys;
//! values of every kind held while more are made; a site compiled into two
//! callers and one in a top-level loop; a generator and an async function;
//! and compound assignment and updates through constant keys.
#![cfg(not(feature = "wasm-no-fs-loader"))]

const DEP: &str = r##"
// Constants a module declares once: what a literal's computed keys most often are.
export const NEXT = Symbol('next'), PREV = Symbol('prev'), START = Symbol('start'), END = Symbol('end');
export const PRIVATE = Symbol('private'), VALUE = Symbol('value');
export const NAME = 'name', SEVEN = '7', PROTO = '__proto__', KIND = 'kind', EMPTY = '', LONG = 'a-rather-long-key-with-dashes';
export const NUM = 42, NEG = -1, FRAC = 1.5, NUL = null, UND = undefined, YES = true, BIG = 10n;
export const ITER = Symbol.iterator, SHARED = Symbol.for('shared'), TAG = Symbol.toStringTag;
export const calls = { n: 0, log: '' };
export const OBJ = { toString() { calls.n++; return 'fromObj'; } };
export const PRIM = { [Symbol.toPrimitive](hint) { calls.log += hint[0]; return PREV; } };
export let MOVING = Symbol('moving');
export function move(to) { MOVING = to; }
export const KEYS20 = [];
for (let i = 0; i < 20; i++) KEYS20.push(Symbol('k' + i));
export const K0 = KEYS20[0], K1 = KEYS20[1], K2 = KEYS20[2], K3 = KEYS20[3], K4 = KEYS20[4], K5 = KEYS20[5], K6 = KEYS20[6], K7 = KEYS20[7], K8 = KEYS20[8], K9 = KEYS20[9];
export const K10 = KEYS20[10], K11 = KEYS20[11], K12 = KEYS20[12], K13 = KEYS20[13], K14 = KEYS20[14], K15 = KEYS20[15], K16 = KEYS20[16], K17 = KEYS20[17], K18 = KEYS20[18], K19 = KEYS20[19];
export const bumps = { n: 0 };
export const BUMP = { toString() { bumps.n++; return 'bumped'; } };
"##;

const MAIN: &str = r##"
// A literal whose computed keys are constants of another module, and the property-key conversion of such a constant. One line per check; compared with Node.
import { NEXT, PREV, START, END, PRIVATE, VALUE, NAME, SEVEN, PROTO, KIND, EMPTY, LONG, NUM, NEG, FRAC, NUL, UND, YES, BIG, ITER, SHARED, TAG, calls, OBJ, PRIM, MOVING, move, KEYS20,
  bumps, BUMP,
  K0, K1, K2, K3, K4, K5, K6, K7, K8, K9, K10, K11, K12, K13, K14, K15, K16, K17, K18, K19 } from './dep.mjs';
const log = (s) => console.log(s);
function show(v) {
  if (typeof v === 'symbol') return v.toString();
  if (typeof v === 'bigint') return v + 'n';
  if (Array.isArray(v)) return '[' + v.map(show).join(',') + ']';
  if (typeof v === 'string') return JSON.stringify(v);
  if (typeof v === 'function') return 'fn:' + v.name;
  if (v && typeof v === 'object') return '{' + Reflect.ownKeys(v).map((k) => show(k) + ':' + (v[k] === v ? 'self' : show(v[k]))).join(',') + '}';
  return Object.is(v, -0) ? '-0' : String(v);
}
function attempt(f) { try { return show(f()); } catch (e) { return 'throws ' + (e && e.constructor ? e.constructor.name : typeof e); } }
function hash(s) { let h = 7; for (let i = 0; i < s.length; i++) h = (Math.imul(h, 31) + s.charCodeAt(i)) | 0; return h; }
const H = 3000;

// 1. a DOM library's end marker, made in a constructor
const NODE_END = -1;
class Target { constructor() { this.listeners = null; } }
class Node extends Target {
  constructor(doc, name, type) { super(); this.ownerDocument = doc; this.localName = name; this.nodeType = type; this.parentNode = null; this[NEXT] = null; this[PREV] = null; }
}
class Parent extends Node {
  constructor(doc, name, type) {
    super(doc, name, type);
    this[PRIVATE] = null;
    this[NEXT] = this[END] = { [NEXT]: null, [PREV]: this, [START]: this, nodeType: NODE_END, ownerDocument: this.ownerDocument, parentNode: null };
  }
}
class Element extends Parent { constructor(doc, name) { super(doc, name, 1); this[VALUE] = null; } }
{
  const doc = { title: 'doc' };
  let sum = 0, last = null;
  for (let i = 0; i < H; i++) {
    const e = new Element(doc, 'e' + (i & 7));
    const end = e[END];
    if (e[NEXT] === end && end[PREV] === e && end[START] === e && end[NEXT] === null && end.ownerDocument === doc && end.parentNode === null) sum += end.nodeType + 2;
    last = e;
  }
  log('dom ' + sum + ' ' + show(Reflect.ownKeys(last[END])) + ' ' + show(Reflect.ownKeys(last)) + ' ' + show(Object.getOwnPropertyDescriptor(last[END], PREV).writable));
}

// 2. keys of every kind a constant can be
function kinds(i) {
  return [
    { [NEXT]: i },
    { [NAME]: i },
    { [NEXT]: i, [PREV]: i + 1, [START]: i + 2 },
    { [NAME]: i, [KIND]: 'k', [LONG]: i * 2 },
    { [NEXT]: i, a: 1, [NAME]: 2, b: 3, [PREV]: 4 },
    { [SEVEN]: i, [NAME]: 1, [NUM]: 2 },
    { [SEVEN]: i, [NAME]: 1 }, { [NAME]: 1, [SEVEN]: i }, { [SEVEN]: i }, { [NAME]: i, [SEVEN]: 1, [NEXT]: 2, [KIND]: 3 },
    { [NUM]: i }, { [NEG]: i }, { [FRAC]: i }, { [NUL]: i }, { [UND]: i }, { [YES]: i }, { [BIG]: i }, { [EMPTY]: i },
    { [ITER]: i, [SHARED]: i, [TAG]: 'T' + (i & 1) },
    { a: i, [NEXT]: i + 0.5, b: 'x' + (i & 3), [PREV]: null, c: undefined, [START]: [i & 1], d: { deep: i & 1 } },
  ];
}
{
  let h = 0, last = null;
  for (let i = 0; i < H; i++) { last = kinds(i); h = (h + hash(show(last))) | 0; }
  log('kinds ' + h + ' ' + show(last) + ' ' + Object.prototype.toString.call(last[14]));
}

// 3. one key twice, and a computed key that spells a written one
function twice(i) {
  return [
    { [NAME]: i, [NAME]: i + 1 },
    { name: i, [NAME]: i + 1 },
    { [NAME]: i, name: i + 1 },
    { [NEXT]: i, [NEXT]: i + 1 },
    { [NEXT]: i, [PREV]: 0, [NEXT]: i + 2 },
    { kind: 1, [KIND]: 2, [NAME]: 3, kind: 4 },
    { [SEVEN]: 1, 7: 2, [NUM]: 3, 42: 4 },
  ];
}
{
  let h = 0, last = null;
  for (let i = 0; i < H; i++) { last = twice(i); h = (h + hash(show(last))) | 0; }
  log('twice ' + h + ' ' + show(last));
}

// 4. __proto__ as a computed key is an own property; written, it is the prototype
function protos(i, p) {
  return [{ [PROTO]: p, [NEXT]: i }, { __proto__: p, [NEXT]: i }, { [NEXT]: i, [PROTO]: i }, { ['__proto__']: p }];
}
{
  const p = { inherited: 'yes' };
  let ok = 0, last = null;
  for (let i = 0; i < H; i++) {
    last = protos(i, p);
    if (last[0].inherited === undefined && Object.getPrototypeOf(last[0]) === Object.prototype && Object.hasOwn(last[0], '__proto__')) ok++;
    if (last[1].inherited === 'yes' && Object.getPrototypeOf(last[1]) === p && !Object.hasOwn(last[1], '__proto__')) ok++;
    if (Object.hasOwn(last[2], '__proto__') && last[2][NEXT] === i) ok++;
    if (Object.hasOwn(last[3], '__proto__') && Object.getPrototypeOf(last[3]) === Object.prototype) ok++;
  }
  log('proto ' + ok + ' ' + show(Reflect.ownKeys(last[0])) + ' ' + show(Reflect.ownKeys(last[1])));
}

// 5. a binding that is not a constant, and one whose value changes kind
function moving(i) { return { [MOVING]: i, [NEXT]: 1 }; }
{
  let out = '';
  const before = MOVING;
  for (let i = 0; i < H; i++) moving(i);
  out += show(Reflect.ownKeys(moving(1)));
  const fresh = Symbol('fresh');
  move(fresh);
  for (let i = 0; i < 50; i++) moving(i);
  const m = moving(2);
  out += ' ' + show(Reflect.ownKeys(m)) + ' ' + (m[fresh] === 2) + ' ' + (m[before] === undefined);
  move('text');
  out += ' ' + show(moving(3));
  move(7);
  out += ' ' + show(moving(4));
  move(NEXT);
  out += ' ' + show(moving(5));
  move(before);
  for (let i = 0; i < H; i++) moving(i);
  out += ' ' + show(Reflect.ownKeys(moving(6)));
  log('moving ' + out);
}

// 6. keys that run code to become keys, and the order everything is evaluated in
function effect(i) { return { [OBJ]: i, [NEXT]: i, [PRIM]: i + 1 }; }
let trace = '';
function k(name, key) { trace += 'k' + name; return key; }
function v(name, val) { trace += 'v' + name; return val; }
function order(i) { return { [k(1, NEXT)]: v(1, i), a: v(2, i), [k(3, NAME)]: v(3, i), [k(4, PREV)]: v(4, i) }; }
function throwsMid(i) { return { [NEXT]: i, [k(5, i === H - 1 ? { toString() { throw new RangeError('no key'); } } : NAME)]: v(5, i), [PREV]: v(6, i) }; }
{
  let last = null;
  for (let i = 0; i < H; i++) last = effect(i);
  let out = show(last) + ' ' + calls.n + ' ' + calls.log.length + calls.log.slice(0, 3);
  for (let i = 0; i < H; i++) { trace = ''; last = order(i); }
  out += ' ' + trace + ' ' + show(last);
  let threw = '';
  for (let i = 0; i < H; i++) { trace = ''; try { throwsMid(i); } catch (e) { threw = e.constructor.name + ':' + trace; } }
  log('effects ' + out + ' ' + threw);
}

// 7. conversions of a constant key outside a literal
class Holder {
  constructor() { this[NEXT] = 1; this[NAME] = 'n'; }
  [PREV]() { return 'method'; }
  get [START]() { return 'getter'; }
  static [END] = 'static';
  [VALUE] = 'field';
}
function uses(o, i) {
  const { [NEXT]: a, [NAME]: b, [KIND]: c = 'dflt' } = o;
  o[SEVEN] = i;
  const had = NEXT in o, hadNot = END in o;
  const copy = { ...o, [PRIVATE]: i };
  delete copy[NEXT];
  return [a, b, c, o[PREV](), o[START], Holder[END], o[VALUE], had, hadNot, o[SEVEN], Reflect.ownKeys(copy).length, copy[PRIVATE], o?.[NAME], o[NUM], o[NUL]];
}
function onNull(x) { return x[NEXT]; }
function onNullSet(x) { x[NEXT] = 1; }
{
  const o = new Holder();
  let h = 0, last = null;
  for (let i = 0; i < H; i++) { last = uses(o, i); h = (h + hash(show(last))) | 0; }
  let out = h + ' ' + show(last);
  for (let i = 0; i < H; i++) onNull({ [NEXT]: i });
  out += ' ' + attempt(() => onNull(null)) + ' ' + attempt(() => onNull(undefined)) + ' ' + attempt(() => onNull(5)) + ' ' + attempt(() => onNull('s'));
  for (let i = 0; i < H; i++) onNullSet({});
  out += ' ' + attempt(() => onNullSet(null)) + ' ' + attempt(() => onNullSet(Object.freeze({})));
  log('uses ' + out);
}

// 8. what is made is an ordinary object: its own, with every attribute, and not shared
function pair(i) { return [{ [NEXT]: i, [NAME]: 'p' }, { [NEXT]: i, [NAME]: 'q' }]; }
{
  let out = '';
  let kept = [];
  for (let i = 0; i < H; i++) { const p = pair(i); if (i % 500 === 0) kept.push(p); }
  const [a, b] = pair(9);
  a.extra = 1; delete b[NEXT]; b[PREV] = 2;
  Object.freeze(a);
  out += show(a) + ' ' + show(b) + ' ' + show(Object.getOwnPropertyDescriptor(a, NEXT)) + ' ' + show(Object.getOwnPropertyDescriptor(pair(3)[0], NEXT));
  out += ' ' + show(pair(4)) + ' ' + kept.map((p) => p[0][NEXT] + p[1][NAME]).join('');
  out += ' ' + Object.isFrozen(pair(1)[0]) + Object.isExtensible(pair(1)[0]) + (Object.getPrototypeOf(pair(1)[0]) === Object.prototype) + JSON.stringify(pair(2));
  log('own ' + out);
}

// 9. twenty constant keys, and a literal of them with written keys between
function wide(i) {
  return { [K0]: i, [K1]: 1, [K2]: 2, [K3]: 3, [K4]: 4, [K5]: 5, [K6]: 6, [K7]: 7, [K8]: 8, [K9]: 9, [K10]: 10, [K11]: 11, [K12]: 12, [K13]: 13, [K14]: 14, [K15]: 15, [K16]: 16, [K17]: 17, [K18]: 18, [K19]: i };
}
function eight(i) { return { [K0]: i, a: 1, [K1]: 2, b: 3, [K2]: 4, c: 5, [K3]: 6, d: i }; }
function nine(i) { return { [K0]: i, a: 1, [K1]: 2, b: 3, [K2]: 4, c: 5, [K3]: 6, d: 7, [K4]: i }; }
function eleven(i) { return { [K0]: i, [K1]: 1, [K2]: 2, [K3]: 3, [K4]: 4, [K5]: 5, [K6]: 6, [K7]: 7, [K8]: 8, [K9]: 9, [K10]: i + 1 }; }
function twelve(i) { return { [K0]: i, [K1]: 1, [K2]: 2, [K3]: 3, [K4]: 4, [K5]: 5, [K6]: 6, [K7]: 7, [K8]: 8, [K9]: 9, [K10]: 10, [K11]: i + 2 }; }
function thirteen(i) { return { [K0]: i, [K1]: 1, [K2]: 2, [K3]: 3, [K4]: 4, [K5]: 5, [K6]: 6, [K7]: 7, [K8]: 8, [K9]: 9, [K10]: 10, [K11]: 11, [K12]: i + 3 }; }
function sixteen(i) { return { [K0]: i, a: 1, [K2]: 2, b: 3, [K4]: 4, c: 5, [K6]: 6, d: 7, [K8]: 8, e: 9, [K10]: 10, f: 11, [K12]: 12, g: 13, [K14]: 14, h: i + 4 }; }
function probeAll(o, n) { let s = 0; for (let j = 0; j < n; j++) { const key = KEYS20[j]; if (key in o && Object.hasOwn(o, key)) s += o[key]; } return s; }
function seventeen(i) { return { [K0]: i, [K1]: 1, [K2]: 2, [K3]: 3, [K4]: 4, [K5]: 5, [K6]: 6, [K7]: 7, [K8]: 8, [K9]: 9, [K10]: 10, [K11]: 11, [K12]: 12, [K13]: 13, [K14]: 14, [K15]: 15, [K16]: i }; }
{
  let sum = 0, w = null, e = null, n = null, s = null;
  for (let i = 0; i < H; i++) {
    w = wide(i); e = eight(i); n = nine(i); s = seventeen(i);
    const el = eleven(i), tw = twelve(i), th = thirteen(i), sx = sixteen(i);
    sum += el[K10] + tw[K11] + th[K12] + sx.h + sx[K14] + probeAll(el, 11) + probeAll(tw, 12) + probeAll(th, 13) + probeAll(sx, 16) + Reflect.ownKeys(th).length + Object.keys(sx).length;
    if (i === H - 1) { th[K13] = 'late'; delete tw[K5]; sx.z = 1; sum += probeAll(th, 14) === probeAll(thirteen(i), 13) ? 0 : 1; sum += Reflect.ownKeys(tw).length + Reflect.ownKeys(sx).length + (th[K13] === 'late' ? 1 : 0); }
    sum += w[K0] + w[K19] + e[K0] + e.d + n[K4] + s[K16];
    for (let j = 1; j < 19; j++) sum += w[KEYS20[j]];
  }
  log('wide ' + sum + ' ' + Reflect.ownKeys(w).length + ' ' + Reflect.ownKeys(w).every((key, j) => key === KEYS20[j]) + ' ' + show(e) + ' ' + Reflect.ownKeys(n).length + ' ' + Reflect.ownKeys(s).length);
}

// 10. values of every kind, held while more are made
function values(i, f) {
  return { [NEXT]: i, [PREV]: i + 0.25, [START]: -0, [END]: 'str' + i, [PRIVATE]: f, [VALUE]: i % 3 === 0 ? null : undefined, [NAME]: [i], [KIND]: { i }, big: BigInt(i), nan: NaN };
}
{
  const keep = [];
  let h = 0;
  for (let i = 0; i < 4 * H; i++) { const o = values(i, values); if (i % 997 === 0) keep.push(o); h = (h + o[NEXT] + o[NAME][0] + o[KIND].i) | 0; }
  log('values ' + h + ' ' + keep.length + ' ' + show(keep[3]) + ' ' + keep.map((o) => o[END]).join(','));
}

// 11. one site whose function is inlined into several callers, and a loop at the top level
const mk = (a, b) => ({ [NEXT]: a, [PREV]: b });
function callerA(i) { return mk(i, 1)[NEXT] + 1; }
function callerB(i) { return mk('s', i)[PREV] * 2; }
{
  let sum = 0;
  for (let i = 0; i < H; i++) sum += callerA(i) + callerB(i);
  let top = 0;
  for (let i = 0; i < H; i++) { const o = { [NEXT]: i, [NAME]: i, plain: i }; top += o[NEXT] + o.name + o.plain; }
  log('inlined ' + sum + ' ' + top);
}

// 12. a generator, an async function and an arrow with the keys
function* gen(n) { for (let i = 0; i < n; i++) yield { [NEXT]: i, [NAME]: yield i }; }
async function later(i) { return { [NEXT]: await i, [PREV]: i }; }
{
  let out = '';
  const g = gen(3); let r = g.next(), step = 0;
  while (!r.done) { out += typeof r.value === 'object' ? show(r.value) : r.value; r = g.next('sent' + step++); }
  let acc = 0;
  for (let i = 0; i < 300; i++) later(i).then((o) => { acc += o[NEXT] + o[PREV]; });
  await null; await null; await null; await null;
  log('paused ' + out + ' ' + acc);
}

// 13. a constant that is an object: its conversion runs where the key is written, before the values after it
function bumpOrder() { return { a: bumps.n, [BUMP]: bumps.n, b: bumps.n, [NEXT]: bumps.n, [BUMP]: bumps.n }; }
{
  let last = null, ok = 0;
  for (let i = 0; i < H; i++) { const at = bumps.n; last = bumpOrder(); if (last.a === at && last.b === at + 1 && last[NEXT] === at + 1 && last.bumped === at + 2) ok++; }
  log('converted ' + ok + ' ' + bumps.n + ' ' + show(last));
}

// 14. compound assignment, update and destructuring through constant keys
function compound(o, i) { o[NEXT] += i; o[NAME] += 'x'; o[NEXT]++; --o[PREV]; o[KIND] ??= 'set' + i; o[START] ||= i; o[SEVEN] = (o[SEVEN] | 0) + 1; return o[NEXT]; }
function unpack(o) { const { [NEXT]: a, [NAME]: b = 'none', [KIND]: c, ...rest } = o; return [a, b, c, Reflect.ownKeys(rest).length]; }
function unpackArgs({ [NEXT]: a, [PREV]: b = 'dflt' }, [first]) { return a + ':' + b + ':' + first; }
{
  const o = { [NEXT]: 0, [NAME]: '', [PREV]: 0, [START]: 0 };
  let sum = 0;
  for (let i = 0; i < H; i++) { sum += compound(o, i & 3); if (o[NAME].length > 40) o[NAME] = ''; }
  let out = sum + ' ' + show(o);
  let h = 0;
  for (let i = 0; i < H; i++) h = (h + hash(show(unpack({ [NEXT]: i, [NAME]: i & 1 ? undefined : 'n' + (i & 3), [KIND]: i, extra: 1, [END]: 2 })) + unpackArgs({ [NEXT]: i }, [i]))) | 0;
  out += ' ' + h + ' ' + attempt(() => compound(null, 1)) + ' ' + attempt(() => compound(undefined, 1)) + ' ' + attempt(() => unpack(null)) + ' ' + attempt(() => unpack(undefined));
  out += ' ' + attempt(() => unpack(5)) + ' ' + attempt(() => compound(Object.freeze({ [NEXT]: 1 }), 1)) + ' ' + attempt(() => unpackArgs(null, [])) + ' ' + show(compound({ [NEXT]: 1, [NAME]: 'n', [PREV]: 1 }, 2));
  log('compound ' + out);
}
"##;

fn run_ok() -> Vec<String> {
    let dir = std::env::temp_dir().join(format!("zipp const key literal {}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create the module directory");
    std::fs::write(dir.join("dep.mjs"), DEP).expect("write dep.mjs");
    std::fs::write(dir.join("main.mjs"), MAIN).expect("write main.mjs");
    let path = dir.join("main.mjs");
    let out = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || zipp_vm::run_module_file(&path, None))
        .expect("spawn")
        .join()
        .expect("join")
        .expect("the module runs");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

#[test]
fn const_key_literal_answers_as_node() {
    let expected: &[&str] = &[
        r##"dom 3000 ["nodeType","ownerDocument","parentNode",Symbol(next),Symbol(prev),Symbol(start)] ["listeners","ownerDocument","localName","nodeType","parentNode",Symbol(next),Symbol(prev),Symbol(private),Symbol(end),Symbol(value)] true"##,
        r##"kinds -553937949 [{Symbol(next):2999},{"name":2999},{Symbol(next):2999,Symbol(prev):3000,Symbol(start):3001},{"name":2999,"kind":"k","a-rather-long-key-with-dashes":5998},{"a":1,"name":2,"b":3,Symbol(next):2999,Symbol(prev):4},{"7":2999,"42":2,"name":1},{"7":2999,"name":1},{"7":2999,"name":1},{"7":2999},{"7":1,"name":2999,"kind":3,Symbol(next):2},{"42":2999},{"-1":2999},{"1.5":2999},{"null":2999},{"undefined":2999},{"true":2999},{"10":2999},{"":2999},{Symbol(Symbol.iterator):2999,Symbol(shared):2999,Symbol(Symbol.toStringTag):"T1"},{"a":2999,"b":"x3","c":undefined,"d":{"deep":1},Symbol(next):2999.5,Symbol(prev):null,Symbol(start):[1]}] [object Object]"##,
        r##"twice 1063927928 [{"name":3000},{"name":3000},{"name":3000},{Symbol(next):3000},{Symbol(next):3001,Symbol(prev):0},{"kind":4,"name":3},{"7":2,"42":4}]"##,
        r##"proto 12000 ["__proto__",Symbol(next)] [Symbol(next)]"##,
        r##"moving [Symbol(moving),Symbol(next)] [Symbol(fresh),Symbol(next)] true true {"text":3,Symbol(next):1} {"7":4,Symbol(next):1} {Symbol(next):1} [Symbol(moving),Symbol(next)]"##,
        r##"effects {"fromObj":2999,Symbol(next):2999,Symbol(prev):3000} 3000 3000sss k1v1v2k3v3k4v4 {"a":2999,"name":2999,Symbol(next):2999,Symbol(prev):2999} RangeError:k5"##,
        r##"uses 2093480678 [1,"n","dflt","method","getter","static","field",true,false,2999,4,2999,"n",undefined,undefined] throws TypeError throws TypeError undefined undefined throws TypeError throws TypeError"##,
        r##"own {"name":"p","extra":1,Symbol(next):9} {"name":"q",Symbol(prev):2} {"value":9,"writable":false,"enumerable":true,"configurable":false} {"value":3,"writable":true,"enumerable":true,"configurable":true} [{"name":"p",Symbol(next):4},{"name":"q",Symbol(next):4}] 0q500q1000q1500q2000q2500q falsetruetrue[{"name":"p"},{"name":"q"}]"##,
        r##"wide 77806530 20 true {"a":1,"b":3,"c":5,"d":2999,Symbol(k0):2999,Symbol(k1):2,Symbol(k2):4,Symbol(k3):6} 9 17"##,
        r##"values 215982000 13 {"name":[2991],"kind":{"i":2991},"big":2991n,"nan":NaN,Symbol(next):2991,Symbol(prev):2991.25,Symbol(start):-0,Symbol(end):"str2991",Symbol(private):fn:values,Symbol(value):null} str0,str997,str1994,str2991,str3988,str4985,str5982,str6979,str7976,str8973,str9970,str10967,str11964"##,
        r##"inlined 13498500 13495500"##,
        r##"paused 0{"name":"sent0",Symbol(next):0}1{"name":"sent2",Symbol(next):1}2{"name":"sent4",Symbol(next):2} 89700"##,
        r##"converted 3000 6000 {"a":5998,"bumped":6000,"b":5999,Symbol(next):5999}"##,
        r##"compound 11250000 {"7":3000,"name":"xxxxxxx","kind":"set0",Symbol(next):7500,Symbol(prev):-3000,Symbol(start):1} -1854698412 throws TypeError throws TypeError throws TypeError throws TypeError [undefined,"none",undefined,0] throws TypeError throws TypeError 4"##,
    ];
    let got = run_ok();
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "line {i}");
    }
    assert_eq!(got.len(), expected.len());
}

/// The same answers with the JIT compiling at once, with no native code, with
/// Tier O leaving its code at every third guard, with a collection at every
/// safe point, and with each switch below.
#[test]
fn const_key_literal_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("deopt", "ZIPP_OPT_DEOPT_EVERY", "3"),
        ("collect", "ZIPP_GC_STRESS", "1"),
        ("no fold", "ZIPP_NO_CONST_KEY_LITERAL", "1"),
        ("no opt", "ZIPP_NO_OPT", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .arg("const_key_literal_answers")
            .arg("--nocapture")
            .env(key, value)
            .output()
            .expect("spawn mode child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{name} mode failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !stdout.contains("running 0 tests"),
            "the filter matched nothing in {name} mode"
        );
    }
}
