//! End-to-end integration tests for the upstream direct-bytecode embedding API:
//! - `zipp_vm::bytecode_ir` re-export of `zipp-bytecode`
//! - `zipp_vm::embed::validate_program` & `ScriptState::from_validated_program`
//! - `ScriptState::from_zbc_bytes` & `zipp_vm::zbc` (when codec is enabled)
//! - Hardened `safe-sandbox` / `instrument` step & heap metering over direct bytecode
//! - Zero-false-positive validation across real JS programs compiled by `zipp-vm`

use zipp_vm::bytecode_ir::bytecode::{placeholder, Instr, Program, StaticKeyPlan, UpvalSource};
use zipp_vm::bytecode_ir::value::Value;
use zipp_vm::bytecode_ir::STRING_CONST_BIT;
use zipp_vm::embed::{validate_program, HostValue, JsValue, ScriptState};

fn empty_program(functions: Vec<zipp_vm::bytecode_ir::bytecode::FuncProto>) -> Program {
    Program {
        functions: functions.into(),
        global_count: 0,
        classes: Vec::new(),
        global_names: Vec::new(),
        hoisted_globals: Vec::new(),
        decl_globals: Vec::new(),
        lexical_globals: Vec::new(),
        const_globals: Vec::new(),
        eval_dynamic_names: Vec::new(),
        module_exports: Vec::new(),
        module_reexports: Vec::new(),
        module_star_reexports: Vec::new(),
        module_ns_reexports: Vec::new(),
        module_imports: Vec::new(),
        module_decl_globals: Vec::new(),
        python_natives: false,
        python_lazy: None,
        php_natives: false,
        php_ctx: None,
        rust_natives: false,
        rust_ctx: None,
    }
}

/// Build a hand-crafted `Program` equivalent to:
/// ```js
/// function add(a, b) { return a + b; }
/// function makeCounter(start) {
///     let x = start;
///     return function () { x = x + 1; return x; };
/// }
/// function makeRecord(a, b) { return { sum: a + b, label: "ok" }; }
/// "booted"
/// ```
fn sample_direct_program() -> Program {
    // fn 0: top-level script body returning `"booted"`.
    let mut entry = placeholder("<script>");
    entry.reg_count = 2;
    entry.string_constants.push("booted".into());
    entry.constants.push(Value::heap(STRING_CONST_BIT | 0));
    entry.code = vec![
        Instr::LoadConst { dst: 1, idx: 0 },
        Instr::Return { src: 1 },
    ];

    // fn 1: `function add(a, b) { return a + b; }` bound to global slot 0.
    let mut add = placeholder("add");
    add.reg_count = 4;
    add.param_count = 2;
    add.length = 2;
    add.name_global = Some(0);
    add.code = vec![
        Instr::Add { dst: 3, a: 1, b: 2 },
        Instr::Return { src: 3 },
    ];

    // fn 2: `function makeCounter(start)` bound to global slot 1.
    let mut make_counter = placeholder("makeCounter");
    make_counter.reg_count = 3;
    make_counter.param_count = 1;
    make_counter.length = 1;
    make_counter.name_global = Some(1);
    make_counter.code = vec![
        Instr::MakeCell { reg: 1 },
        Instr::MakeClosure { dst: 2, func_id: 3 },
        Instr::Return { src: 2 },
    ];

    // fn 3: closure `() => { x = x + 1; return x; }` capturing parent reg 1.
    let mut counter_body = placeholder("inc");
    counter_body.reg_count = 3;
    counter_body.upvalues = vec![UpvalSource::ParentLocal(1)];
    counter_body.code = vec![
        Instr::UpvalGet { dst: 1, idx: 0 },
        Instr::AddInt {
            dst: 2,
            a: 1,
            imm: 1,
            upd: false,
        },
        Instr::UpvalSet { idx: 0, src: 2 },
        Instr::Return { src: 2 },
    ];

    // fn 4: `function makeRecord(a, b) { return { sum: a + b, label: "ok" }; }` bound to global slot 2.
    let mut make_record = placeholder("makeRecord");
    make_record.reg_count = 6;
    make_record.param_count = 2;
    make_record.length = 2;
    make_record.name_global = Some(2);
    make_record.string_constants.push("ok".into());
    make_record.constants.push(Value::heap(STRING_CONST_BIT | 0));
    make_record
        .static_key_plans
        .push(StaticKeyPlan::new(vec!["sum".into(), "label".into()]));
    make_record.code = vec![
        Instr::Add { dst: 3, a: 1, b: 2 },
        Instr::LoadConst { dst: 4, idx: 0 },
        Instr::FinalizeObject {
            dst: 5,
            plan: 0,
            val_base: 3,
            count: 2,
        },
        Instr::Return { src: 5 },
    ];

    let mut prog = empty_program(vec![entry, add, make_counter, counter_body, make_record]);
    prog.global_count = 3;
    prog.global_names = vec!["add".into(), "makeCounter".into(), "makeRecord".into()];
    prog.decl_globals = vec![0, 1, 2];
    prog
}

