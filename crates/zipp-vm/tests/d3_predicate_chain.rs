//! One-argument, by-value predicate chains. Cover both recursion directions,
//! mixed child kinds, exact operand returns and the call order after deopt.
const PROGRAM: &str = r#"
function either(a, b) { return x => a(x) || b(x); }
function both(a, b) { return x => a(x) && b(x); }
function first(x) { return x.first; }
function middle(x) { return x.middle; }
function last(x) { return x.last; }
function yes(x) { return true; }
function no(x) { return false; }
let any = first, all = first;
let suffixOr = last, suffixAnd = last;
for (let i = 0; i < 32; ++i) {
    any = either(any, no);
    all = both(all, yes);
    suffixOr = either(no, suffixOr);
    suffixAnd = both(yes, suffixAnd);
}
any = either(either(any, middle), suffixOr);
all = both(both(all, middle), suffixAnd);
const obj = {};
const good = [true, 1, -3.5, 2n, 'x', obj, Symbol('x')];
const bad = [false, null, undefined, NaN, 0, -0, 0n, ''];
for (let i = 0; i < 1800; ++i) {
    const t = good[i % good.length], f = bad[i % bad.length];
    const a = i % 3, end = (i & 1) ? f : t;
    const x = {first: a === 0 ? t : f, middle: a === 1 ? t : f, last: end};
    const y = {first: a === 0 ? f : t, middle: a === 1 ? f : t, last: end};
    if (!Object.is(any(x), a === 2 ? end : t)) throw Error('or ' + i);
    if (!Object.is(all(y), a === 2 ? end : f)) throw Error('and ' + i);
}

// Cross the default native depth limit, then enter a short chain again.
// A transient deopt must restore the original depth and preserve the value.
let deep = first;
for (let i = 0; i < 96; ++i) deep = either(deep, no);
for (let i = 0; i < 12; ++i) {
    if (deep({first: false}) !== false || deep({first: obj}) !== obj)
        throw Error('deep operand');
    if (all({first: true, middle: true, last: obj}) !== obj)
        throw Error('depth restore');
}

// A right target can be a primitive when the first operand short-circuits.
const orMissing = either(first, 1), andMissing = both(first, undefined);
for (let i = 0; i < 400; ++i) {
    if (orMissing({first: obj}) !== obj || !Object.is(andMissing({first: -0}), -0))
        throw Error('premature call');
}
let errors = 0;
try { orMissing({first: false}); } catch (e) { if (e instanceof TypeError) ++errors; }
try { andMissing({first: true}); } catch (e) { if (e instanceof TypeError) ++errors; }
if (errors !== 2) throw Error('missing TypeError');

