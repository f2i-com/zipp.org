//! A cold predicate or getter fallback must not replay any observable work.

const SETUP: &str = r#"
"use strict";
function read(holder) { return holder.cursor.selected; }
const log = [];
class Cursor {
    constructor() {
        this.kind = 0;
        this.value = 'a';
        this.handler = {
            check(v) { log.push('check:' + v); return true; },
            show(v) { log.push('show:' + v); return v.toUpperCase(); }
        };
    }
    special() { return this.kind === 2 && this.handler.check(this.value); }
    get selected() { return this.special() ? this.handler.show(this.value) : this.value; }
}
const cursor = new Cursor();
const holder = {cursor};
for (let i = 0; i < 1200; i++) {
    if (read(holder) !== 'a') throw i;
}
"#;

fn check(case: &str, expected: &[&str]) {
    let out = zipp_vm::run(&[SETUP, case].concat()).unwrap();
    assert_eq!(out.error, None, "{:?}", out.errput);
    assert_eq!(out.output, expected);
}

#[test]
fn cold_paths_observe_mutation_and_throw_once() {
    check(
        r#"
cursor.kind = 2;
console.log(read(holder));
cursor.handler.check = v => { log.push(v); cursor.value = 'b'; return false; };
console.log(read(holder));
Object.defineProperty(cursor, 'kind', {
    get() { log.push('kind'); return 2; }
});
cursor.handler.check = v => { log.push(v); throw 'stop'; };
try { read(holder); } catch (e) { console.log(e, log.join(',')); }
"#,
        &["A", "b", "stop check:a,show:a,a,kind,b"],
    );
}

#[test]
fn method_and_getter_replacements_are_observed() {
    check(
        r#"
Cursor.prototype.special = function () { log.push('method'); return true; };
console.log(read(holder), log.join(','));
Object.defineProperty(Cursor.prototype, 'selected', {
    get() { return this.value + '!'; }
});
console.log(read(holder));
Object.defineProperty(cursor, 'selected', {value: 'own'});
console.log(read(holder));
"#,
        &["A method,show:a", "a!", "own"],
    );
}
