//! A class's own keys and its prototype's, as `Reflect.ownKeys` and the rest
//! list them, with Node 24's answers. Each script runs as a script and as a
//! module: a module's functions are numbered after the program's, which is
//! what the computed members' parked names tripped over.
//!
//! `MAIN`, one line each:
//!   order            static methods, accessors, computed members and fields
//!                    as written; fields after every method and accessor
//!   twice            a key defined twice, named and computed, in each order
//!   indexes          index keys first, then `length`, `name`, `prototype`
//!   deleted          a deleted key that comes back goes to the end
//!   derived          a derived class lists only its own
//!   made at run time classes from `eval` and from `Function`
//!   evaluated twice  one class body evaluated with two sets of keys
//!   copies           `Object.keys`, `getOwnPropertySymbols`, spread,
//!                    `Object.assign` and `getOwnPropertyDescriptors` of a
//!                    class with symbol-keyed statics
//!   one key, two kinds   a method and a getter of one key, computed and
//!                    named, in each order: the later one is the property
//!   one key, pairs   a getter and a setter of one key make a pair, and a
//!                    method after either replaces it
//!   fields           computed static fields, symbols given later
//!   no parked name is left   no key of any class above is a parked name,
//!                    and every key has a descriptor
//!
//! `SMALL` is a program whose function ids are as low as its classes'
//! member counts, where the compile pass renamed the wrong parked entry.
//!
//! Not asked: `get e(){} [k](){} set e(v){}` with `k` being "e". The named
//! pair is joined before the computed key is known, so the method replaces
//! both halves, where the setter written after it should be what is left.

const MAIN: &str = r##"
const S = (n) => Symbol.for(n);
const k = (s) => s;
const names = (o) => Reflect.ownKeys(o).map(String).join();
const say = (tag, ...parts) => console.log(tag + ': ' + parts.join(' | '));
const kind = (o, key) => { const x = Object.getOwnPropertyDescriptor(o, key); return x ? ('value' in x ? 'data' : (x.get ? 'get' : '') + (x.set ? 'set' : '')) : 'none'; };
const all = [];
const both = (C) => { all.push(C); return names(C) + ' / ' + names(C.prototype); };

class A { static [k('a')]() {} static b() {} static get c() { return 1; } static d = 1; static e() {} static set f(v) {} static [S('s1')]() {} static get [S('s2')]() { return 1; } static [S('s3')] = 2;
  [k('pa')]() {} pb() {} get pc() { return 1; } set [k('pd')](v) {} [S('p1')]() {} get [S('p2')]() { return 1; } }
say('order', both(A));

class B { static a() {} static get a() { return 1; } static get b() { return 1; } static b() {} static c() {} static [k('c')]() { return 'computed'; } static get [k('d')]() { return 1; } static set [k('d')](v) {} static [k('e')]() {} static get [k('e')]() { return 2; } }
say('twice', both(B), typeof B.a, typeof B.b, B.c(), B.d, B.e);

class C { static x = 1; static get y() { return 1; } static z() {} static 2() {} static get 1() { return 0; } static 0 = 0; static name() {} static get length() { return 9; } }
say('indexes', both(C), Object.keys(Object.getOwnPropertyDescriptors(C)).join());

class D { static m() {} static get g() { return 1; } static f = 1; }
delete D.m; D.late = 1; D.m = function () {}; Object.defineProperty(D, 'acc', { get() { return 1; }, configurable: true }); D.after = 2;
const d1 = names(D);
delete D.g; Object.defineProperty(D, 'g', { value: 1, configurable: true, enumerable: true, writable: true });
say('deleted', d1, both(D));

class E extends A { static get c() { return 2; } static [k('zz')] = 1; static { this.blk = 1; } static [k('yy')]() {} static after() {} }
say('derived', both(E));

