//! A builtin or a spread moves any amount of memory inside one instruction,
//! where the heap ceiling's poll and the step budget do not see it. What it
//! takes is admitted first: no request may be far past the ceiling, and work in
//! proportion to a length is charged as steps.

#![cfg(feature = "instrument")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use zipp_vm::embed::compile_script;

/// The process's memory: what is held, the most that was, and all that was
/// ever asked for. Past [`REFUSE`] it answers as an exhausted machine does.
struct Counted;

static HELD: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);
static TOTAL: AtomicUsize = AtomicUsize::new(0);
static REFUSE: AtomicUsize = AtomicUsize::new(PLENTY);
const PLENTY: usize = 1 << 30;

fn took(bytes: usize) {
    TOTAL.fetch_add(bytes, Ordering::Relaxed);
    let held = HELD.fetch_add(bytes, Ordering::Relaxed) + bytes;
    MOST.fetch_max(held, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if HELD.load(Ordering::Relaxed) + layout.size() > REFUSE.load(Ordering::Relaxed) {
            return std::ptr::null_mut();
        }
        took(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        HELD.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counted = Counted;

/// The figures above are the process's, so the measuring tests take turns.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

const CEILING: usize = 32 << 20;

/// Run under a ceiling and a step budget: the error, what was printed, and the
/// most memory held above what the process started with.
fn run_under(source: &str, steps: u64) -> (Option<String>, Vec<String>, usize) {
    run_within(source, steps, PLENTY, CEILING)
}

/// [`run_under`] another ceiling, on a machine that has `memory` more bytes
/// than the program starts with.
fn run_within(source: &str, steps: u64, memory: usize, ceiling: usize) -> (Option<String>, Vec<String>, usize) {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = compile_script(source).expect("compiles");
    state.set_limits(steps, None);
    state.set_heap_limit(ceiling);
    let start = HELD.load(Ordering::Relaxed);
    MOST.store(start, Ordering::Relaxed);
    REFUSE.store(start + memory, Ordering::Relaxed);
    let error = state.run_init().err();
    REFUSE.store(PLENTY, Ordering::Relaxed);
    let most = MOST.load(Ordering::Relaxed) - start;
    (error, state.take_output(), most)
}

/// Each keeps doubling, or asks for one result far past the ceiling. A `catch`
/// is no way round it: the ceiling's error is terminal.
const PAST_THE_CEILING: &[&str] = &[
    "let b = [0, 1, 2, 3]; for (;;) b = [...b, ...b];",
    "let b = [0, 1, 2, 3]; for (;;) b.push(...b);",
    "let b = [0, 1, 2, 3]; for (;;) Array.prototype.push.apply(b, b);",
    "let b = [0, 1, 2, 3]; for (;;) b.splice(0, 0, ...b);",
    "let b = [0, 1, 2, 3]; for (;;) b.unshift(...b);",
    "let b = [0, 1, 2, 3]; for (;;) b = b.concat(b);",
    "let b = [0, 1, 2, 3]; function f(...r) { return r; } for (;;) b = f(...b, ...b);",
    "const s = new Set(); for (let i = 0; i < 2e5; i++) s.add(i); const k = []; for (;;) k.push([...s, ...s]);",
    "const m = new Map(); for (let i = 0; i < 5e4; i++) m.set(i, i); const k = []; for (;;) k.push([...m]);",
    "JSON.parse('[' + '[],'.repeat(4e6) + '0]');",
    "JSON.parse('{' + Array.from({ length: 2e5 }, (_, i) => '\"k' + i + '\":[]').join() + '}'); for (const k = [];;) k.push(JSON.parse('[' + '[],'.repeat(1e5) + '0]'));",
    "Object.entries('a'.repeat(2e7));",
    "Object.keys('a'.repeat(2e7));",
    "Object.getOwnPropertyNames('a'.repeat(2e7));",
    "Object.assign({}, 'a'.repeat(2e7));",
    "({ ...'a'.repeat(2e7) });",
    "Object.getOwnPropertyDescriptors(Object('a'.repeat(2e7)));",
    "[...'ab'.repeat(1e7)];",
    "[...'a'.repeat(4e6).matchAll(/a/g)];",
    "[...String.fromCharCode(...Array.from({ length: 4000 }, (_, i) => 0x4e00 + i)).repeat(1000)];",
    "Array.from(String.fromCharCode(...Array.from({ length: 4000 }, (_, i) => 0x4e00 + i)).repeat(1000));",
    "new Set(String.fromCharCode(...Array.from({ length: 4000 }, (_, i) => 0x4e00 + i)).repeat(1000));",
    "String.fromCharCode(...Array.from({ length: 4000 }, (_, i) => 0x4e00 + i)).repeat(1000)[Symbol.iterator]();",
    "'a'.repeat(1e5).replace(/a/g, 'b'.repeat(1e5));",
    "'a'.repeat(1e5).replace(/a/g, () => 'b'.repeat(1e5));",
    "let s = 'ab'; for (;;) s += s;",
    "const p = 'x'.repeat(2 ** 22); let s = ''; for (;;) s += p;",
    "const a = 'x'.repeat(1000); let o = Array(8).fill(a); for (let i = 0; i < 6; i++) o = Array(8).fill(o); JSON.stringify(o);",
    "const o = Array(64).fill({ toJSON() { return 'y'.repeat(2 ** 20); } }); JSON.stringify(o);",
    "const b = new ArrayBuffer(8, { maxByteLength: 2 ** 27 }); b.resize(2 ** 27);",
    "const k = []; for (;;) k.push(new Set(Array(2e5).fill(0).map((_, i) => i)));",
];

#[test]
fn one_instruction_does_not_run_past_the_heap_ceiling() {
    for source in PAST_THE_CEILING {
        let caught = format!("try {{ {source} }} catch (e) {{ console.log('caught'); }} for (;;);");
        // (The hardened profile's regular expressions have a smaller budget of
        // their own, whose error a program may catch.)
        let own_budget = cfg!(feature = "safe-sandbox") && source.contains(".replace(/");
        for program in [(*source).to_string(), caught].into_iter().take(if own_budget { 1 } else { 2 }) {
            let (error, output, most) = run_under(&program, 50_000_000);
            let error = error.unwrap_or_default();
            assert!(error.contains("memory budget"), "{error:?} from {program}");
            assert!(output.is_empty(), "{output:?} from {program}");
            // (A doubling store holds its old buffer while it fills the new
            // one, and an argument list is copied on its way.)
            assert!(most < 6 * CEILING, "{} MB held by {program}", most >> 20);
        }
    }
}

/// A WebAssembly module's memory ends at twice its ceiling, and an argument
/// list is copied on its way to a call, where no heap figure counts it. What
/// the allocator refuses there is the ceiling's error, not the process's end.
#[test]
fn a_refused_argument_list_is_the_ceilings_error() {
    for step in [
        "b.push(...b)",
        "Array.prototype.push.apply(b, b)",
        "b.splice(0, 0, ...b)",
        "b.unshift(...b)",
        "b = b.concat(b); Math.max(...b)",
        "b = rest(...b, ...b)",
        "b = rest.apply(null, b).concat(b)",
        "b = Reflect.apply(rest, null, b).concat(b)",
        "b = rest.bind(null)(...b, ...b)",
        "b = listed(...b, ...b)",
        "b = new Held(...b, ...b).r",
        "b = new Sub(...b, ...b).r",
        "b = held.m(...b, ...b)",
        "b = steps(...b, ...b).next().value",
        "later(...b, ...b); b = b.concat(b)",
    ] {
        let source = format!(
            "let b = [0, 1, 2, 3]; const rest = (...r) => r; function listed() {{ return [...arguments]; }}\n\
             class Held {{ constructor(...r) {{ this.r = r; }} m(...r) {{ return r; }} }} class Sub extends Held {{}}\n\
             const held = new Held(); function* steps(...r) {{ yield r; }} async function later(...r) {{ await 0; return r; }}\n\
             for (;;) {{ {step}; }}"
        );
        let (error, _, _) = run_within(&source, 50_000_000, 2 * CEILING, CEILING);
        let error = error.unwrap_or_default();
        assert!(error.contains("memory budget"), "{error:?} from {step}");
    }
}

/// What fits is untouched, the ceiling's exact arithmetic included: garbage is
/// collected before it counts. (The register file counts too, 34 MB of it for
/// a top level this wide.)
#[test]
fn work_that_fits_the_ceiling_runs() {
    let (error, output, _) = run_within(
        "const a = Array(1e5).fill(1); let m = 0;\n\
         for (let i = 0; i < 300; i++) { m = Math.max(...a); [...a, ...a]; a.slice(); a.concat(a); }\n\
         const b = []; for (let i = 0; i < 20; i++) b.push(...a.slice(0, 5000));\n\
         console.log(m, b.length, JSON.parse(JSON.stringify(a)).length);\n\
         console.log(new Set(a).size, [...'ab'.repeat(5e4)].length, 'a'.repeat(1e5).replace(/a/g, 'bc').length);",
        50_000_000,
        PLENTY,
        2 * CEILING,
    );
    assert_eq!(error, None);
    assert_eq!(output, ["1 100000 100000", "1 100000 200000"]);
}

/// A million steps: enough for any of these to say hello and no more.
#[test]
fn native_loops_spend_the_step_budget() {
    for source in [
        "Array.prototype.sort.call({ length: 2 ** 53 - 1 });",
        "Array.prototype.sort.call({ length: 2 ** 32 }, () => 0);",
        "Array.prototype.reverse.call({ length: 2 ** 53 - 1 });",
        "Array.prototype.indexOf.call({ length: 2 ** 53 - 1 }, 1);",
        "Array.prototype.includes.call({ length: 2 ** 53 - 1 }, 1);",
        "Array.prototype.join.call({ length: 2 ** 27 });",
        "Array.prototype.fill.call({ length: 2 ** 53 - 1 }, 1);",
        "Array.prototype.copyWithin.call({ length: 2 ** 53 - 1 }, 1, 2);",
        "Array.prototype.unshift.call({ length: 2 ** 52 }, 1);",
        "const a = Array(1e6).fill(1); for (;;) a.indexOf(2);",
        "const a = Array(1e6).fill(1); for (;;) a.reverse();",
        "let g = []; for (let i = 0; i < 40; i++) g = [g, g]; g.flat(Infinity);",
        "const a = Array(1e6).fill(1); for (;;) a.slice();",
        "const a = Array(1e6).fill(1); for (;;) a.splice(0, 1, 1);",
        "const a = Array.from({ length: 1e6 }, (_, i) => -i); for (;;) a.toSorted();",
        "const s = 'a'.repeat(4e6); for (;;) s.indexOf('b');",
        "const s = 'a'.repeat(4e6); for (;;) s.includes('ab');",
        "const u = new Uint8Array(4e6); for (;;) u.fill(1);",
        "const u = new Uint8Array(4e6); for (;;) u.indexOf(1);",
        "const u = new Uint8Array(4e6); for (;;) u.slice();",
        "const u = new Uint8Array(1e6); for (;;) u.with(0, 1);",
        "const a = Array(1e6).fill(1); for (;;) { a.shift(); a.unshift(1); }",
        "const a = Array(1e6).fill(1); for (;;) [...a];",
        "const a = Array(1e6).fill(1); for (;;) Math.max.apply(null, a);",
        "const a = Array(1e6).fill(1); for (;;) a.join('');",
        "const a = Array(1e6).fill(1); for (;;) a.fill(2);",
        "const a = Array(1e6).fill(1); for (;;) a.copyWithin(1, 0);",
        "const a = Array(1e6).fill(1); for (;;) a.with(0, 1);",
        "const a = Array(1e6).fill(1); for (;;) Array.from(a);",
        "const s = 'a'.repeat(4e6); for (;;) s.slice(1);",
        "const s = 'a'.repeat(4e6); for (;;) s.replace('b', '');",
        "const s = 'a'.repeat(4e6); for (;;) s.toUpperCase();",
        "const s = 'a'.repeat(4e6); for (;;) s.toLowerCase();",
        "const s = ' '.repeat(4e6); for (;;) s.trim();",
        "const s = 'a'.repeat(4e6) + '\\ud800'; for (;;) s.toWellFormed();",
        "const s = '1'.repeat(4e6); for (;;) parseInt(s);",
        "const s = 'a'.repeat(4e6); for (;;) s.localeCompare('b');",
        "const s = 'a'.repeat(4e6); for (;;) s.repeat(2);",
        "const b = 3n ** 100000n; for (;;) b * b;",
        "const b = 3n ** 100000n, c = 7n ** 20000n; for (;;) b / c;",
        "const b = 3n ** 100000n; for (;;) String(b);",
        "for (;;) 3n ** 200000n;",
        "const s = '7'.repeat(1e5); for (;;) BigInt(s);",
    ] {
        let (error, _, _) = run_under(source, 1_000_000);
        let error = error.unwrap_or_default();
        // The hardened profile bounds a single loop as well, and sooner.
        let stopped = error.contains("instruction budget")
            || cfg!(feature = "safe-sandbox") && error.contains("iteration limit exceeded");
        assert!(stopped, "{error:?} from {source}");
    }
}

/// A builtin costs the same steps from compiled code as from the interpreter,
/// whichever of its paths each takes.
#[cfg(feature = "jit")]
#[test]
fn bulk_work_costs_the_same_with_the_jit() {
    for op in [
        "n += a.slice().length",
        "n += a.concat(a).length",
        "n += [...a, ...a].length",
        "const q = []; q.push(...a); n += q.length",
        "n += rest(...a).length",
        "n += rest.apply(null, a).length",
        "n += listed(...a)",
        "n += new Held(...a).r.length",
        "n += held.m(...a).length",
        "n += Math.max(...a)",
        "n += [a, a].flat().length",
        "n += Math.max.apply(null, a)",
        "a.reverse()",
        "a.fill(i)",
        "n += a.indexOf(-1)",
        "a.push(a.shift())",
        "a.unshift(a.pop())",
        "a.splice(1, 1, i)",
        "n += a.join().length",
        "n += a.with(1, 2).length",
        "n += Array.from(a).length",
        "n += s.indexOf('zz')",
        "n += s.slice(1).length",
        "n += s.substr(2).length",
        "n += s.toUpperCase().length",
        "n += s.toLowerCase().length",
        "n += s.trim().length",
        "n += w.toLowerCase().length",
        "n += w.toUpperCase().length",
        "n += s.trim().length + s.padEnd(210000).length + s.toWellFormed().length",
        "n += parseInt(s, 36) > 0 ? 1 : 0",
        "n += s.replaceAll('h', 'y').length",
        "n += s.split('h').length",
        "n += JSON.parse(JSON.stringify(a)).length",
        "n += u.indexOf(9)",
        "u.fill(i)",
        "n += u.slice().length",
        "const [x, ...r] = a; n += r.length",
        "n += Array.from(s).length",
        "n += Number(b * b % 1000n)",
        "n += String(b).length",
        "n += Number(b / c & 7n)",
    ] {
        let source = format!(
            "const a = Array.from({{ length: 20000 }}, (_, i) => i); const s = 'abcdefgh'.repeat(25000);\n\
             const u = new Uint8Array(100000), b = 3n ** 50000n, c = 7n ** 9000n, w = '\\xe9B'.repeat(40000); let n = 0;\n\
             const rest = (...r) => r; function listed() {{ return arguments.length + arguments[5]; }}\n\
             class Held {{ constructor(...r) {{ this.r = r; }} m(...r) {{ return r; }} }} const held = new Held();\n\
             function f(i) {{ {op}; }}\n\
             for (let i = 0; i < 100; i++) f(i);\n\
             console.log(n, a.length);"
        );
        let run = |jit: bool| {
            let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
            let mut state = compile_script(&source).expect("compiles");
            state.set_limits(4_000_000_000, None);
            if jit {
                state.enable_vm_jit();
            }
            state.run_init().expect("runs");
            (state.take_output(), state.steps_used())
        };
        assert_eq!(run(true), run(false), "{op}");
    }
}

/// `substr` copied its whole receiver for every piece: 4,000 pieces of a
/// megabyte asked for 4 GB.
#[test]
fn substr_takes_only_its_piece() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = compile_script(
        "const s = 'abcdefgh'.repeat(1 << 17); let n = 0;\n\
         for (let i = 0; i < 4000; i++) n += s.substr(i * 8 + 1, 3) === 'bcd' ? 1 : 0;\n\
         console.log(n);",
    )
    .expect("compiles");
    let start = TOTAL.load(Ordering::Relaxed);
    state.run_init().expect("runs");
    let total = TOTAL.load(Ordering::Relaxed) - start;
    assert_eq!(state.take_output(), ["4000"]);
    assert!(total < 256 << 20, "{} MB for 4,000 pieces", total >> 20);
}

/// A Python text replaced with a longer one is measured before it is built,
/// with no ceiling set either: past the longest string it is a MemoryError.
#[cfg(feature = "python")]
#[test]
fn python_replace_measures_its_result_first() {
    use zipp_vm::frontend::{compile_source, Frontend, PythonMode};
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let source = "\
try:
    ('a' * 10**5).replace('a', 'b' * 10**5)
except MemoryError:
    print('MemoryError')
try:
    ('ab' * 10**5).replace('ab', 'c' * 10**5, 10**5 - 1)
except MemoryError:
    print('MemoryError')
print(len(('a' * 10**5).replace('a', 'bcd')))
print(len(('a' * 10**5).replace('a', 'b' * 10**5, 3)))
print(('xay' * 30000).replace('a', '--') == 'x--y' * 30000)
print(len(('x' * 10**5).replace('a', 'b' * 10**5)))
";
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let mut state = compile_source(source, Frontend::Python { mode: PythonMode::Module })
                .expect("compiles")
                .into_state();
            let start = HELD.load(Ordering::Relaxed);
            MOST.store(start, Ordering::Relaxed);
            state.run_init().expect("runs");
            let most = MOST.load(Ordering::Relaxed) - start;
            assert_eq!(state.take_output(), ["MemoryError", "MemoryError", "300000", "399997", "True", "100000"]);
            assert!(most < 768 << 20, "{} MB held", most >> 20);
        })
        .expect("spawn")
        .join()
        .expect("the program ran");
}

