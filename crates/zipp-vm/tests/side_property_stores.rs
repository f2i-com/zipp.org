//! `x.key = v` on an Array, a Map or a Set, and on an instance of a class that
//! extends one, takes a direct route when the prototype chain has nothing of
//! the name (`Vm::set_side_prop_plain`). The rules around it: setters and
//! read-only properties of the chain that appear later, frozen and sealed
//! receivers, the names each kind gives a meaning of its own, index names.
//! `EXPECTED` is Node 24's output, and every mode must print it.

const PROGRAM: &str = r##"'use strict';
var out = [], S = Symbol('s'), T = Symbol('t');
function attempt(f) { try { return f(); } catch (e) { return e.name; } }
class A extends Array { constructor(o) { super(); this.owner = o; } }
class B extends Array { constructor(o) { super(); this.owner = o; } set owner(v) { this.push(v); } get owner() { return 'got'; } }
class C extends Array { get only() { return 'g'; } }
class M extends Map { constructor(o) { super([[1, 2]]); this.owner = o; this[S] = o; } }
class W extends Set { constructor(o) { super([1, 2]); this[S] = o; this.size2 = this.size; } }
class F extends Set { constructor(o) { super(); this.tag = o; Object.freeze(this); } }
function store(x, v) { x.owner = v; return x.owner; }
function sym(x, v) { x[S] = v; return x[S]; }
function only(x, v) { x.only = v; return x.only; }
function size(x, v) { x.size = v; return x.size; }
function idx(x, v) { x['1'] = v; x['01'] = v; x['-1'] = v; return x.length + Object.keys(x).join(); }
function idxKey(x, k, v) { x[k] = v; return x.length + Object.keys(x).join(); }
function phase(name, f) { var seen = []; for (var i = 0; i < 1500; i++) { var r = String(attempt(function () { return f(i); })); r = r.replace(new RegExp('\\b' + i + '\\b', 'g'), 'I'); if (seen.indexOf(r) < 0) seen.push(r); } out.push(name + ': ' + seen.slice(0, 6).join(' | ') + ' #' + seen.length); }
function run() {
  phase('array subclass', function (i) { var a = new A(i); a.push(5); return a.owner + ',' + a.length + ',' + Object.keys(a) + ',' + JSON.stringify(Object.getOwnPropertyDescriptor(a, 'owner')); });
  phase('setter on the class', function (i) { var b = new B(i); return b.length + ',' + b.owner + ',' + Object.keys(b); });
  phase('getter only', function (i) { return only(new C(), i); });
  phase('map', function (i) { var m = new M(i); return m.owner + ',' + m[S] + ',' + m.size + ',' + m.get(1) + ',' + Object.keys(m) + ',' + Object.getOwnPropertySymbols(m).length; });
  phase('set', function (i) { var w = new W(i); return w[S] + ',' + w.size2 + ',' + w.has(2) + ',' + w.has(9) + ',' + Object.keys(w); });
  phase('frozen set', function (i) { var f = new F(i); return f.tag + ',' + store(f, 1); });
  phase('plain array', function (i) { var a = [1, 2]; return store(a, i) + ',' + store(a, i) + ',' + sym(a, i) + ',' + a.length + ',' + Object.keys(a); });
  phase('plain map', function (i) { return store(new Map(), i) + ',' + sym(new Set(), i); });
  phase('size is read only', function (i) { return size(new Map([[1, 1]]), i); });
  phase('frozen array', function (i) { return store(Object.freeze([1]), i); });
  phase('sealed array', function (i) { return store(Object.seal([1]), i); });
  phase('not extensible, own', function (i) { var a = [1]; a.owner = 0; Object.preventExtensions(a); return store(a, i) + ',' + attempt(function () { return sym(a, i); }); });
  phase('read only own', function (i) { var a = [1]; Object.defineProperty(a, 'owner', { value: 7, configurable: true }); return store(a, i); });
  phase('accessor own', function (i) { var a = [1], g; Object.defineProperty(a, 'owner', { get: function () { return 'g' + g; }, set: function (v) { g = v; } }); return store(a, i); });
  phase('index names', function (i) { return idx([1, 2, 3], i); });
  phase('index keys', function (i) { return idxKey([1, 2, 3], ['5', 'x', 'length', '1e3'][i & 3], 9); });
  phase('arguments', function (i) { return (function () { return store(arguments, i) + arguments.length + Object.keys(arguments); })(1, 2); });
  phase('match', function (i) { var m = /a(?<g>b)/.exec('xab'); m.index = i; m.extra = i; return m.index + ',' + m.input + ',' + m.extra + ',' + Object.keys(m); });
  phase('null prototype', function (i) { var a = [1]; Object.setPrototypeOf(a, null); a.owner = i; return a.owner + ',' + a.length; });
  phase('other prototype', function (i) { var a = [1]; Object.setPrototypeOf(a, { set owner(v) { this.seen = v; } }); a.owner = i; return a.owner + ',' + a.seen; });
  phase('iterator', function (i) { var a = [1, 2]; a[Symbol.iterator] = function* () { yield i; }; return [...a].join(); });
}
run();
Object.defineProperty(Array.prototype, 'owner', { configurable: true, set: function (v) { this.via = v; }, get: function () { return 'proto ' + this.via; } });
out.push('-- setter on Array.prototype'); run(); delete Array.prototype.owner;
Object.defineProperty(Object.prototype, 'owner', { configurable: true, writable: false, value: 'fixed' });
out.push('-- read only on Object.prototype'); run(); delete Object.prototype.owner;
Object.defineProperty(Set.prototype, S, { configurable: true, set: function (v) { this.viaSym = v; } });
out.push('-- symbol setter on Set.prototype'); run(); delete Set.prototype[S];
out.push('-- restored'); run();
console.log(out.join('\n'));
"##;