const F = eval("(class F { static [String('a')]() {} static b() {} static get [String('c')]() { return 1; } static d = 1; [String('pa')]() {} get [String('pb')]() { return 1; } pc() {} })");
const G = new Function('k', "return class G { static [k('a')]() {} static b() {} static get [k('c')]() { return 1; } static d = 1; [k('pa')]() {} get [k('pb')]() { return 1; } pc() {} }")(k);
say('made at run time', both(F), both(G));

function mk(t) { return class H { static ['a' + t]() {} static b() {} static get ['c' + t]() { return 1; } static set ['c' + t](v) {} static d = t; ['pa' + t]() {} get ['pb' + t]() { return 1; } pc() {} }; }
function deep() { return function inner() { class I { ['x']() {} static get ['y']() { return 1; } [k('z')]() {} } return I; }; }
say('evaluated twice', both(mk(1)), both(mk(2)), both(deep()()));

say('copies', Object.keys(A).join(), Object.getOwnPropertyNames(B).join(), Object.getOwnPropertySymbols(A).map(String).join(), JSON.stringify(Object.entries({ ...A })), names(Object.assign({}, A)), names(Object.getOwnPropertyDescriptors(A)));

const row = (C) => kind(C.prototype, 'e') + ',' + kind(C, 'e') + ' ' + both(C);
say('one key, two kinds',
  row(class { [k('e')]() {} get [k('e')]() { return 2; } static [k('e')]() {} static get [k('e')]() { return 2; } }),
  row(class { get [k('e')]() { return 2; } [k('e')]() {} static get [k('e')]() { return 2; } static [k('e')]() {} }),
  row(class { [k('e')]() {} get e() { return 2; } static [k('e')]() {} static get e() { return 2; } }),
  row(class { get e() { return 2; } [k('e')]() {} static get e() { return 2; } static [k('e')]() {} }),
  row(class { e() {} get [k('e')]() { return 2; } static e() {} static get [k('e')]() { return 2; } }),
  row(class { get [k('e')]() { return 2; } e() {} static get [k('e')]() { return 2; } static e() {} }));
say('one key, pairs',
  row(class { get [k('e')]() { return 2; } set [k('e')](v) {} static get [k('e')]() { return 2; } static set [k('e')](v) {} }),
  row(class { get [k('e')]() { return 2; } set e(v) {} static get [k('e')]() { return 2; } static set e(v) {} }),
  row(class { set e(v) {} get [k('e')]() { return 2; } static set e(v) {} static get [k('e')]() { return 2; } }),
  row(class { a() {} [k('e')]() {} b() {} set [k('e')](v) {} c() {} static a() {} static [k('e')]() {} static b() {} static set [k('e')](v) {} static c() {} }),
  row(class { a() {} get [k('e')]() { return 1; } b() {} [k('e')]() {} c() {} static a() {} static get [k('e')]() { return 1; } static b() {} static [k('e')]() {} static c() {} }));

class Z { static e = 1; static get [k('f')]() { return 1; } static [k('g')] = 2; static [k('h')]() {} static get [S('zs')]() { return 1; } static [S('zt')] = 1; }
Z[S('late')] = 1; Object.defineProperty(Z, S('acc'), { get() { return 1; }, configurable: true });
say('fields', both(Z), Object.getOwnPropertySymbols(Z).map(String).join(), names(Object.assign({}, Z)));

let leaked = 0, missing = 0;
for (const C of all) for (const o of [C, C.prototype]) for (const key of Reflect.ownKeys(o)) {
  if (typeof key === 'string' && key.charCodeAt(0) < 32) leaked++;
  if (!Object.getOwnPropertyDescriptor(o, key)) missing++;
}
say('no parked name is left', all.length, leaked, missing);
"##;