/// The same of PHP's `str_replace`: a result longer than a string may be is an
/// error, not the machine's memory.
#[cfg(feature = "php")]
#[test]
fn php_str_replace_stops_at_the_longest_string() {
    use zipp_vm::frontend::{compile_php_program, PhpProgramConfig};
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let run = |source: &str| {
        let mut compiled = compile_php_program(
            source,
            PhpProgramConfig {
                file: "test.php".to_owned(),
                base_dir: ".".to_owned(),
                allow_native_fs: false,
                stream_stdout: false,
                ..Default::default()
            },
        )
        .expect("compiles");
        let start = HELD.load(Ordering::Relaxed);
        MOST.store(start, Ordering::Relaxed);
        let result = compiled.state_mut().run_init();
        let most = MOST.load(Ordering::Relaxed) - start;
        assert!(most < 768 << 20, "{} MB held by {source}", most >> 20);
        (result, String::from_utf8(compiled.state_mut().take_php_output()).expect("UTF-8"))
    };
    for source in [
        "<?php $x = str_replace('a', str_repeat('b', 100000), str_repeat('a', 100000)); echo strlen($x);",
        "<?php $x = str_replace(['a', 'b'], [str_repeat('b', 1000), str_repeat('c', 100000)], str_repeat('a', 10000)); echo strlen($x);",
    ] {
        let (result, output) = run(source);
        assert!(result.is_err(), "{output:?} from {source}");
    }
    let (result, output) = run(
        "<?php echo strlen(str_replace('a', 'bcd', str_repeat('a', 100000))), ' ',\n\
         strlen(str_replace('a', str_repeat('b', 100000), 'xaxaxa')), ' ',\n\
         str_replace(['x', 'yy'], ['yy', 'z'], 'axbxc');",
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(output, "300000 300003 azbzc");
}