#[test]
fn direct_program_runs_init_call_global_and_call_slot_with_structured_host_values() {
    let prog = sample_direct_program();
    let mut state = ScriptState::from_validated_program(prog).expect("sample program validates");

    let boot = state.run_init().expect("run_init succeeds");
    assert_eq!(boot, JsValue::String("booted".into()));

    let sum = state
        .call_global("add", &[JsValue::Number(19.0), JsValue::Number(23.0)])
        .expect("call_global add succeeds");
    assert_eq!(sum, JsValue::Number(42.0));

    // Structured HostValue return without console.log parsing!
    let rec = state
        .call_slot(2, &[HostValue::Number(10.0), HostValue::Number(32.0)])
        .expect("call_slot makeRecord succeeds");
    match rec {
        HostValue::Object(entries) => {
            assert_eq!(
                entries,
                vec![
                    ("sum".to_string(), HostValue::Number(42.0)),
                    ("label".to_string(), HostValue::String("ok".into())),
                ]
            );
        }
        other => panic!("expected HostValue::Object, got {other:?}"),
    }

    // Exercise closure upvalues across re-entrant calls.
    let v = state
        .eval_in_context("const c = makeCounter(10); [c(), c(), c()].join(',')")
        .expect("closure counter runs");
    assert_eq!(v, JsValue::String("11,12,13".into()));
}

#[test]
fn rejects_malformed_programs_without_panicking() {
    // 1. Empty function table.
    assert!(ScriptState::from_validated_program(empty_program(vec![])).is_err());

    // 2. Out-of-bounds jump target.
    let mut bad_jump = placeholder("<script>");
    bad_jump.reg_count = 1;
    bad_jump.code = vec![Instr::Jump { target: 99 }];
    assert!(ScriptState::from_validated_program(empty_program(vec![bad_jump])).is_err());

    // 3. Out-of-bounds register index.
    let mut bad_reg = placeholder("<script>");
    bad_reg.reg_count = 1;
    bad_reg.code = vec![
        Instr::LoadInt { dst: 5, val: 1 },
        Instr::ReturnUndefined,
    ];
    assert!(ScriptState::from_validated_program(empty_program(vec![bad_reg])).is_err());

    // 4. Forged raw heap constant (missing STRING_CONST_BIT).
    let mut forged_heap = placeholder("<script>");
    forged_heap.reg_count = 2;
    forged_heap.constants.push(Value::heap(0));
    forged_heap.code = vec![
        Instr::LoadConst { dst: 1, idx: 0 },
        Instr::Return { src: 1 },
    ];
    assert!(ScriptState::from_validated_program(empty_program(vec![forged_heap])).is_err());

    // 5. Internal-only superinstruction rejected.
    let mut internal_op = placeholder("<script>");
    internal_op.reg_count = 1;
    internal_op.code = vec![Instr::LazyCompile];
    assert!(ScriptState::from_validated_program(empty_program(vec![internal_op])).is_err());

    // 6. Runtime defensive guard: structurally valid bytecode that feeds a
    //    forged jump target into `EndFinally` must fail cleanly with Err, not panic.
    let mut bad_finally = placeholder("<script>");
    bad_finally.reg_count = 3;
    bad_finally.code = vec![
        Instr::LoadInt { dst: 1, val: 3 },      // completion kind = jump
        Instr::LoadInt { dst: 2, val: 99_999 }, // out-of-bounds jump ip
        Instr::EndFinally {
            kind_reg: 1,
            val_reg: 2,
        },
        Instr::ReturnUndefined,
    ];
    let mut state = ScriptState::from_validated_program(empty_program(vec![bad_finally]))
        .expect("structurally valid bytecode boots");
    let err = state
        .run_init()
        .expect_err("forged EndFinally target must throw InternalError, never panic");
    assert!(err.contains("InternalError"), "unexpected error: {err}");

    // 7. Runtime defensive guard: LoadSpill on a non-heap integer must fail cleanly.
    let mut bad_spill = placeholder("<script>");
    bad_spill.reg_count = 2;
    bad_spill.code = vec![
        Instr::LoadInt { dst: 1, val: 123 },
        Instr::LoadSpill {
            dst: 1,
            vec: 1,
            idx: 0,
        },
        Instr::ReturnUndefined,
    ];
    let mut state = ScriptState::from_validated_program(empty_program(vec![bad_spill]))
        .expect("structurally valid spill bytecode boots");
    let err = state
        .run_init()
        .expect_err("LoadSpill on non-array must throw InternalError, never panic");
    assert!(err.contains("InternalError"), "unexpected error: {err}");
}

