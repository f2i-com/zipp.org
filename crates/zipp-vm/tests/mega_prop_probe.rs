//! Mixed property reads keep their receiver and live arguments across memo
//! hits, inherited getters and misses, including after prototype changes.
//! Expected sums and exact getter invocation counts come from Node 24.
#[test]
fn mixed_getter_data_and_miss_probes() {
    let out = zipp_vm::run(
        r#"
"use strict";
let hits=0;
class Counter {
  constructor(n) { this.n=n; }
  get value() { ++hits; return this.n+2; }
  read(b) { return this.n+b; }
}
const proto = {
  get value() { ++hits; return this.n-1; },
  read(b) {return this.n-b;}
};
const list = [];
for(let j=0;j<32;j++){
  const o = j%3===0 ? new Counter(j) : Object.create(proto);
  o.n=j;
  o['p'+j]=j;
  if(j%4===1)Object.defineProperty(o,'value',{configurable:true,value:j+3});
  if(j%5===0) o.read=function(b){return this.n+2*b};
  if(j%7===0) { o.extra=42; o.keep=1; delete o.extra; }
  list.push(o);
}
function lookup(o) { return o.value; }
function sum(o,i,a,b,c) {
  return a+lookup(o)+o.read(i&3)+b+o.n+c+(o.absent===undefined ? 1:0);
}
function walk(n) {
  let s=0;
  for(let i=0;i<n;i++)s+=sum(list[i&31],i,2,7,13);
  return s;
}
console.log(walk(48000),hits);
Object.defineProperty(proto,'value',{get(){++hits;return this.n+4}});
Object.defineProperty(Counter.prototype,'read',{value:function(b){return b+this.n+1}});
Object.defineProperty(list[4],'absent',{value:2});
list[17]=new Proxy(list[17],{get(t,k,r){return Reflect.get(t,k,r);}});
console.log(walk(48000),hits);
"#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output.join("\n").trim(), "3381000 36000\n3504000 72000");
}

#[test]
fn named_read_results_survive_intervening_calls_and_shadowing() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        function f() {}
        function replace(o, i) { o.value = { id: i + 1 }; }
        function read(o, fn, i, call, apply) {
            const old = o.value, c = fn.call, a = fn.apply;
            replace(o, i);
            if (old.id !== i || c !== call || a !== apply) throw i;
        }
        const o = { value: { id: 0 } };
        for (let i = 0; i < 12000; ++i)
            read(o, f, i, Function.prototype.call, Function.prototype.apply);
        const x = {}, y = {};
        f.call = x;
        f.apply = y;
        for (let i = 12000; i < 24000; ++i) read(o, f, i, x, y);
        delete f.call;
        delete f.apply;
        read(o, f, 24000, Function.prototype.call, Function.prototype.apply);
        console.log(o.value.id);
        "#,
    )
    .expect("compiles");
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["24001"]);
}

#[test]
fn deleting_a_literal_key_keeps_other_instances_and_later_writes_intact() {
    let out = zipp_vm::run(r#"
        function make(i) { return { field: i }; }
        const original = make(42);
        for (let i = 0; i < 12000; i++) {
            const obj = make(i);
            if (obj.field !== i || !delete obj.field || "field" in obj) throw i;
            obj.other = i;
            obj.field = -i;
            if (obj.field !== -i || obj.other !== i || original.field !== 42) throw i;
            if (i === 11999) console.log(Object.keys(obj).join());
        }
        const numbered = { 0: 1 };
        delete numbered[0];
        console.log(Object.keys(numbered).length, numbered[0], original.field);
    "#).expect("compiles");
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["other,field", "0 undefined 42"]);
}

#[test]
fn mixed_shape_writes_respect_new_accessors_and_recreated_keys() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        const list = [];
        for (let i = 0; i < 48; i++) {
            const o = {};
            o['k' + i] = i;
            if (i & 1) o.pad = -1;
            o.value = 0;
            o.tail = i;
            list.push(o);
        }
        function store(o, v) { o.value = v; return o.value; }
        function walk() {
            for (let i = 0; i < 24000; i++) {
                const o = list[i % 48];
                if (store(o, i) !== i || o.tail !== i % 48) throw i;
            }
        }
        walk();
        let reads = 0, writes = 0, last;
        Object.defineProperty(list[4], 'value', {
            get() { ++reads; return last; },
            set(x) { ++writes; last = x; }
        });
        delete list[7].value;
        walk();
        console.log(reads, writes, list[7].value, list[4].tail);
        "#,
    )
    .expect("compiles");
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["500 500 23959 4"]);
}

#[test]
fn mixed_function_and_dictionary_stores_survive_version_misses() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        const list = [];
        for (let i = 0; i < 24; i++) {
            const o = i & 1 ? function () { return i; } : {};
            o.anchor = i;
            o.payload = 0;
            o['extra' + i] = i;
            delete o['extra' + i];
            list.push(o);
        }
        function store(o, v) { o.payload = v; return o.payload; }
        function walk() {
            for (let i = 0; i < 24000; i++) {
                const o = list[i % 24];
                if (store(o, i) !== i || o.anchor !== i % 24) throw i;
            }
        }
        walk();
        let hits = 0, saved;
        Object.defineProperty(list[5], 'payload', {
            get() { hits++; return saved; },
            set(v) { saved = v; }
        });
        delete list[8].payload;
        delete list[11].payload;
        walk();
        console.log(hits, saved, list[8].payload, list[11].payload, list[5]());
        "#,
    )
    .expect("compiles");
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["1000 23981 23984 23987 5"]);
}

#[test]
fn mixed_dictionary_and_function_updates_recheck_deleted_slots() {
    let out = zipp_vm::run(
        r#"
        "use strict";
        const list = [];
        for (let i = 0; i < 32; ++i) {
            const o = i % 3 ? {} : function () {};
            o["p" + i] = i;
            o.drop = 7;
            o.value = i;
            o.base = 2 * i;
            if (i % 2) delete o.drop;
            list.push(o);
        }
        function adjust(o, n) {
            o.value = o.value + n;
            return o.base + o.value;
        }
        let sum = 0;
        for (let i = 0; i < 48000; ++i) {
            const o = list[i & 31];
            if (i === 16001 || i === 32003) {
                delete o.value;
                o.base = i;
                o.value = -3;
            }
            sum += adjust(o, 1);
        }
        console.log(sum, list[1].value, list[3].value);
        "#,
    )
    .unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, ["69246500 997 497"]);
}