const SMALL: &str = r##"
function mk(tag) {
  class C { ['a' + tag]() { return 1; } get ['g' + tag]() { return 2; } m() {} static ['s' + tag]() {} [Symbol.for('k' + tag)]() {} }
  return C;
}
const C = mk(1);
console.log(JSON.stringify(Object.getOwnPropertyNames(C.prototype)), JSON.stringify(Object.getOwnPropertyNames(C)), Reflect.ownKeys(C.prototype).length, new C().a1(), new C().g1);
class Top { ['t' + 1]() {} static ['u' + 1] = 1; static get ['v' + 1]() { return 0; } }
console.log(JSON.stringify(Object.getOwnPropertyNames(Top.prototype)), JSON.stringify(Object.getOwnPropertyNames(Top)));
"##;

fn as_script(src: &'static str) -> Vec<String> {
    let out = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || zipp_vm::run(src))
        .expect("spawn")
        .join()
        .expect("join")
        .expect("the script compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect()
}

fn as_module(src: &'static str, tag: &str) -> Vec<String> {
    let dir = std::env::temp_dir().join(format!("zipp class own keys {tag} {}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create the module directory");
    std::fs::write(dir.join("main.mjs"), src).expect("write main.mjs");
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

fn same(got: &[String], expected: &[&str], how: &str) {
    for (i, want) in expected.iter().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(*want), "{how}, line {i}");
    }
    assert_eq!(got.len(), expected.len(), "{how}");
}

const MAIN_EXPECTED: &[&str] = &[
        r##"order: length,name,prototype,a,b,c,e,f,d,Symbol(s1),Symbol(s2),Symbol(s3) / constructor,pa,pb,pc,pd,Symbol(p1),Symbol(p2)"##,
        r##"twice: length,name,prototype,a,b,c,d,e / constructor | number | function | computed | 1 | 2"##,
        r##"indexes: 0,1,2,length,name,prototype,y,z,x / constructor | 0,1,2,length,name,prototype,y,z,x"##,
        r##"deleted: length,name,prototype,g,f,late,m,acc,after | length,name,prototype,f,late,m,acc,after,g / constructor"##,
        r##"derived: length,name,prototype,c,yy,after,zz,blk / constructor"##,
        r##"made at run time: length,name,prototype,a,b,c,d / constructor,pa,pb,pc | length,name,prototype,a,b,c,d / constructor,pa,pb,pc"##,
        r##"evaluated twice: length,name,prototype,a1,b,c1,d / constructor,pa1,pb1,pc | length,name,prototype,a2,b,c2,d / constructor,pa2,pb2,pc | length,name,prototype,y / constructor,x,z"##,
        r##"copies: d | length,name,prototype,a,b,c,d,e | Symbol(s1),Symbol(s2),Symbol(s3) | [["d",1]] | d,Symbol(s3) | length,name,prototype,a,b,c,e,f,d,Symbol(s1),Symbol(s2),Symbol(s3)"##,
        r##"one key, two kinds: get,get length,name,prototype,e / constructor,e | data,data length,name,prototype,e / constructor,e | get,get length,name,prototype,e / constructor,e | data,data length,name,prototype,e / constructor,e | get,get length,name,prototype,e / constructor,e | data,data length,name,prototype,e / constructor,e"##,
        r##"one key, pairs: getset,getset length,name,prototype,e / constructor,e | getset,getset length,name,prototype,e / constructor,e | getset,getset length,name,prototype,e / constructor,e | set,set length,name,prototype,a,e,b,c / constructor,a,e,b,c | data,data length,name,prototype,a,e,b,c / constructor,a,e,b,c"##,
        r##"fields: length,name,prototype,f,h,e,g,Symbol(zs),Symbol(zt),Symbol(late),Symbol(acc) / constructor | Symbol(zs),Symbol(zt),Symbol(late),Symbol(acc) | e,g,Symbol(zt),Symbol(late)"##,
        r##"no parked name is left: 22 | 0 | 0"##,
];

const SMALL_EXPECTED: &[&str] = &[
        r##"["constructor","a1","g1","m"] ["length","name","prototype","s1"] 5 1 2"##,
        r##"["constructor","t1"] ["length","name","prototype","v1","u1"]"##,
];