#[cfg(feature = "safe-sandbox")]
#[test]
fn safe_sandbox_rejects_non_cell_register_without_panicking() {
    let mut bad_cell = placeholder("<script>");
    bad_cell.reg_count = 2;
    bad_cell.code = vec![
        Instr::LoadInt { dst: 1, val: 777 },
        Instr::CellGet { dst: 1, cell: 1 },
        Instr::Return { src: 1 },
    ];
    let mut state = ScriptState::from_validated_program(empty_program(vec![bad_cell]))
        .expect("structurally valid cell bytecode boots");
    let err = state
        .run_init()
        .expect_err("CellGet on integer in safe-sandbox must throw InternalError");
    assert!(err.contains("InternalError"), "unexpected error: {err}");
}

#[cfg(feature = "instrument")]
#[test]
fn direct_program_honors_step_and_heap_limits() {
    // Tight infinite loop in direct bytecode must terminate under step budget.
    let mut inf_loop = placeholder("<script>");
    inf_loop.reg_count = 1;
    inf_loop.code = vec![Instr::Jump { target: 0 }];
    let mut state =
        ScriptState::from_validated_program(empty_program(vec![inf_loop])).expect("valid loop");
    state.set_limits(250, None);
    let err = state
        .run_init()
        .expect_err("infinite direct-bytecode loop must hit step limit");
    assert!(
        err.to_lowercase().contains("step") || err.to_lowercase().contains("limit") || err.to_lowercase().contains("budget"),
        "expected step limit error, got: {err}"
    );

    // Unbounded string doubling loop must hit heap limit.
    let mut alloc_loop = placeholder("<script>");
    alloc_loop.reg_count = 2;
    alloc_loop.string_constants.push("0123456789abcdef".into());
    alloc_loop.constants.push(Value::heap(STRING_CONST_BIT | 0));
    alloc_loop.code = vec![
        Instr::LoadConst { dst: 1, idx: 0 },
        Instr::Add {
            dst: 1,
            a: 1,
            b: 1,
        },
        Instr::Jump { target: 1 },
    ];
    let mut state =
        ScriptState::from_validated_program(empty_program(vec![alloc_loop])).expect("valid alloc");
    state.set_limits(100_000, None);
    state.set_heap_limit(512 * 1024);
    let err = state
        .run_init()
        .expect_err("unbounded direct-bytecode allocation must hit heap limit");
    assert!(!err.is_empty());
}

#[cfg(any(feature = "zbc-codec", not(any(target_arch = "wasm32", feature = "wasm-lite"))))]
#[test]
fn zbc_roundtrip_and_validation_gate() {
    // 1. Hand-crafted Program -> ZBC bytes -> ScriptState::from_zbc_bytes -> call_global.
    let prog = sample_direct_program();
    let bytes = zipp_vm::bytecode_ir::codec::encode(&prog, None).expect("encode succeeds");
    let mut state = ScriptState::from_zbc_bytes(&bytes).expect("decode + validate succeeds");
    assert_eq!(state.run_init().unwrap(), JsValue::String("booted".into()));
    assert_eq!(
        state
            .call_global("add", &[JsValue::Number(7.0), JsValue::Number(35.0)])
            .unwrap(),
        JsValue::Number(42.0)
    );

    // 2. Corrupted/invalid Program encoded as valid ZBC wire bytes must be rejected by validator.
    let mut bad = placeholder("<script>");
    bad.reg_count = 1;
    bad.code = vec![Instr::Jump { target: 42 }];
    let bad_bytes = zipp_vm::bytecode_ir::codec::encode(&empty_program(vec![bad]), None)
        .expect("wire encode succeeds");
    assert!(ScriptState::from_zbc_bytes(&bad_bytes).is_err());
    assert!(zipp_vm::zbc::run_zbc_bytes(&bad_bytes).is_err());

    // 3. JS source -> zbc::encode_js_source -> ScriptState::from_zbc_bytes -> run_init.
    let js_zbc = zipp_vm::zbc::encode_js_source(
        "function greet(who) { return 'hi ' + who; } console.log(greet('zipp'));",
        false,
    )
    .expect("encode_js_source succeeds");
    let out = zipp_vm::zbc::run_zbc_bytes(&js_zbc).expect("run_zbc_bytes succeeds");
    assert_eq!(out, vec!["hi zipp".to_string()]);
}

