//! Integer self-recursion past every native depth limit: compiled calls go on
//! to the declared stack's limit (`jit_self_recurse_max`), the interpreter
//! takes over there, and a runaway recursion is a RangeError that can be
//! caught and does not spoil what runs after it.

const SRC: &str = r#"
function run(n) { return n < 0 ? n : run(n + 1) + 1; }
function down(n) { return n === 0 ? 0 : down(n - 1) + 1; }
function big(n) { return n === 0 ? 2147483000 : big(n - 1) + 1; }
function ack(m, n) { return m === 0 ? n + 1 : n === 0 ? ack(m - 1, 1) : ack(m - 1, ack(m, n - 1)); }
for (let k = 0; k < 3000; k++) down(20);
let caught = 0;
for (let k = 0; k < 3; k++) { try { run(1); } catch (e) { caught += e instanceof RangeError ? 1 : 100; } }
console.log(caught);
for (const d of [1, 63, 64, 65, 255, 256, 257, 4000, 8190, 8191, 8192, 8193, 20000, 50000]) {
  if (down(d) !== d || big(d) !== 2147483000 + d) console.log("wrong at", d, down(d), big(d));
}
function nest(k) { return k === 0 ? down(9000) : [1].map(() => nest(k - 1))[0] + 1; }
console.log(nest(8), [3, 1, 2].sort((a, b) => (down(9000) & 0) + a - b).join());
console.log(ack(2, 300), ack(3, 5), down(10));
"#;

fn check(stack: usize, declare: bool) {
    let out = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            if declare {
                zipp_vm::set_native_stack_bytes(stack);
            }
            zipp_vm::run(SRC).expect("source compiles")
        })
        .expect("thread")
        .join()
        .expect("no panic");
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.output.join("\n").trim_end(), "3\n9008 1,2,3\n603 253 10");
}

#[test]
fn on_a_declared_stack() {
    check(256 << 20, true);
}

#[test]
fn on_a_small_declared_stack() {
    check(32 << 20, true);
}

#[test]
fn on_a_stack_nobody_declared() {
    check(64 << 20, false);
}
