//! `super(...)` from an arrow or an `eval` of a derived constructor, whose
//! parent may be derived itself, against Node. A bundler lowers class fields to
//! such an arrow (`(...args) => { super(...args); ...; return this; }`).
//!
//! Every constructor of a chain works on one instance, so a derived parent that
//! had bound its `this` made the child's `super()` look like a second one, and
//! the reverse: after a `super()` in an arrow, the constructor's own was let
//! through. A second `super()` constructs an object of its own before it throws,
//! and a parent that throws leaves `this` unbound for another try.

const SOURCE: &str = r##""use strict";
const t = (n, f) => { let r; try { r = f(); } catch (e) { r = e.constructor.name; } console.log(n, r); };
let made = 0;
class A { constructor(v) { made++; this.v = v; } }
class P extends A { constructor(v) { super(v + 1); this.p = 1; } }
class Q extends A { constructor(v) { return { q: v }; } }
class T extends A { constructor(v) { super(v); if (v === "bad") throw new RangeError("bad"); } }
const again = (f) => { try { f(); return "no throw"; } catch (e) { return e.constructor.name; } };
// What a bundler makes of a class with fields: super() in an arrow with a rest list.
class F1 extends P { constructor(...a) { const s = (...args) => { super(...args); this.x = "f"; return this; }; if (a[0] > 5) s(a[0]); else s(0); this.done = 1; } }
class F2 extends F1 { y = 2; constructor(a) { const s = (...args) => { super(...args); this.z = 3; return this; }; s(a); } }
class R1 extends T { constructor() { try { super("bad"); } catch {} let u; try { u = typeof this; } catch (e) { u = e.constructor.name; } super("ok"); this.u = u; } }
class R2 extends T { constructor() { const s = (v) => super(v); try { s("bad"); } catch {} let u; try { u = typeof this; } catch (e) { u = e.constructor.name; } s("ok"); this.u = u; } }
class R3 extends T { constructor() { try { super("bad"); } catch {} } }
class R4 extends T { constructor() { const s = (v) => super(v); try { s("bad"); } catch {} } }
class E1 extends P { constructor() { eval("super(7)"); this.two = again(() => super(8)); } }
class E2 extends P { constructor() { super(7); this.two = again(() => eval("super(8)")); } }
class N1 extends A { #x = 5; constructor() { const s = () => super(1); s(); this.two = again(s); this.x = this.#x; } }
class N2 extends N1 { #y = 6; constructor() { const s = () => super(); s(); this.y = this.#y; this.three = again(s); } }
class S1 extends A { constructor() { const s = () => super(1); super(again(() => s())); } }
class D0 extends P {}
class D1 extends D0 { constructor() { const s = () => super(3); s(); this.two = again(s); } }
class L1 extends Array { constructor() { const s = (...a) => super(...a); s(1, 2, 3); this.two = again(() => s(4)); } }
for (let k = 0; k < 3; k++) {
  let n = 0;
  for (const K of [F1, F2, R1, R2, R3, R4, E1, E2, N1, N2, S1, D0, D1, L1]) { made = 0; t(k + K.name, () => { const o = new K(9); return JSON.stringify(o) + " " + made + " " + (o instanceof K) + " " + JSON.stringify(Object.keys(o)); }); }
}
let sum = 0;
for (let i = 0; i < 20000; i++) { const o = new F2(i & 7); sum += o.v + o.z + o.y + o.done; }
console.log(sum);
"##;

/// What Node prints for one round; the last line follows the third.
const ROUND: &str = r##"F1 {"v":10,"p":1,"x":"f","done":1} 1 true ["v","p","x","done"]
F2 {"v":10,"p":1,"x":"f","done":1,"y":2,"z":3} 1 true ["v","p","x","done","y","z"]
R1 {"v":"ok","u":"ReferenceError"} 2 true ["v","u"]
R2 {"v":"ok","u":"ReferenceError"} 2 true ["v","u"]
R3 ReferenceError
R4 ReferenceError
E1 {"v":8,"p":1,"two":"ReferenceError"} 2 true ["v","p","two"]
E2 {"v":8,"p":1,"two":"ReferenceError"} 2 true ["v","p","two"]
N1 {"v":1,"two":"ReferenceError","x":5} 2 true ["v","two","x"]
N2 {"v":1,"two":"ReferenceError","x":5,"y":6,"three":"ReferenceError"} 4 true ["v","two","x","y","three"]
S1 ReferenceError
D0 {"v":10,"p":1} 1 true ["v","p"]
D1 {"v":4,"p":1,"two":"ReferenceError"} 2 true ["v","p","two"]
L1 [1,2,3] 0 true ["0","1","2","two"]"##;

#[test]
fn super_in_arrow_worker() {
    if std::env::var_os("ZIPP_SUPER_IN_ARROW_WORKER").is_none() {
        return;
    }
    let out = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(|| zipp_vm::run(SOURCE).expect("source compiles"))
        .expect("spawn the VM thread")
        .join()
        .expect("the VM thread");
    assert!(out.error.is_none(), "unexpected runtime error: {:?}", out.error);
    let mut expected: Vec<String> = (0..3).flat_map(|k| ROUND.lines().map(move |l| format!("{k}{l}"))).collect();
    expected.push("172500".to_string());
    assert_eq!(out.output, expected);
}

#[test]
fn super_in_arrow_matches_node() {
    let exe = std::env::current_exe().expect("test executable");
    for (mode, var) in [("default", ""), ("interpreter", "ZIPP_NOJIT"), ("compile-at-once", "ZIPP_JIT_THRESHOLD")] {
        let mut command = std::process::Command::new(&exe);
        command
            .args(["super_in_arrow_worker", "--exact", "--nocapture"])
            .env("ZIPP_SUPER_IN_ARROW_WORKER", "1")
            .env_remove("ZIPP_NOJIT")
            .env_remove("ZIPP_JIT_THRESHOLD");
        if !var.is_empty() {
            command.env(var, "1");
        }
        let out = command.output().expect("spawn the worker");
        assert!(
            out.status.success(),
            "{mode} diverged from node:\n--- stdout ---\n{}\n--- stderr ---\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