/// Zero-false-positive verification: every real JS construct emitted by
/// `zipp-vm`'s own compiler must pass `validate_program` cleanly.
#[cfg(any(feature = "zbc-codec", not(any(target_arch = "wasm32", feature = "wasm-lite"))))]
#[test]
fn validator_accepts_diverse_js_compiler_corpus() {
    let corpus: &[(&str, bool)] = &[
        ("", false),
        ("let s = 0; for (let i = 0; i < 10; i++) s += Math.abs(i - 5); s;", false),
        (
            r#"
            const obj = { a: 1, b: 2, c: 3, d: 4 };
            const { a, ...rest } = obj;
            const k = "b";
            const { [k]: bv, ...restDyn } = obj;
            const [x, , ...tail] = [1, 2, 3, 4];
            "#,
            false,
        ),
        (
            r#"
            function outer(a) {
                let b = a + 1;
                const c = a + 2;
                return () => {
                    b += c;
                    return () => b;
                };
            }
            outer(5)()();
            "#,
            false,
        ),
        (
            r#"
            class Base {
                #secret = 10;
                static count = 0;
                static { this.count = 1; }
                constructor(v) { this.v = v; }
                get secret() { return this.#secret; }
                ["comp" + 1]() { return this.v; }
                greet() { return "base:" + this.v; }
            }
            class Derived extends Base {
                x = 42;
                constructor(v) { super(v); }
                greet() { return super.greet() + ":" + this.x; }
            }
            new Derived(7).greet();
            "#,
            false,
        ),
        (
            r#"
            function tryLoop() {
                let acc = 0;
                for (let i = 0; i < 5; i++) {
                    try {
                        if (i === 2) continue;
                        if (i === 4) break;
                        if (i === 1) throw new TypeError("boom");
                        acc += i;
                    } catch (e) {
                        acc += 10;
                    } finally {
                        acc += 1;
                    }
                }
                return acc;
            }
            tryLoop();
            "#,
            false,
        ),
        (
            r#"
            function sw(x, s) {
                let r = 0;
                switch (x) {
                    case 0: r += 1; break;
                    case 1: r += 2; break;
                    case 2: r += 3; break;
                    case 3: r += 4; break;
                    case 4: r += 5; break;
                    default: r += 9;
                }
                switch (s) {
                    case "alpha": r += 10; break;
                    case "beta": r += 20; break;
                    case "gamma": r += 30; break;
                    case "delta": r += 40; break;
                    default: r += 50;
                }
                return r;
            }
            sw(2, "gamma");
            "#,
            false,
        ),
        (
            r#"
            function* inner() { yield 1; yield 2; }
            function* gen() { yield* inner(); yield 3; }
            async function* agen() { yield await Promise.resolve(4); }
            async function run() {
                let total = 0;
                for (const v of gen()) total += v;
                for await (const v of agen()) total += v;
                return total;
            }
            run();
            "#,
            false,
        ),
        (
            r#"
            function misc(a, ...rest) {
                const big = 12345678901234567890123456789012345678901234567890n + 1n;
                const reOk = /^foo\d+$/.test("foo42");
                const tag = (s, ...v) => s.raw[0] + v[0];
                const t = tag`x\n${a}`;
                const o = { m() { return super.toString(); } };
                with ({ z: 9 }) { var w = z; }
                let ev = 0;
                try { ev = eval("a + 1"); } catch (e) { ev = eval("1"); }
                return [big.toString(), reOk, t, o.m(), w, ev, rest.length, arguments.length];
            }
            misc(1, 2, 3);
            "#,
            false,
        ),
        (
            r#"
            function dec(val, ctx) { return val; }
            @dec
            class Decorated {
                @dec x = 1;
                @dec m() { return this.x; }
                @dec accessor y = 2;
                @dec ["k" + 1]() { return 3; }
            }
            new Decorated().m();
            "#,
            false,
        ),
        (
            r#"
            {
                using d = { [Symbol.dispose]() {} };
            }
            async function f() {
                await using a = { async [Symbol.asyncDispose]() {} };
            }
            f();
            "#,
            false,
        ),
        ("export const answer = 42; export default function() { return answer; }", true),
    ];

    for (idx, &(src, is_module)) in corpus.iter().enumerate() {
        let zbc = zipp_vm::zbc::encode_js_source(src, is_module)
            .unwrap_or_else(|e| panic!("corpus[{idx}] failed to compile/encode: {e}"));
        let prog = zipp_vm::bytecode_ir::codec::decode(&zbc, None)
            .unwrap_or_else(|e| panic!("corpus[{idx}] failed to decode: {e}"));
        validate_program(&prog)
            .unwrap_or_else(|e| panic!("corpus[{idx}] false-positive validation error: {e}"));
        if !is_module {
            let mut st = ScriptState::from_validated_program(prog)
                .unwrap_or_else(|e| panic!("corpus[{idx}] from_validated_program failed: {e}"));
            st.run_init()
                .unwrap_or_else(|e| panic!("corpus[{idx}] run_init failed: {e}"));
        }
    }
}