#[test]
fn class_keys_answer_as_node_in_a_script() {
    same(&as_script(MAIN), MAIN_EXPECTED, "script");
}

#[test]
fn class_keys_answer_as_node_in_a_module() {
    same(&as_module(MAIN, "main"), MAIN_EXPECTED, "module");
}

#[test]
fn computed_members_keep_their_place_in_a_small_program() {
    same(&as_script(SMALL), SMALL_EXPECTED, "script");
    same(&as_module(SMALL, "small"), SMALL_EXPECTED, "module");
}

const AUTO_ACCESSOR_OVERRIDES: &str = r#"
let k = "x";

// Instance: later named getter & setter override computed auto-accessor.
class IA {
  #x = 1;
  accessor [k] = 2;
  get x() { return this.#x; }
  set x(v) { this.#x = v; }
  val() { return this.#x; }
}
const ia = new IA();
ia.x = 3;
console.log("IA", ia.x, ia.val());

// Instance: computed auto-accessor between named getter and named setter.
class IB {
  #x = 1;
  get x() { return this.#x; }
  accessor [k] = 2;
  set x(v) { this.#x = v; }
  val() { return this.#x; }
}
const ib = new IB();
ib.x = 3;
console.log("IB", ib.x, ib.val());

// Instance: later computed auto-accessor overrides both named getter & setter.
class IC {
  #x = 1;
  get x() { return this.#x; }
  set x(v) { this.#x = v; }
  accessor [k] = 2;
  val() { return this.#x; }
}
const ic = new IC();
ic.x = 3;
console.log("IC", ic.x, ic.val());

// Instance: later named method beats BOTH halves of computed auto-accessor,
// and later computed auto-accessor replaces an earlier named method.
class IM1 {
  accessor [k] = 2;
  x() { return 9; }
}
class IM2 {
  x() { return 9; }
  accessor [k] = 2;
}
const im1 = new IM1();
const im2 = new IM2();
im2.x = 7;
console.log("IM", typeof im1.x, im1.x(), typeof Object.getOwnPropertyDescriptor(IM1.prototype, "x").set, im2.x);

// Static equivalents.
class SA {
  static #x = 1;
  static accessor [k] = 2;
  static get x() { return this.#x; }
  static set x(v) { this.#x = v; }
  static val() { return this.#x; }
}
SA.x = 3;
class SB {
  static #x = 1;
  static get x() { return this.#x; }
  static accessor [k] = 2;
  static set x(v) { this.#x = v; }
  static val() { return this.#x; }
}
SB.x = 3;
class SM1 {
  static accessor [k] = 2;
  static x() { return 11; }
}
class SM2 {
  static x() { return 11; }
  static accessor [k] = 2;
}
SM2.x = 8;
console.log("S", SA.x, SA.val(), SB.x, SB.val(), typeof SM1.x, SM1.x(), SM2.x);

// Split named pair around a regular computed setter, plus redeclared computed auto-accessor.
class Split {
  #x = 1;
  get x() { return this.#x; }
  set [k](v) { this.#x = v + 100; }
  set x(v) { this.#x = v; }
}
const sp = new Split();
sp.x = 5;
class Redecl {
  accessor [k] = 1;
  accessor [k] = 4;
}
const rd = new Redecl();
const rd0 = rd.x;
rd.x = 6;
console.log("SR", sp.x, rd0, rd.x);
"#;

const AUTO_ACCESSOR_EXPECTED: &[&str] = &[
    "IA 3 3",
    "IB 2 3",
    "IC 3 1",
    "IM function 9 undefined 7",
    "S 3 3 2 3 function 11 8",
    "SR 5 4 6",
];

#[test]
fn computed_auto_accessor_overrides_keep_source_order() {
    same(&as_script(AUTO_ACCESSOR_OVERRIDES), AUTO_ACCESSOR_EXPECTED, "script");
    same(&as_module(AUTO_ACCESSOR_OVERRIDES, "auto_acc"), AUTO_ACCESSOR_EXPECTED, "module");
}