const EXPECTED: &str = r##"array subclass: I,1,I,owner,{"value":I,"writable":true,"enumerable":true,"configurable":true} | I,I,0,owner,{"value":I,"writable":true,"enumerable":true,"configurable":true} | I,1,0,owner,{"value":I,"writable":true,"enumerable":true,"configurable":true} #3
setter on the class: 1,got,I | I,got,0 | 1,got,0 #3
getter only: TypeError #1
map: I,I,1,2,owner,1 | I,I,I,2,owner,I | I,I,1,I,owner,1 #3
set: I,2,true,false,size2 | I,I,true,false,size2 #2
frozen set: TypeError #1
plain array: I,I,I,2,I,1,owner | I,I,I,2,0,I,owner | I,I,I,I,0,1,owner | I,I,I,2,0,1,owner #4
plain map: I,I #1
size is read only: TypeError #1
frozen array: TypeError #1
sealed array: TypeError #1
not extensible, own: I,TypeError #1
read only own: TypeError #1
accessor own: g0 | g1 | g2 | g3 | g4 | g5 #1500
index names: 30,1,2,01,-1 | 30,I,2,01,-I | 30,1,I,01,-1 | I,1,2,01,-1 #4
index keys: 60,1,2,5 | 30,I,2,x | 90,1,I | 30,1,2,1e3 | 30,1,2,x | 90,1,2 #8
arguments: 20,1,owner | 30,I,owner | 40,1,owner | 50,1,owner | 60,1,owner | 70,1,owner #1500
match: I,xab,I,I,1,index,input,groups,extra | I,xab,I,0,I,index,input,groups,extra | I,xab,I,0,1,index,input,groups,extra #3
null prototype: I,1 | I,I #2
other prototype: undefined,I #1
iterator: I #1
-- setter on Array.prototype
array subclass: proto I,1,I,via,undefined | proto I,I,0,via,undefined | proto I,1,0,via,undefined #3
setter on the class: 1,got,I | I,got,0 | 1,got,0 #3
getter only: TypeError #1
map: I,I,1,2,owner,1 | I,I,I,2,owner,I | I,I,1,I,owner,1 #3
set: I,2,true,false,size2 | I,I,true,false,size2 #2
frozen set: TypeError #1
plain array: proto I,proto I,I,2,I,1,via | proto I,proto I,I,2,0,I,via | proto I,proto I,I,I,0,1,via | proto I,proto I,I,2,0,1,via #4
plain map: I,I #1
size is read only: TypeError #1
frozen array: TypeError #1
sealed array: TypeError #1
not extensible, own: proto I,TypeError #1
read only own: TypeError #1
accessor own: g0 | g1 | g2 | g3 | g4 | g5 #1500
index names: 30,1,2,01,-1 | 30,I,2,01,-I | 30,1,I,01,-1 | I,1,2,01,-1 #4
index keys: 60,1,2,5 | 30,I,2,x | 90,1,I | 30,1,2,1e3 | 30,1,2,x | 90,1,2 #8
arguments: 20,1,owner | 30,I,owner | 40,1,owner | 50,1,owner | 60,1,owner | 70,1,owner #1500
match: I,xab,I,I,1,index,input,groups,extra | I,xab,I,0,I,index,input,groups,extra | I,xab,I,0,1,index,input,groups,extra #3
null prototype: I,1 | I,I #2
other prototype: undefined,I #1
iterator: I #1
-- read only on Object.prototype
array subclass: TypeError #1
setter on the class: 1,got,I | I,got,0 | 1,got,0 #3
getter only: TypeError #1
map: TypeError #1
set: I,2,true,false,size2 | I,I,true,false,size2 #2
frozen set: TypeError #1
plain array: TypeError #1
plain map: TypeError #1
size is read only: TypeError #1
frozen array: TypeError #1
sealed array: TypeError #1
not extensible, own: TypeError #1
read only own: TypeError #1
accessor own: g0 | g1 | g2 | g3 | g4 | g5 #1500
index names: 30,1,2,01,-1 | 30,I,2,01,-I | 30,1,I,01,-1 | I,1,2,01,-1 #4
index keys: 60,1,2,5 | 30,I,2,x | 90,1,I | 30,1,2,1e3 | 30,1,2,x | 90,1,2 #8
arguments: TypeError #1
match: I,xab,I,I,1,index,input,groups,extra | I,xab,I,0,I,index,input,groups,extra | I,xab,I,0,1,index,input,groups,extra #3
null prototype: I,1 | I,I #2
other prototype: undefined,I #1
iterator: I #1
-- symbol setter on Set.prototype
array subclass: I,1,I,owner,{"value":I,"writable":true,"enumerable":true,"configurable":true} | I,I,0,owner,{"value":I,"writable":true,"enumerable":true,"configurable":true} | I,1,0,owner,{"value":I,"writable":true,"enumerable":true,"configurable":true} #3
setter on the class: 1,got,I | I,got,0 | 1,got,0 #3
getter only: TypeError #1
map: I,I,1,2,owner,1 | I,I,I,2,owner,I | I,I,1,I,owner,1 #3
set: undefined,2,true,false,viaSym,size2 | undefined,I,true,false,viaSym,size2 #2
frozen set: TypeError #1
plain array: I,I,I,2,I,1,owner | I,I,I,2,0,I,owner | I,I,I,I,0,1,owner | I,I,I,2,0,1,owner #4
plain map: I,undefined #1
size is read only: TypeError #1
frozen array: TypeError #1
sealed array: TypeError #1
not extensible, own: I,TypeError #1
read only own: TypeError #1
accessor own: g0 | g1 | g2 | g3 | g4 | g5 #1500
index names: 30,1,2,01,-1 | 30,I,2,01,-I | 30,1,I,01,-1 | I,1,2,01,-1 #4
index keys: 60,1,2,5 | 30,I,2,x | 90,1,I | 30,1,2,1e3 | 30,1,2,x | 90,1,2 #8
arguments: 20,1,owner | 30,I,owner | 40,1,owner | 50,1,owner | 60,1,owner | 70,1,owner #1500
match: I,xab,I,I,1,index,input,groups,extra | I,xab,I,0,I,index,input,groups,extra | I,xab,I,0,1,index,input,groups,extra #3
null prototype: I,1 | I,I #2
other prototype: undefined,I #1
iterator: I #1
-- restored
array subclass: I,1,I,owner,{"value":I,"writable":true,"enumerable":true,"configurable":true} | I,I,0,owner,{"value":I,"writable":true,"enumerable":true,"configurable":true} | I,1,0,owner,{"value":I,"writable":true,"enumerable":true,"configurable":true} #3
setter on the class: 1,got,I | I,got,0 | 1,got,0 #3
getter only: TypeError #1
map: I,I,1,2,owner,1 | I,I,I,2,owner,I | I,I,1,I,owner,1 #3
set: I,2,true,false,size2 | I,I,true,false,size2 #2
frozen set: TypeError #1
plain array: I,I,I,2,I,1,owner | I,I,I,2,0,I,owner | I,I,I,I,0,1,owner | I,I,I,2,0,1,owner #4
plain map: I,I #1
size is read only: TypeError #1
frozen array: TypeError #1
sealed array: TypeError #1
not extensible, own: I,TypeError #1
read only own: TypeError #1
accessor own: g0 | g1 | g2 | g3 | g4 | g5 #1500
index names: 30,1,2,01,-1 | 30,I,2,01,-I | 30,1,I,01,-1 | I,1,2,01,-1 #4
index keys: 60,1,2,5 | 30,I,2,x | 90,1,I | 30,1,2,1e3 | 30,1,2,x | 90,1,2 #8
arguments: 20,1,owner | 30,I,owner | 40,1,owner | 50,1,owner | 60,1,owner | 70,1,owner #1500
match: I,xab,I,I,1,index,input,groups,extra | I,xab,I,0,I,index,input,groups,extra | I,xab,I,0,1,index,input,groups,extra #3
null prototype: I,1 | I,I #2
other prototype: undefined,I #1
iterator: I #1
"##;

#[test]
fn side_property_stores_answer_as_node() {
    let out = zipp_vm::run(PROGRAM).expect("source compiles");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let got: Vec<String> = out.output.iter().flat_map(|l| l.lines().map(str::to_string)).collect();
    for (i, want) in EXPECTED.lines().enumerate() {
        assert_eq!(got.get(i).map(String::as_str), Some(want), "line {i}");
    }
    assert_eq!(got.len(), EXPECTED.lines().count());
}

#[test]
fn side_property_stores_all_modes_answer_identically() {
    let exe = std::env::current_exe().expect("test exe path");
    for (name, key, value) in [
        ("eager", "ZIPP_JIT_THRESHOLD", "1"),
        ("nojit", "ZIPP_NOJIT", "1"),
        ("no helper thread", "ZIPP_NO_OPT_THREAD", "1"),
        ("general store", "ZIPP_NO_SIDE_PROP_PLAIN", "1"),
        ("verify barriers", "ZIPP_NURSERY_VERIFY", "1"),
    ] {
        let out = std::process::Command::new(&exe)
            .args(["side_property_stores_answer_as_node", "--exact", "--nocapture"])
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