// A mutating or throwing child must never run twice on a fallback. The
// callback reads the same receiver after all pending branches unwind.
let effects = 0;
function mutate(x) { ++effects; x.last = x; return false; }
function fail(x) { ++effects; throw x; }
const mutating = either(either(any, mutate), last);
const throwing = both(both(all, fail), yes);
for (let i = 0; i < 400; ++i) {
    const x = {first: false, middle: false, last: false};
    if (mutating(x) !== x) throw Error('stale result');
    const y = {first: true, middle: true, last: true};
    try { throwing(y); throw Error('expected throw'); }
    catch (e) { if (e !== y) throw e; }
}
if (effects !== 800) throw Error('duplicated effects ' + effects);
// Replacing a callback through a mutable cell must remain observable.
function mutable(a, b) {
    return [x => a(x) || b(x), next => { b = next; }];
}
const [read, change] = mutable(no, first);
const pair = {first: 5, last: 7};
for (let i = 0; i < 400; ++i) {
    change(i & 1 ? first : last);
    if (read(pair) !== (i & 1 ? 5 : 7)) throw Error('stale callback');
}
// The first call can grow the heap and revoke the second callback. Only
// the captured value is stable. Its invocation must still check the proxy.
let pending;
function grow(x) {
    if (x === 0) {
        const objects = [];
        for (let i = 0; i < 8192; ++i) objects.push({i});
        pending.revoke();
        return false;
    }
    return x;
}
pending = Proxy.revocable(yes, {});
const guarded = either(grow, pending.proxy);
for (let i = 1; i < 500; ++i) {
    if (guarded(i) !== i) throw Error('short circuit');
}
try { guarded(0); throw Error('expected revoked proxy'); }
catch (e) { if (!(e instanceof TypeError)) throw e; }
// An uncompiled leaf forces nested windowed calls. The combiner body
// is shared but every level needs its own saved right-hand callback.
function nested(depth) {
    const base = new Proxy(x => {
        if (++x.visits !== 1) throw Error('replayed leaf');
        if (x.grow) {
            const data = [];
            for (let k = 0; k < 8192; ++k) data.push({k});
            x.last = data[8191].k;
        }
        return x.stop === 0 && x;
    }, {});
    let pick = base, gate;
    for (let k = 1; k <= depth; ++k) {
        let right = x => {
            if (++x.visits !== k + 1) throw Error('wrong closure ' + k);
            // Re-enter this chain while outer right operands are pending.
            // Catch the inner throw, then resume with the outer argument.
            if (k === 3 && x.inner) {
                try { pick(x.inner); throw Error('missing inner throw'); }
                catch (e) { if (e !== x.inner || e.visits !== e.fail + 1) throw e; }
                if (x.revoke) gate.revoke();
            }
            if (k === x.fail) throw x;
            return k === x.stop && x;
        };
        if (k === 8) {
            gate = Proxy.revocable(right, {});
            right = gate.proxy;
        }
        pick = either(pick, right);
    }
    return pick;
}
const shallow = nested(12), wide = nested(96);
for (let i = 0; i < 900; ++i) {
    const depth = i < 600 ? 12 : 96;
    const pick = i < 600 ? shallow : wide;
    const stop = i % (depth + 2);
    const fail = i % 17 === 0 ? 5 : -1;
    const x = {visits: 0, stop, fail, grow: i % 97 === 0};
    if (i % 23 === 0) x.inner = {visits: 0, fail: i & 1 ? 1 : depth - 1};
    try {
        const result = pick(x);
        if (fail > 0 && stop >= fail) throw Error('missing throw');
        if (result !== (stop <= depth ? x : false)) throw Error('wrong result');
        if (x.visits !== Math.min(depth, stop) + 1) throw Error('wrong short circuit');
    } catch (e) {
        if (e !== x || fail < 0 || stop < fail || x.visits !== fail + 1) throw e;
    }
    if (x.grow && x.last !== 8191) throw Error('lost argument');
}
// Revoke a suspended right operand on each chain. It must be skipped on
// an early return and throw at its original position when reached.
const skipped = {visits: 0, stop: 4, revoke: true, inner: {visits: 0, fail: 11, grow: true}};
if (wide(skipped) !== skipped || skipped.visits !== 5) throw Error('premature proxy call');
const reached = {visits: 0, revoke: true, inner: {visits: 0, fail: 1}};
try { shallow(reached); throw Error('missing nested TypeError'); }
catch (e) { if (!(e instanceof TypeError) || reached.visits !== 8) throw e; }
const recovered = {visits: 0, stop: 7};
if (shallow(recovered) !== recovered || recovered.visits !== 8) throw Error('lost outer state');
console.log(errors, effects);
"#;

#[test]
fn predicate_chain_operands_and_exits() {
    let run = zipp_vm::run(PROGRAM).expect("compile");
    assert!(run.error.is_none(), "{:?}", run.error);
    assert_eq!(run.output.join("\n").trim(), "2 800");
}

#[test]
fn predicate_chain_modes() {
    for (key, value) in [
        ("ZIPP_OPT_TIER_UP", "1"),
        ("ZIPP_NO_D3_PREDICATE_CHAIN", "1"),
        ("ZIPP_NO_WINDOW_SELF_CALL", "1"),
        ("ZIPP_NO_WINDOW_WALK", "1"),
        ("ZIPP_NOJIT", "1"),
        ("ZIPP_OPT_DEOPT_EVERY", "3"),
    ] {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "predicate_chain_operands_and_exits"])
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
