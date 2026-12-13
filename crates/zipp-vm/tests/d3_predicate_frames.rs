//! Recursive partial applications keep the original operands across a
//! short-circuit test, including when a child deopts or throws.
const PROGRAM: &str = r#"
function either(a, b) {
    return function pick(x, y) { return a(x, y) || b(y, x); };
}
function both(a, b) {
    return function check(x, y) { return a(x, y) && b(y, x); };
}
// Keep the lookup as a separate call so the combining closures can tier
// up independently, even when the inliner has feedback for their leaves.
function lookup(values, key) {
    for (let i = 0; i < values.length; ++i) {
        if (i === key) return values[i];
    }
}
function flipped(key, values) { return lookup(values, key); }

let any = lookup, all = lookup;
for (let i = 0; i < 64; ++i) {
    any = either(any, flipped);
    all = both(all, flipped);
}
const marker = { kind: 'original' };
const inputs = [false, true, 0, -0, NaN, null, undefined, '', 'x', 0n, 2n, marker];
for (let i = 0; i < 2400; ++i) {
    const k = i % inputs.length;
    if (!Object.is(any(inputs, k), inputs[k]) || !Object.is(all(inputs, k), inputs[k]))
        throw Error('changed operand at ' + i);
}

let effects = 0;
function fail() { ++effects; throw marker; }
const orThrow = either(any, fail), andThrow = both(all, fail);
const exits = [marker, false, 'after', null];
for (let i = 0; i < 800; ++i) {
    if (orThrow(exits, 0) !== marker || andThrow(exits, 1) !== false)
        throw Error('wrong short circuit');
}
try { orThrow(exits, 1); } catch (e) { if (e !== marker) throw e; }
try { andThrow(exits, 0); } catch (e) { if (e !== marker) throw e; }
console.log(effects, orThrow(exits, 2), andThrow(exits, 3));

// A self-tail jump changes the closure. Every link needs its own second
// callback, including when all those callbacks share one function body.
function select(a, b) { return x => a(x) || b(x); }
function match(k) { return x => x === k && k; }
let next = match(6);
for (let k = 5; k > 0; --k) next = select(match(k), next);
let total = 0;
for (let i = 0; i < 8000; ++i) total += next(i & 7);
console.log(total);

// Resolving a captured identity early must not attempt to invoke a skipped
// callback. A taken branch still throws, and a mutable binding is read late.
let rejected = 0;
for (const target of [undefined, 42, null, {}, 'text']) {
    const pick = select(next, target);
    if (pick(4) !== 4) throw Error('lost short-circuit result');
    try { pick(7); } catch (e) { if (!(e instanceof TypeError)) throw e; ++rejected; }
}
function replacing(b) {
    const first = x => { b = match(x); return false; };
    return x => first(x) || b(x);
}
const replace = replacing(null);
for (let i = 1; i <= 2000; ++i) {
    if (replace(i) !== i) throw Error('stale callback');
}
console.log(rejected, next(6));
"#;

#[test]
fn predicate_results_and_exits() {
    let run = zipp_vm::run(PROGRAM).expect("compile");
    assert!(run.error.is_none(), "{:?}", run.error);
    assert_eq!(run.output.join("\n").trim(), "2 after null\n21000\n5 6");
}

#[test]
fn predicate_modes() {
    for (key, value) in [
        ("ZIPP_NO_D3_COMPACT_PREDICATES", "1"),
        ("ZIPP_NO_D3_EARLY_PREDICATE", "1"),
        ("ZIPP_NO_D3_PREDICATE_BOOL", "1"),
        ("ZIPP_NO_D3_SELF_TAIL", "1"),
        ("ZIPP_OPT_DEOPT_EVERY", "3"),
        ("ZIPP_NOJIT", "1"),
    ] {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "predicate_results_and_exits"])
            .env("ZIPP_JIT_THRESHOLD", "1")
            .env(key, value)
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && log.contains("1 passed"),
            "{key}\n{log}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
