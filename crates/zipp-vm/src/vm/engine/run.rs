// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;

env_off_switch! {
    /// `ZIPP_NO_CALLVALUE_FLAT=1` restores the sequential exotic-receiver cascade
    /// `call_value` walked in full before reaching the plain-function tail. See
    /// the comment at `call_value`'s fast-path match for why hoisting the
    /// Func/Closure test is sound; this exists purely so the change is A/B-able
    /// and bisectable on one binary.
    #[inline]
    fn callvalue_flat_enabled() = "ZIPP_NO_CALLVALUE_FLAT"
}

env_off_switch! {
    /// `ZIPP_NO_JOB_INT_WINDOW=1` makes `call_compiled_windowed` decline whenever
    /// the frame stack is empty, as it did for every body: a promise reaction's
    /// int-tier callback then takes a frame of its own again. The two sides of a
    /// one-binary A/B.
    #[cfg(jit_native)]
    #[inline]
    fn job_int_window_enabled() = "ZIPP_NO_JOB_INT_WINDOW"
}

/// What `Vm::call_compiled_windowed_raw` did (its report's first half).
#[cfg(jit_native)]
const WINDOWED_NOT_RUN: u32 = 0;
#[cfg(jit_native)]
const WINDOWED_DONE: u32 = 1;
#[cfg(jit_native)]
const WINDOWED_THREW: u32 = 2;
#[cfg(jit_native)]
pub(crate) const WINDOWED_BAILED: u32 = 3;

/// Result of a frame-free derived constructor run (`Vm::call_derived_ctor_windowed`).
#[cfg(jit_native)]
pub(crate) struct DerivedCtorOut {
    pub(crate) ret: Value,
    pub(crate) super_done: bool,
    pub(crate) super_this: Value,
}

/// Number of `u64` words in `Vm::global_own_bits` (4,096 inline global slots = 512 bytes).
pub(crate) const GLOBAL_OWN_INLINE_WORDS: usize = 64;
const GLOBAL_OWN_INLINE_BITS: usize = GLOBAL_OWN_INLINE_WORDS * 64;

/// Target reached by walking plain ctor-less derived subclasses
/// (`Vm::resolve_ctor_chain_target`).
pub(crate) enum CtorChainTarget {
    ExplicitDerived { class_val: Value, ctor: u32 },
    ExplicitBase { class_val: Value, ctor: u32 },
    EmptyBase,
}

#[cfg(jit_native)]
pub(crate) const DERIVED_CTOR_CHAIN_SLOTS: usize = 256;

#[cfg(jit_native)]
pub(crate) const CTOR_CHAIN_PRIV: u8 = 1 << 0;
#[cfg(jit_native)]
pub(crate) const CTOR_CHAIN_THUNK: u8 = 1 << 1;
#[cfg(jit_native)]
pub(crate) const CTOR_CHAIN_NEW_CLASS_OK: u8 = 1 << 2;
/// `DerivedCtorChainEntry::kind` of a plain constructor function: `target_val`
/// is the function's `prototype`, which the instance gets as its own, and
/// `start_ver` the version that replacing it bumps. Only `<stub:new_class>`
/// reads it; to a class's chain it is no entry.
#[cfg(jit_native)]
pub(crate) const CTOR_CHAIN_PLAIN: u8 = 4;

/// Cached O(1) entry for `Vm::resolve_ctor_chain_cached`: avoids re-walking
/// deep ctor-less subclass chains (`HTMLDivElement -> HTMLElement -> Element
/// -> Node`) and re-running `class_body_fn`/`ic_plain_fn` on every `new`/`super`.
/// 64-byte `#[repr(C)]` layout so `<stub:new_class>` can probe it directly in
/// native code (1 shift + 1 cacheline load).
#[cfg(jit_native)]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct DerivedCtorChainEntry {
    pub(crate) start_ci: u32,
    pub(crate) start_ver: u32,
    pub(crate) chain_epoch: u32,
    pub(crate) ctor_fid: u32,
    pub(crate) closure: u32,
    pub(crate) cached_jit_epoch: u32,
    pub(crate) cached_global_epoch: u32,
    /// `0` = EmptyBase, `1` = ExplicitBase, `2` = ExplicitDerived, `3` = ArraySub,
    /// `4` = a plain function (`CTOR_CHAIN_PLAIN`).
    pub(crate) kind: u8,
    /// Cached `ctor_derived_ff(ctor_fid)` result (`0` = uncached, `1`/`2`/`3`).
    pub(crate) derived_ff_mode: u8,
    /// Ready-object slab class (`0..VAL_SLAB_CLASS_COUNT`), or `u8::MAX`.
    pub(crate) slab_class: u8,
    /// Bitmask: `CTOR_CHAIN_PRIV`, `CTOR_CHAIN_THUNK`, `CTOR_CHAIN_NEW_CLASS_OK`.
    pub(crate) flags: u8,
    pub(crate) target_val: Value,
    pub(crate) ctor_fn: Value,
    /// Precomputed `ObjMap::class` raw word for `Some(start_ci)` (`crate::heap::class_words`).
    pub(crate) class_word: u64,
    /// Cached native entry pointer for `ctor_fid` (`0` = uncached), guarded by
    /// `cached_jit_epoch == self.jit.state_epoch()` and
    /// `cached_global_epoch == self.global_route_epoch`.
    pub(crate) cached_entry: usize,
}

#[cfg(jit_native)]
impl DerivedCtorChainEntry {
    pub(crate) const EMPTY: Self = Self {
        start_ci: u32::MAX,
        start_ver: 0,
        chain_epoch: 0,
        ctor_fid: 0,
        closure: u32::MAX,
        cached_jit_epoch: 0,
        cached_global_epoch: 0,
        kind: 0,
        derived_ff_mode: 0,
        slab_class: u8::MAX,
        flags: 0,
        target_val: Value::UNDEFINED,
        ctor_fn: Value::UNDEFINED,
        class_word: 0,
        cached_entry: 0,
    };

    #[inline(always)]
    pub(crate) fn has_private_names(self) -> bool {
        (self.flags & CTOR_CHAIN_PRIV) != 0
    }

    #[inline(always)]
    pub(crate) fn has_field_thunk(self) -> bool {
        (self.flags & CTOR_CHAIN_THUNK) != 0
    }
}

#[cfg(all(test, jit_native))]
mod tier_a_module_pin_tests {
    use super::*;

    const CHILD_ENV: &str = "ZIPP_TIER_A_MODULE_PIN_CHILD";
    const MARKER: &str = "[tier-a-module-pin] direct=2176 entry=2176";
    const MODULE_SRC: &str = r#"
function rec(n) {
  if (n < 2) return n;
  return rec(n - 1) + rec(n - 2);
}
let sum = 0;
for (let i = 0; i < 64; i++) sum = (sum + rec(9)) | 0;
console.log("module-rec:" + sum);
"#;

    fn direct_module() -> usize {
        let ast = crate::front::parse_module(MODULE_SRC).expect("direct module parses");
        let program =
            crate::compile::compile_main_module(&ast, MODULE_SRC).expect("direct module compiles");
        let mut vm = Vm::new(&program);
        vm.run_module().expect("direct module runs");
        assert_eq!(vm.output, ["module-rec:2176"]);
        vm.reg_capacity
    }

    fn fresh_module_entry() -> usize {
        let dir =
            std::env::temp_dir().join(format!("zipp-tier-a-module-pin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create module-pin temp dir");
        let path = dir.join("entry.mjs");
        let read = crate::vm::ModuleText {
            text: crate::lang::dialect::JsText::plain(MODULE_SRC.to_string()),
            module: Some(crate::front::parse_module(MODULE_SRC).expect("module entry parses")),
        };

        let host_ast = crate::front::parse_script("").expect("empty host parses");
        let host =
            crate::compile::compile_main_program(&host_ast, "").expect("empty host compiles");
        let mut vm = Vm::new(&host);
        vm.set_module_base_dir(Some(dir.clone()));
        let result = vm.run_module_entry(&path, read);
        let output = vm.output.clone();
        let capacity = vm.reg_capacity;

        let _ = std::fs::remove_dir(&dir);
        result.expect("fresh module entry runs");
        assert_eq!(output, ["module-rec:2176"]);
        capacity
    }

    #[test]
    fn module_pin_child() {
        if crate::env_var_os(CHILD_ENV).is_none() {
            return;
        }
        let direct_capacity = direct_module();
        let entry_capacity = fresh_module_entry();
        assert!(
            direct_capacity != 0,
            "direct module left registers unpinned"
        );
        assert!(
            entry_capacity != 0,
            "fresh module entry left registers unpinned"
        );
        eprintln!("{MARKER}");
    }

    #[test]
    fn module_entries_pin_before_tier_a_new_ground() {
        if !crate::native_tier_on() {
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "vm::engine::run::tier_a_module_pin_tests::module_pin_child",
                "--exact",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env("ZIPP_JIT_THRESHOLD", "1")
            .env("ZIPP_JITLOG", "1")
            .env_remove("ZIPP_NOJIT")
            .env_remove("ZIPP_NO_MODULE_JIT")
            .output()
            .expect("spawn module-pin child");
        assert!(
            output.status.success(),
            "module-pin child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(MARKER), "missing child marker:\n{stderr}");
        assert!(
            stderr.matches("[jit] Tier A").count() >= 2,
            "both module entries must reach Tier A new-ground recursion:\n{stderr}"
        );
    }

    #[test]
    fn runtime_disabled_jit_does_not_pin_the_interpreter_register_file() {
        let source = "function add(a, b) { return a + b; } console.log(add(20, 22));";
        let ast = crate::front::parse_script(source).expect("script parses");
        let program = crate::compile::compile_main_program(&ast, source).expect("script compiles");
        let mut vm = Vm::new(&program);
        vm.set_jit_enabled(false);
        vm.run().expect("interpreter run succeeds");
        assert_eq!(vm.output, ["42"]);
        assert_eq!(
            vm.reg_capacity, 0,
            "runtime-disabled JIT must leave interpreter register growth unpinned"
        );
    }

    /// A getter compiled before the global route epoch moved, and called only
    /// as a getter afterwards, is proved for the new epoch by the runtime's
    /// entry into it, which must leave its call record saying so: the native
    /// call stub declines a record of another epoch, and nothing else on a
    /// getter's path brought it up to date. (A strict loop that adds to a
    /// global is kept out of the optimizing tier: that inlines the getter.)
    #[test]
    fn a_getter_entered_from_the_runtime_has_its_route_epoch_refreshed() {
        if !crate::native_tier_on() {
            return;
        }
        let source = "'use strict'; var g = 1, other = 1, total;             var V = Symbol('v'); class Attr { constructor(v) { this[V] = v; } get value() { return this[V] + g; } }             class Wide extends Attr { constructor(v) { super(v); this.w = 1; } }             var nodes = []; for (var i = 0; i < 64; i++) nodes.push(i & 1 ? new Attr(i) : new Wide(i));             function sum(n) { total = 0; for (var i = 0; i < n; i++) total += nodes[i & 63].value; return total; }             var first = sum(20000);             Object.defineProperty(globalThis, 'other', { value: 2 });             console.log(first, sum(20000), other);";
        let ast = crate::front::parse_script(source).expect("script parses");
        let program = crate::compile::compile_main_program(&ast, source).expect("script compiles");
        let mut vm = Vm::new(&program);
        vm.jit.opt_worker.work_alone();
        vm.run().expect("script runs");
        assert_eq!(vm.output, ["649488 649488 2"]);
        assert_ne!(vm.global_route_epoch, 0, "defining a property over a global slot moves the epoch");
        let getter = program
            .functions
            .iter()
            .position(|f| f.name == "get value")
            .expect("the getter's function") as u32;
        assert!(vm.jit.get(getter).is_some(), "the getter was compiled");
        assert!(
            vm.jit.cross_route_ok(getter, vm.global_route_epoch),
            "the getter's call record was left at the epoch it was compiled in"
        );
    }
}

/// The largest assembled `new Function` source the compile cache keeps, and
/// how many sources it keeps (see `Vm::do_eval`).
const FN_CTOR_CACHE_MAX_SOURCE: usize = 64 * 1024;
const FN_CTOR_CACHE_MAX_ENTRIES: usize = 4096;

/// Whether an eval program, installed once, can be run again for a repeat of
/// the same eval: everything a run does happens in `declare_eval` and
/// `execute_eval_program`. (Not one with a class in it: the class's private
/// names belong to the installed class definition.)
fn cacheable_eval_program(p: &crate::bytecode::Program) -> bool {
    p.classes.is_empty()
        && p.lexical_globals.is_empty()
        && p.const_globals.is_empty()
        && p.module_decl_globals.is_empty()
        && p.module_imports.is_empty()
        && p.module_exports.is_empty()
}

impl<'p> Vm<'p> {
    /// Run the top-level function (id 0) to completion.
    pub fn run(&mut self) -> Result<Value, Thrown> {
        self.run_with_prelude(None)
    }

    /// Run the program, optionally evaluating `prelude` as a SEPARATE realm
    /// script first — the test262 harness shape, and the reason this is not just
    /// `eval_script` on the other side.
    ///
    /// The program under test stays the MAIN program: its top-level `var`s
    /// initialize real global slots, its direct/indirect `eval` sees a genuine
    /// script context, and `this` at top level is the global object. Putting the
    /// TEST through the eval-script path instead looks equivalent and is not —
    /// script GlobalDeclarationInstantiation parks eval-script `var`s on the
    /// global object with the slot left UNINITIALIZED, which is observably
    /// different for global-code, identifier-resolution and direct-eval tests
    /// (~250 test262 executions disagree, four of them by crashing).
    ///
    /// So the HARNESS takes the eval-script path: it only has to publish helper
    /// functions into the realm, which that path does correctly. It runs after
    /// `setup_globals` but BEFORE `hoist_functions`, matching real
    /// script-after-script ordering — each harness file is its own complete
    /// script, and the test's own GDI runs last, so a same-named declaration in
    /// the test wins.
    pub fn run_with_prelude(&mut self, prelude: Option<&str>) -> Result<Value, Thrown> {
        // Inject the built-in global objects (Object/Array/Function + their
        // prototypes) into their reserved slots BEFORE hoisting, so a user
        // declaration of the same name shadows the builtin.
        self.setup_globals();
        #[cfg(feature = "plugin-host")]
        if !self.plugin_natives.is_empty() {
            self.bind_registered_plugin_natives();
        }
        let has_prelude = prelude.is_some();
        // Node's globals, for a program the command runs from a file (a
        // harness run never has them).
        #[cfg(feature = "node")]
        if !has_prelude {
            self.install_node_runtime(true)?;
        }
        if has_prelude {
            // Pin only the intrinsic boot graph before running a separate
            // harness Script. Harness-created values remain ordinary traced
            // objects, so dead WeakRef targets can be reclaimed at the job
            // boundary below instead of being trapped beneath the GC floor.
            self.set_gc_floor();
        }
        if let Some(src) = prelude {
            self.eval_prelude_mode = true;
            let r = self.eval_script_with(src, false);
            self.eval_prelude_mode = false;
            // Harness and test are distinct Script jobs. Release WeakRef's
            // AddToKeptObjects set at the boundary, while preserving the
            // existing contract that queued jobs drain only after the test.
            self.finish_weak_job();
            r?;
        }
        // Materialise function objects for every top-level function into the
        // globals that the compiler reserved for them. The compiler records,
        // per function, the global slot its name binds to (or u32::MAX if it is
        // an anonymous/nested function not hoisted to a global).
        self.hoist_functions();

        let top = self.func(0);
        let base = 0usize;
        let top_regs = top.reg_count as usize;
        if self.regs_would_overflow(top_regs) {
            return Err(Thrown::from_static("RangeError: script exceeded its memory budget"));
        }
        self.regs.resize(top_regs, Value::UNDEFINED);
        self.bump_regs_hw(top_regs);
        // A Script's top-level `this` is the global object (a Module's would be
        // undefined). Reg 0 is `this`; seed it with globalThis so sloppy code like
        // `this.x = 1` at the top level targets the global object.
        if self.global_this != 0 {
            self.regs[base] = Value::heap(self.global_this);
        }
        // Reserve register-file capacity up front so JIT self-recursion can
        // append callee windows without reallocating `self.regs` (which would
        // dangle the native code's window pointer). Must happen while regs holds
        // only the top frame so the reservation math is relative to a known base.
        #[cfg(jit_native)]
        self.reserve_jit_regs();
        self.frames.push(Frame {
            super_done: false,
            args_obj: u32::MAX,
            eval_scope: u32::MAX,
            arg_win: u32::MAX,
            argc: 0,
            is_eval: false,
            construct_this: false,
            gen: u32::MAX,
            func: 0,
            base,
            ip: 0,
            ret_dst: 0,
            closure: NO_CLOSURE,
            handlers: Vec::new(),
            new_target: Value::UNDEFINED,
            callee: Value::UNDEFINED,
        });
        // Without a separate harness, pin everything allocated during setup and
        // hoisting. The harness path established its smaller boot-only floor
        // above; its globals and the test's functions are traced normally.
        if !has_prelude {
            self.set_gc_floor();
        }
        // Run until the top-level frame returns (frames drains back to 0), then
        // run the event loop: drain queued microtasks (promise reactions, async
        // resumes) to empty. Drains even on a main throw (matches node ordering),
        // then returns the original result.
        let main = self.run_loop(0);
        // Compatibility scripts can return a heap value from the top level.
        // Its frame is gone; queued jobs must not collect the return value
        // before the embedding caller has a chance to marshal it.
        let root = main.as_ref().copied().unwrap_or(Value::UNDEFINED);
        self.with_host_roots(&[root], Self::run_event_loop);
        #[cfg(feature = "node")]
        self.with_host_roots(&[root], Self::node_run_ended);
        if main.is_ok() {
            if let Some(t) = self.take_uncaught_timer_throw() {
                return Err(t);
            }
        }
        // The main script's throw is the program's error; a timer throw
        // after it is dropped rather than kept rooted for the VM's life.
        self.drop_uncaught_timer_throw();
        main
    }

    /// The first exception a timer callback let escape (see
    /// `uncaught_timer_throw`), rethrown as the program's completion: the
    /// value goes back into `pending_throw` so a host sees the real error.
    /// Or, under `fatal_rejections`, the reason of the rejection that ended
    /// the loop, as `Uncaught (in promise) <reason>`.
    pub(crate) fn take_uncaught_timer_throw(&mut self) -> Option<Thrown> {
        let v = self.uncaught_timer_throw.take()?;
        let msg = if std::mem::take(&mut self.uncaught_in_promise) {
            format!("Uncaught (in promise) {}", self.rejection_message(v))
        } else {
            self.throw_message(v)
        };
        self.pending_throw = Some(v);
        Some(Thrown(msg))
    }

    /// Forget `uncaught_timer_throw` without reporting it (the program's
    /// own error came first, or an agent's task ended), so it is not kept
    /// rooted for the VM's life.
    pub(crate) fn drop_uncaught_timer_throw(&mut self) {
        self.uncaught_timer_throw = None;
        self.uncaught_in_promise = false;
    }

    /// Run a MODULE as the program entry, through the module loader:
    /// dependencies link before the body evaluates, and the event loop then
    /// drains to completion (top-level `await`, settling promises, running
    /// queued async tests). An uncaught top-level rejection is surfaced as the
    /// program error.
    ///
    /// The entry is read and parsed before there is a VM: the loader takes
    /// `read` as what it found at `path`.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) fn run_module_entry(
        &mut self,
        path: &std::path::Path,
        read: crate::vm::ModuleText,
    ) -> Result<Value, Thrown> {
        // The host (harness) script may have already run on this Vm — do NOT
        // re-setup (re-hoisting would re-materialize host functions, losing
        // properties assigned to them, e.g. assert.sameValue).
        if self.global_this == 0 {
            self.setup_globals();
            #[cfg(feature = "node")]
            self.install_node_runtime(false)?;
            self.hoist_functions();
            self.set_gc_floor();
        }
        // A caller may invoke this public entry directly on a fresh VM instead
        // of first running a host script. Pin the register allocation before a
        // loader-installed function can retain a native window pointer. The
        // helper is idempotent for the ordinary `run(); run_module_entry()`
        // composition.
        #[cfg(jit_native)]
        self.reserve_jit_regs();
        self.set_module_entry(path, read);
        let r = self.import_module(path, None);
        // An ENTRY whose top-level await suspended finishes through the
        // microtask drain below; if its body promise then REJECTED, that
        // rejection IS the program's error (the entry module failed).
        let body = self.pending_module_body.take();
        if let Some(bp) = body {
            self.mark_promise_handled(bp);
        }
        self.run_event_loop();
        #[cfg(feature = "node")]
        {
            let roots = [
                r.as_ref().copied().unwrap_or(Value::UNDEFINED),
                body.unwrap_or(Value::UNDEFINED),
            ];
            self.with_host_roots(&roots, Self::node_run_ended);
        }
        if let Some(bp) = body {
            if bp.is_heap() {
                let st = match self.heap.get(bp.heap_index()) {
                    HeapObj::Promise { state, result, .. } => Some((*state, *result)),
                    _ => None,
                };
                if let Some((crate::heap::PromiseState::Rejected, reason)) = st {
                    if let HeapObj::Promise { handled, .. } = self.heap.get_mut(bp.heap_index()) {
                        *handled = true;
                    }
                    let msg = self.throw_message(reason);
                    self.pending_throw = Some(reason);
                    return Err(Thrown(msg));
                }
            }
        }
        if r.is_ok() {
            if let Some(t) = self.take_uncaught_timer_throw() {
                return Err(t);
            }
        }
        self.drop_uncaught_timer_throw();
        r.map(|_| Value::UNDEFINED)
    }

    /// `import_module` for a STATIC link site: a dependency that SUSPENDED at
    /// top-level await is COLLECTED (the importer defers its own body until
    /// every pending dependency settles — async module evaluation). Bindings
    /// are already linked; the values arrive through the shared live slots.
    /// The request is an edge of the evaluation DFS in flight (same stack
    /// segment), not a fresh Evaluate().
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) fn import_module_sync(
        &mut self,
        raw_path: &std::path::Path,
        mtype: Option<&str>,
    ) -> Result<Value, Thrown> {
        let r = self.import_module_dep(raw_path, mtype)?;
        if let Some(bp) = self.pending_module_body.take() {
            self.link_collect_pending(bp);
        }
        Ok(r)
    }

    /// Execute a module body whose dependencies have all settled, and settle
    /// its capability promise: a fulfilled body refreshes the namespace
    /// snapshot and resolves; a rejected/thrown body rejects; a body that
    /// itself suspends at top-level await is ADOPTED (pass-through reactions).
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) fn run_deferred_module(&mut self, cap: u32, st: DeferredModuleExec) {
        let exec = self.execute_eval_program(
            st.base_func,
            Some(Value::UNDEFINED),
            None,
            Value::UNDEFINED,
            None,
            None,
            None,
        );
        match exec {
            Ok(v) => {
                let state = if v.is_heap() {
                    match self.heap.get(v.heap_index()) {
                        HeapObj::Promise { state, result, .. } => Some((*state, *result)),
                        _ => None,
                    }
                } else {
                    None
                };
                match state {
                    Some((crate::heap::PromiseState::Rejected, r)) => {
                        if let HeapObj::Promise { handled, .. } = self.heap.get_mut(v.heap_index())
                        {
                            *handled = true;
                        }
                        self.reject(cap, r);
                    }
                    Some((crate::heap::PromiseState::Pending, _)) => {
                        self.then_internal(
                            v.heap_index(),
                            Value::UNDEFINED,
                            Value::UNDEFINED,
                            Some(cap),
                        );
                    }
                    _ => {
                        self.populate_module_namespace(st.ns_idx, &st.full2);
                        self.resolve(cap, Value::UNDEFINED);
                    }
                }
            }
            Err(Thrown(msg)) => {
                let reason = self
                    .pending_throw
                    .take()
                    .unwrap_or_else(|| self.error_from_thrown(&msg));
                self.reject(cap, reason);
            }
        }
    }

    pub fn run_module(&mut self) -> Result<Value, Thrown> {
        use crate::heap::PromiseState;
        self.setup_globals();
        #[cfg(feature = "node")]
        self.install_node_runtime(false)?;
        self.hoist_functions();
        self.set_gc_floor();
        // Unlike `run_with_prelude`, this direct async module entry has no
        // top-level script frame on which to perform the native register pin.
        // Establish it before the async body can call a Tier-A function.
        #[cfg(jit_native)]
        self.reserve_jit_regs();
        // Module top-level `this` is undefined. alloc_async builds + drives the
        // activation to its first await; drain_microtasks runs it to completion.
        let p = self.alloc_async(0, NO_CLOSURE, Value::UNDEFINED, &[])?;
        // Its rejection is the program's error below, never an unhandled one.
        self.mark_promise_handled(p);
        self.run_event_loop();
        #[cfg(feature = "node")]
        self.with_host_roots(&[p], Self::node_run_ended);
        if p.is_heap() {
            if let HeapObj::Promise {
                state: PromiseState::Rejected,
                result,
                handled,
                ..
            } = self.heap.get_mut(p.heap_index())
            {
                // The rejection IS the program's error: consumed, not unhandled.
                *handled = true;
                let reason = *result;
                // Render the rejection like an uncaught throw ("Name: message")
                // rather than display() (which gives "[object Object]" for an Error).
                let msg = self.throw_message(reason);
                self.drop_uncaught_timer_throw();
                return Err(Thrown(msg));
            }
        }
        if let Some(t) = self.take_uncaught_timer_throw() {
            return Err(t);
        }
        Ok(Value::UNDEFINED)
    }

    /// Invoke a callable `Value` with `this` and `args`, running it to
    /// completion, and return its result. Used by builtin methods that take
    /// callbacks (`map`/`filter`/`reduce`/`sort`). The callee executes on the
    /// explicit frame stack like any other call; we run a nested dispatch loop
    /// that returns when the callee's frame pops back to the current depth.
    ///
    /// Note: this re-enters `run_loop` on the native stack, so deeply *nested
    /// callbacks* use native recursion. Ordinary JS recursion (a function
    /// calling itself) does NOT — it stays on the frame stack. The frame cap
    /// still bounds total depth.
    /// For an arrow callee (`lexical_this` proto), return the `this` it captured
    /// lexically — which replaces any `this` the caller supplied and suppresses
    /// OrdinaryCallBindThis. Returns `this` unchanged for non-arrows. `closure`
    /// is the callee's `Closure` heap index (arrows are always closures) or
    /// `NO_CLOSURE`.
    pub(crate) fn rebind_arrow_this(&self, func_id: u32, closure: u32, this: Value) -> Value {
        if closure != NO_CLOSURE && self.func(func_id as usize).lexical_this {
            return self.arrow_closure_this(closure, this);
        }
        this
    }

    /// [`Self::rebind_arrow_this`] for a caller that knows the callee is an
    /// arrow and `closure` its closure.
    #[inline(always)]
    pub(crate) fn arrow_closure_this(&self, closure: u32, this: Value) -> Value {
        match self.heap.get(closure) {
            HeapObj::Closure { this_val, .. } => *this_val,
            _ => this,
        }
    }

    /// If `callee` is an arrow function value, its lexically-captured `this`; else
    /// `None`. Used by call paths that hold the callee Value rather than its
    /// `(func_id, closure)` pair.
    #[cfg(jit_native)]
    pub(crate) fn arrow_captured_this(&self, callee: Value) -> Option<Value> {
        if callee.is_heap() {
            if let HeapObj::Closure { func, this_val, .. } = self.heap.get(callee.heap_index()) {
                if self.func(*func as usize).lexical_this {
                    return Some(*this_val);
                }
            }
        }
        None
    }

    /// Gather `argc` argument registers and hand them to `f` as a slice, without
    /// a heap allocation for the common small call.
    ///
    /// `call_value(&mut self, ..., args: &[Value])` cannot be passed
    /// `&self.regs[base + arg_base..]` directly -- that slice borrows `self`
    /// immutably across a `&mut self` call -- which is why every generic arm
    /// materialised a `Vec` first. A stack buffer sidesteps the borrow for the
    /// same reason `try_builtin_method`'s does, with no `Vm`-owned scratch to be
    /// clobbered by re-entry (`call_value` re-enters the interpreter).
    ///
    /// Rooting is unchanged: a local `Vec` was never a GC root either, and in
    /// every arm the values remain live in the caller's register window.
    #[inline]
    pub(crate) fn with_argv<R>(
        &mut self,
        base: usize,
        arg_base: u16,
        argc: u16,
        f: impl FnOnce(&mut Self, &[Value]) -> R,
    ) -> R {
        const INLINE_ARGS: usize = 8;
        let n = argc as usize;
        if n <= INLINE_ARGS {
            let mut buf = [Value::UNDEFINED; INLINE_ARGS];
            for (i, slot) in buf[..n].iter_mut().enumerate() {
                *slot = self.get_arg(base, arg_base + i as u16);
            }
            f(self, &buf[..n])
        } else {
            let buf = self.copy_args_vec(base, arg_base, argc);
            f(self, &buf)
        }
    }

    pub(crate) fn call_value(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
    ) -> Result<Value, Thrown> {
        // The overwhelmingly common callee — a plain JS function or closure —
        // is decided by ONE heap-discriminant load. Every exotic receiver the
        // cascade in `call_value_exotic` distinguishes is keyed either on a
        // heap variant disjoint from `Func`/`Closure` (Proxy / Wrapped / Bound
        // / Native / NativeClosure / BoundResolver / CombinatorResolver /
        // Object), or on a side table whose keys are only ever Object/Native
        // indices (`is_htmldda`, `realm_fns`, `fn_proto`, `intl_ctors`,
        // `realm_ctor_main`) — all pinned under the GC floor or explicitly
        // rooted, so a live Func/Closure index can never collide with one.
        // Hoisting the Func/Closure test above the whole cascade is therefore
        // a pure reorder: no arm that could fire for these variants is
        // skipped. The Rust-side microtask drain (every promise reaction and
        // ThenableJob) enters here where no inliner can help, so the cascade's
        // ~8 discriminant loads + a hash probe per plain callback were pure
        // overhead.
        if callvalue_flat_enabled() && callee.is_heap() {
            match self.heap.get(callee.heap_index()) {
                HeapObj::Func(id) => {
                    let func_id = *id;
                    return self.call_value_plain(callee, this, args, func_id, NO_CLOSURE);
                }
                HeapObj::Closure { func, .. } => {
                    let func_id = *func;
                    let closure = callee.heap_index();
                    return self.call_value_plain(callee, this, args, func_id, closure);
                }
                HeapObj::Native(id)
                    if self.realm_global_objs.is_empty() && self.realm_fns.is_empty() =>
                {
                    let id = *id;
                    return self.with_builtin_call_guard(|vm| vm.call_native_held(id, this, args));
                }
                _ => {}
            }
        }
        self.reserve_argument_roots(args)?;
        self.with_host_roots(&[callee, this], |vm| {
            vm.with_host_roots(args, |vm| vm.call_value_exotic(callee, this, args))
        })
    }

    /// [`Vm::call_native`] with the receiver and the arguments kept alive for
    /// the whole call. A built-in reads them from Rust locals after running
    /// user code (a `valueOf`, a getter, a callback), and here nothing else
    /// need hold them: the caller may be another built-in passing a Value it
    /// just made, or a spread's arguments, copied out of an array that the
    /// user code can empty. (A call the dispatch loop makes itself has them in
    /// the caller's registers.)
    #[inline]
    pub(crate) fn call_native_held(&mut self, id: u16, this: Value, args: &[Value]) -> Result<Value, Thrown> {
        if !this.is_heap() && !args.iter().any(|a| a.is_heap()) {
            return self.call_native(id, this, args);
        }
        self.reserve_argument_roots(args)?;
        self.with_host_roots(args, |vm| {
            vm.push_host_root(this);
            vm.call_native(id, this, args)
        })
    }

    /// A loose for-of loop's step, `_step = _iterator()` with `_iterator`
    /// `it.next.bind(it)` over an array iterator, at a `Call` writing a step
    /// register (`FusedCode::step_site`): `call_value_exotic`'s bound-next
    /// fast path, whose result object rewrites the one the previous step
    /// left in that register instead of allocating another. `None` when any
    /// of that does not hold; the caller then makes the ordinary call.
    #[inline(never)]
    pub(crate) fn bound_step_call(
        &mut self,
        func_id: u32,
        ip: usize,
        base: usize,
        dst: crate::bytecode::Reg,
        callee: Value,
    ) -> Option<Result<Value, Thrown>> {
        if !callee.is_heap() || !self.realm_global_objs.is_empty() || !self.regexp_string_iters.is_empty() {
            return None;
        }
        let (target, this) = match self.heap.get(callee.heap_index()) {
            HeapObj::Bound { target, this, args } if args.is_empty() => (*target, *this),
            _ => return None,
        };
        if !target.is_heap()
            || !this.is_heap()
            || !matches!(self.heap.get(target.heap_index()), HeapObj::Native(id) if *id == crate::vm::native::ITER_NEXT)
        {
            return None;
        }
        let f = self.func(func_id as usize);
        if !f.fused.step_site(f, ip) {
            return None;
        }
        let (v, done) = match self.array_iter_step(this.heap_index())? {
            Ok(step) => step,
            Err(e) => return Some(Err(e)),
        };
        Some(Ok(self.step_result(base + dst as usize, v, done)))
    }

    /// The step's `{ value, done }`: the object the fast path last made for
    /// this register (`step_tokens`), rewritten in place, when it is still
    /// there (same version); else a new one, remembered for the next step.
    ///
    /// A step register is the only holder of its results, and the register
    /// lives at that absolute index in exactly one frame at a time (live
    /// frames' windows are disjoint; a tail call replaces its caller's). So
    /// the remembered object is either this register's current value or what
    /// a frame that has since returned left there, unreachable either way:
    /// the first step of a loop in a fresh frame reuses it too.
    fn step_result(&mut self, reg: usize, v: Value, done: bool) -> Value {
        let slot = reg & (crate::vm::STEP_TOKEN_SLOTS - 1);
        let (treg, idx, ver) = self.step_tokens[slot];
        if treg as usize == reg && self.heap.version_of(idx) == ver {
            if let Some(shape) = self.iter_result_shape {
                #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
                {
                    let mir = self.heap.hot_mirror_of(idx);
                    if mir.shape == shape && mir.vals != 0 {
                        // SAFETY: settled mirror shape matches `iter_result_shape`
                        // (two data slots: `value` at 0, `done` at 1), and `vals`
                        // is live while `version_of(idx) == ver`.
                        unsafe {
                            let p = mir.vals as *mut Value;
                            *p = v;
                            *p.add(1) = Value::bool(done);
                        }
                        if v.is_heap() {
                            self.heap.write_barrier_val(idx, v);
                        }
                        return Value::heap(idx);
                    }
                }
                if let HeapObj::Object(m) = self.heap.get_mut(idx) {
                    if m.shape() == shape {
                        m.set_val_at(0, v);
                        m.set_val_at(1, Value::bool(done));
                        if v.is_heap() {
                            self.heap.write_barrier_val(idx, v);
                        }
                        return Value::heap(idx);
                    }
                }
            }
        }
        let r = self.iter_result(v, done);
        if r.is_heap() {
            let idx = r.heap_index();
            self.step_tokens[slot] = (reg as u32, idx, self.heap.version_of(idx));
        }
        r
    }

    /// The rare-receiver tail of [`call_value`]: the pre-flattening cascade,
    /// arm for arm in its original order (some arms are order-dependent —
    /// `realm_fns` must be probed before the plain `Native` arm because its
    /// keys ARE `Native` allocations). With `ZIPP_NO_CALLVALUE_FLAT=1` every
    /// call routes here, which IS the old path verbatim.
    #[cold]
    #[inline(never)]
    pub(crate) fn call_value_exotic(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
    ) -> Result<Value, Thrown> {
        // An [[IsHTMLDDA]] exotic (`document.all`) is callable: its [[Call]] returns
        // null when called with NO arguments or a first argument that is the empty
        // String, and undefined otherwise (Annex B).
        if callee.is_heap() && self.is_htmldda_index(callee.heap_index()) {
            let first_is_empty_str = args.first().is_some_and(|a| {
                a.is_heap()
                    && self.heap.is_str_like(a.heap_index())
                    && self
                        .heap
                        .str_cow(a.heap_index())
                        .is_some_and(|s| s.is_empty())
            });
            return Ok(if args.is_empty() || first_is_empty_str {
                Value::NULL
            } else {
                Value::UNDEFINED
            });
        }
        // A callable Proxy: `apply` trap (or call the target).
        if callee.is_heap() {
            if let Some((target, handler, revoked)) = self.proxy_parts(callee.heap_index()) {
                // Only a Proxy whose target is callable has [[Call]] (10.5.12):
                // `new Proxy({}, { apply() {} })()` is a TypeError, and the trap
                // never runs. (`typeof`, `.call` and Reflect.apply already ask
                // `is_callable`; a direct call came straight here.)
                if !self.is_callable(callee) {
                    // Worded as the forwarded call to the target used to fail.
                    return Err(Thrown::join3("TypeError: ", &self.display(target), " is not a function"));
                }
                if revoked {
                    return Err(Thrown::from_static("TypeError: Cannot perform 'apply' on a revoked proxy"));
                }
                // A getter may return a fresh callable Proxy as the trap. On
                // its recursive entry neither that callee nor the generated
                // arguments Array lives in a JS register yet. Keep the entire
                // invocation rooted while apply lookup can run guest code.
                // Target/handler need their own roots: the getter can revoke
                // this Proxy, removing both edges from the callee object.
                return self.with_host_roots(&[callee, this, target, handler], |vm| {
                    vm.with_host_roots(args, |vm| match vm.proxy_trap(handler, "apply")? {
                        Some(trap) => {
                            let list = vm.copy_arguments(args)?;
                            let arr = Value::heap(vm.heap.alloc(HeapObj::Array(list)));
                            // (The trap can be this very Proxy.)
                            vm.with_builtin_call_guard(|vm| {
                                vm.call_value(trap, handler, &[target, this, arr])
                            })
                        }
                        None => {
                            vm.with_native_recursion_guard(|vm| vm.call_value(target, this, args))
                        }
                    })
                });
            }
        }
        // A ShadowRealm WrappedFunction: wrap each argument across the
        // boundary (a non-primitive non-callable argument is a TypeError),
        // call the target with `this` = undefined, wrap the result, and map
        // ANY abrupt target completion to a caller-realm TypeError.
        if callee.is_heap() {
            if let HeapObj::Wrapped { target, .. } = self.heap.get(callee.heap_index()) {
                let t = *target;
                // The wrapper's CALLER realm: a wrapper built by a createRealm
                // child's `evaluate` re-wraps callable results (and throws its
                // boundary TypeErrors) with the CHILD's identities.
                let wr = self.get_function_realm(callee);
                let prev_ncr = self.native_callee_realm;
                let adopt = |vm: &mut Self, msg: &str| {
                    let e = vm.alloc_error_from_message(msg);
                    if wr != 0 {
                        vm.realm_adopt_error_to(e, wr);
                    }
                    vm.pending_throw = Some(e);
                };
                // ARGUMENTS wrap into the TARGET (shadow) realm — main-modeled,
                // so no realm context; boundary TypeErrors still carry the
                // CALLER realm's identity.
                self.native_callee_realm = None;
                let mut wargs = Vec::with_capacity(args.len());
                for &a in args {
                    match self.wrap_realm_value(a) {
                        Ok(w) => {
                            // (`call_value`'s scope for an exotic callee
                            // releases it.)
                            self.push_host_root(w);
                            wargs.push(w)
                        }
                        Err(t) => {
                            self.native_callee_realm = prev_ncr;
                            if self.pending_throw.is_none() {
                                adopt(self, &t.0);
                            }
                            return Err(t);
                        }
                    }
                }
                self.native_callee_realm = prev_ncr;
                // OrdinaryCallEvaluateBody runs in the TARGET's realm: a
                // ShadowRealm-born callable re-enters with ITS realm active so
                // `globalThis.x` in the body binds that realm's slots; an
                // untagged (main-realm) target runs with no realm active.
                let prev_ar = self.active_realm;
                self.active_realm = self.shadow_fn_realm.get(&t.heap_index()).copied();
                let call_res = self
                    .with_native_recursion_guard(|vm| vm.call_value(t, Value::UNDEFINED, &wargs));
                self.active_realm = prev_ar;
                let res = match call_res {
                    Ok(v) => {
                        // The RESULT wraps back into the CALLER realm — the
                        // realm of the wrapper being invoked.
                        self.native_callee_realm = (wr != 0).then_some(wr);
                        let w = self.wrap_realm_value(v);
                        self.native_callee_realm = prev_ncr;
                        match w {
                            Ok(w) => Ok(w),
                            Err(t) => {
                                if self.pending_throw.is_none() {
                                    adopt(self, &t.0);
                                }
                                Err(t)
                            }
                        }
                    }
                    Err(_) => {
                        self.pending_throw.take();
                        let msg =
                            "TypeError: WrappedFunction call threw (error wrapped at the realm boundary)";
                        adopt(self, msg);
                        Err(Thrown(msg.into()))
                    }
                };
                return res;
            }
        }
        // A bound function: invoke its target with the fixed `this` and the bound
        // arguments prepended. A bind-of-bind chain is unwrapped here, in a
        // loop: the innermost level's `this` is the one the target sees, and
        // each level's bound arguments go in front of the outer ones'. It used
        // to recurse once a level, and the checked profile's native recursion
        // cap (32) made calling a 300-deep chain a RangeError where Node
        // calls it.
        if callee.is_heap() {
            if let HeapObj::Bound {
                target,
                this: th,
                args: bargs,
            } = self.heap.get(callee.heap_index())
            {
                // One level with nothing bound — `it.next.bind(it)`, which a
                // loose-mode `for…of` makes per loop and calls per step — calls
                // its target with the caller's arguments as they are.
                let (t, th) = (*target, *th);
                if bargs.is_empty() && t.is_heap() {
                    match self.heap.get(t.heap_index()) {
                        HeapObj::Bound { .. } => {}
                        // A builtin target (an iterator's `next`) is the
                        // `Native` arm below, without the second trip
                        // through `call_value` to reach it. A realm copy
                        // takes that trip: it switches realm context.
                        HeapObj::Native(id) if self.realm_global_objs.is_empty() => {
                            let id = *id;
                            return self.with_native_recursion_guard(|vm| {
                                // An array's iterator, the usual target: the
                                // `ITER_NEXT` arm's own array step and result,
                                // without `call_native`'s frame. That arm asks
                                // the RegExp String Iterator table first, so
                                // this only runs while the table is empty.
                                if id == crate::vm::native::ITER_NEXT
                                    && th.is_heap()
                                    && vm.regexp_string_iters.is_empty()
                                {
                                    if let Some(step) = vm.array_iter_step(th.heap_index()) {
                                        let (v, done) = step?;
                                        return Ok(vm.iter_result(v, done));
                                    }
                                }
                                vm.call_native(id, th, args)
                            });
                        }
                        _ => return self.with_native_recursion_guard(|vm| vm.call_value(t, th, args)),
                    }
                } else if bargs.is_empty() {
                    return self.with_native_recursion_guard(|vm| vm.call_value(t, th, args));
                }
                let Some((t, th, all)) = self.unwrap_bound_call(callee, args) else {
                    return Err(self.allocation_refused());
                };
                return self.with_native_recursion_guard(|vm| vm.call_value(t, th, &all));
            }
            // A createRealm child's `eval` / `evalScript`: run the code against
            // the CHILD realm's global bindings (the active_realm switch, the
            // same machinery ShadowRealm.prototype.evaluate uses).
            if !self.realm_fns.is_empty() {
                if let Some(&(gidx, kind)) = self.realm_fns.get(&callee.heap_index()) {
                    return self.realm_eval_call(gidx, kind, args);
                }
            }
            if let HeapObj::Native(id) = self.heap.get(callee.heap_index()) {
                let id = *id;
                if !self.realm_global_objs.is_empty() {
                    // A realm-COPIED builtin (`other.Function.prototype.apply`,
                    // `other.RegExp.prototype` flag getters, …): run with the
                    // COPY's realm as the native-callee context (HOME-object
                    // checks resolve against the realm's image), and an internal
                    // throw from it carries the CHILD's error-constructor
                    // identity (the spec's realm of the throwing function).
                    let r = self.get_function_realm(callee);
                    let prev = self.native_callee_realm;
                    self.native_callee_realm = (r != 0).then_some(r);
                    let res = self.with_builtin_call_guard(|vm| vm.call_native(id, this, args));
                    self.native_callee_realm = prev;
                    if r != 0 {
                        if let Err(ref t) = res {
                            if self.pending_throw.is_none() {
                                let e = self.alloc_error_from_message(&t.0);
                                self.realm_adopt_error_to(e, r);
                                self.pending_throw = Some(e);
                            }
                        }
                    }
                    return res;
                }
                return self.with_builtin_call_guard(|vm| vm.call_native(id, this, args));
            }
            // A state-carrying builtin (a decorator context's `addInitializer` /
            // `access.get` / …): the captured state is cloned out before the call
            // so the heap is not borrowed across it — the closure body re-enters
            // the VM (it calls user code) and may allocate or GC.
            if let HeapObj::NativeClosure { id, state, .. } = self.heap.get(callee.heap_index()) {
                let (id, state) = (*id, state.clone());
                return self.with_builtin_call_guard(|vm| vm.call_native_closure(id, &state, this, args));
            }
        }
        // A native resolve/reject function settles its bound promise.
        if callee.is_heap() {
            if let HeapObj::BoundResolver {
                promise,
                is_reject,
                pair,
            } = self.heap.get(callee.heap_index())
            {
                let (p, isr, pr) = (*promise, *is_reject, *pair);
                let arg = args.first().copied().unwrap_or(Value::UNDEFINED);
                // [[AlreadyResolved]]: only the pair's FIRST call acts.
                if self.resolver_pair_fire(pr) {
                    if isr {
                        self.reject(p, arg);
                    } else {
                        self.resolve(p, arg);
                    }
                }
                return Ok(Value::UNDEFINED);
            }
            // A combinator resolve/reject element invoked directly (a custom
            // thenable calling the `then` callback): run the combinator step.
            if let HeapObj::CombinatorResolver {
                combinator,
                index,
                is_reject,
            } = self.heap.get(callee.heap_index())
            {
                let (c, i, isr) = (*combinator, *index, *is_reject);
                let arg = args.first().copied().unwrap_or(Value::UNDEFINED);
                let kind = if isr {
                    ReactionKind::Reject
                } else {
                    ReactionKind::Fulfill
                };
                self.combinator_step(c, i, kind, arg);
                return Ok(Value::UNDEFINED);
            }
        }
        // %Function.prototype% is itself a callable that returns undefined.
        if callee.is_heap() && self.fn_proto != 0 && callee.heap_index() == self.fn_proto {
            return Ok(Value::UNDEFINED);
        }
        // An Intl constructor invoked without `new`: NumberFormat/DateTimeFormat/
        // Collator are spec'd to construct anyway; the other Intl services throw.
        #[cfg(not(feature = "wasm-lite"))]
        if self.intl_ctors[0] != 0 && callee.is_heap() {
            let ci = callee.heap_index();
            if let Some(kind) = self.intl_ctors.iter().position(|&c| c == ci) {
                if matches!(
                    kind as u8,
                    native::INTL_NUMBERFORMAT | native::INTL_DATETIMEFORMAT | native::INTL_COLLATOR
                ) {
                    let built = self.construct(callee, args)?;
                    // ChainNumberFormat / ChainDateTimeFormat (normative
                    // optional, and only these two have it — Collator does not):
                    // `Intl.DateTimeFormat.call(obj)` returns `obj` carrying the
                    // service under %Intl%.[[FallbackSymbol]].
                    if matches!(
                        kind as u8,
                        native::INTL_NUMBERFORMAT | native::INTL_DATETIMEFORMAT
                    ) {
                        return self.intl_chain_legacy(callee, built, this);
                    }
                    return Ok(built);
                }
                return Err(Thrown::from_static("TypeError: Constructor Intl service requires 'new'"));
            }
        }
        // A realm constructor called as a plain function (`other.Symbol('x')`,
        // `other.Array(1, 2)`): route to the MAIN ctor's call behaviour, tagging
        // the result with the realm. `other.Function(src)` compiles `src` with
        // the CHILD realm active so its globals bind in the child's table.
        if callee.is_heap() {
            if let Some(&main) = self.realm_ctor_main.get(&callee.heap_index()) {
                let cr = self.get_function_realm(callee);
                let prev_realm = self.active_realm;
                if self.realm_main_ctor_is_fn_like(main) {
                    if let Some(g) = self.realm_global_obj(cr) {
                        self.active_realm = Some(g);
                    }
                }
                // Array's call and construct behaviours are identical, but the
                // delegated construction must keep the CHILD facade as
                // newTarget.  Calling the main constructor as a function used
                // to build a main-prototype array and merely realm-tag it below:
                // `var A = other.Array; A(1, 2)` consequently had the wrong
                // `%Array.prototype%`.  The facade newTarget selects the child
                // prototype while preserving Array(3)'s length-vs-item rules.
                let r = if main == self.array_ctor && self.array_ctor != 0 {
                    let prev_ncr = self.native_callee_realm;
                    self.native_callee_realm = Some(cr);
                    let built = self.construct_with_newtarget(Value::heap(main), args, callee);
                    self.native_callee_realm = prev_ncr;
                    built
                } else {
                    self.call_value(Value::heap(main), this, args)
                };
                self.active_realm = prev_realm;
                // An error raised by the realm's OWN built-in is created with that
                // realm's error constructors (the spec's "the current Realm Record"
                // during the built-in's execution): `g.Function("'use strict'; var
                // yield = 3;")` must throw `g.SyntaxError`, not the main realm's
                // (staging/sm/syntax/yield-as-identifier.js line 22). Only an
                // INTERNAL throw is re-homed — a `pending_throw` already carries a
                // user-thrown object whose realm is whatever created it.
                if cr != 0 {
                    if let Err(ref t) = r {
                        if self.pending_throw.is_none() {
                            let e = self.alloc_error_from_message(&t.0);
                            self.realm_adopt_error_to(e, cr);
                            self.pending_throw = Some(e);
                        }
                    }
                }
                let r = r?;
                if r.is_heap() && cr != 0 {
                    self.obj_realm.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_OBJ_REALM, r.heap_index(), cr);
                    // `other.Object(primitive)` boxes with the REALM's wrapper
                    // prototype (no-op for a non-Boxed result).
                    self.realm_box_proto(r, cr);
                }
                return Ok(r);
            }
        }
        // A built-in constructor object called as a plain function (passed as a
        // callback, or via .call/.apply). String/Number/Boolean coerce; the rest
        // construct. (Direct `String(x)` calls are compiler-lowered, so this only
        // fires for indirect invocations.)
        if callee.is_heap() {
            if let HeapObj::Object(m) = self.heap.get(callee.heap_index()) {
                if m.is_ctor {
                    return self.call_ctor_as_function(callee, args);
                }
            }
        }
        let (func_id, closure) = self.resolve_callable_realm(callee)?;
        self.call_value_plain(callee, this, args, func_id, closure)
    }

    /// The plain-function tail of [`call_value`]: this-binding, the
    /// generator/async builds, and the frame push + `run_loop` for an ordinary
    /// function. `(func_id, closure)` is what `resolve_callable` reports for
    /// `callee` — the fast path passes it straight off the discriminant match
    /// instead of resolving twice.
    #[inline]
    pub(crate) fn call_value_plain(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
        func_id: u32,
        closure: u32,
    ) -> Result<Value, Thrown> {
        // A native that calls user code remains on the Rust stack while the JS
        // callback runs.  Its `native_callee_realm` is therefore ambient state,
        // not the callback's execution realm: a main-realm callback entered by
        // `other.Array.from` must not allocate `Object.keys` / `JSON.parse`
        // results with the OTHER native's intrinsics.  Conversely, a callback
        // born in the other realm must install that realm even when a main
        // native (or main code) invokes it.  `active_realm` has precedence over
        // the frame-derived realm, so merely pushing the callback frame is not
        // enough when a main callback is entered during `other.evalScript`.
        //
        // Keep the ordinary no-realm call path as a single predictable branch.
        // The body helper gives this path one exit here, so every early return
        // (generator/async construction included) and every throw restores both
        // pieces of caller context.
        // `native_callee_realm` and the createRealm form of `active_realm` are
        // installed only from a realm whose global was first registered in
        // `realm_global_objs`.  Thus an empty map proves there is no callback
        // realm boundary to suspend, without two extra Option probes per call.
        // JitGuardedMap has no DerefMut and updates this write-through byte on
        // every mutation; createRealm globals are rooted and never removed.
        if self.realm_global_objs.is_empty() {
            return self.call_value_plain_body(callee, this, args, func_id, closure);
        }
        let caller_native_realm = self.native_callee_realm.take();
        let caller_active_realm = self.active_realm;
        let callee_realm = self.get_function_realm(callee);
        self.active_realm = self.realm_global_obj(callee_realm);
        let result = self.call_value_plain_body(callee, this, args, func_id, closure);
        self.active_realm = caller_active_realm;
        self.native_callee_realm = caller_native_realm;
        result
    }

    #[inline(always)]
    fn call_value_plain_body(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
        func_id: u32,
        closure: u32,
    ) -> Result<Value, Thrown> {
        let (is_gen, is_async, is_strict) = {
            let p = self.func(func_id as usize);
            (p.is_generator, p.is_async, p.is_strict)
        };
        // An arrow ignores the supplied `this` and uses the one it captured
        // lexically (and skips OrdinaryCallBindThis). Otherwise OrdinaryCallBindThis:
        // a sloppy (non-strict) function called with a nullish `this` binds the
        // global object instead. Strict functions — and built-ins, which never
        // reach here — receive `this` as passed.
        let this = if closure != NO_CLOSURE && self.func(func_id as usize).lexical_this {
            self.rebind_arrow_this(func_id, closure, this)
        } else if !is_strict && this.is_nullish() && self.global_this != 0 {
            // OrdinaryCallBindThis: the global of the CALLEE's realm — a function
            // born in a $262.createRealm child binds the CHILD's global object.
            Value::heap(self.callee_this_global(callee))
        } else if !is_strict && !self.is_object_value(this) && self.global_this != 0 {
            // OrdinaryCallBindThis: a sloppy function boxes a primitive `this`
            // (number/string/boolean/symbol/bigint) to its wrapper object —
            // with the CALLEE realm's wrapper prototype for a realm function.
            let b = self.to_object(this)?;
            self.realm_retag_boxed(callee, b);
            b
        } else {
            this
        };
        // An `async function*` builds a suspended AsyncGenerator (an async
        // iterator); it doesn't run until `.next()` (but its parameter prologue
        // runs eagerly here, so a destructuring throw propagates from the call).
        if is_gen && is_async {
            self.pending_gen_callee = callee;
            return self.alloc_async_generator(func_id, closure, this, args);
        }
        // Calling a generator function builds a suspended Generator, not a frame.
        // (The parameter prologue runs eagerly here, so a destructuring throw
        // propagates from the call.)
        if is_gen {
            self.pending_gen_callee = callee;
            return self.alloc_generator(func_id, closure, this, args);
        }
        // Calling an async function runs synchronously up to the first `await`,
        // then returns its result Promise.
        if is_async {
            self.pending_gen_callee = callee;
            return self.alloc_async(func_id, closure, this, args);
        }
        if self.frames.len() >= MAX_FRAMES {
            return Err(Thrown::from_static("RangeError: Maximum call stack size exceeded"));
        }
        // Both native entries below want a compiled body, which a VM with its
        // JIT off has none of: the two calls were a twentieth of a Proxy trap
        // made from interpreted code.
        #[cfg(jit_native)]
        if self.jit_enabled && self.jit.fn_state(func_id) == crate::codegen::FN_COMPILED {
            if let Some(r) =
                self.call_compiled_windowed(callee, this, WinArgs::Slice(args), func_id, closure)
            {
                return r;
            }
        }
        // Copy the scalar layout fields out so the FuncProto borrow (which now
        // spans the whole `&self` via `func()`) ends before the `self.regs` /
        // `self.heap` mutations below.
        let (callee_regs, callee_params, rest_reg, arguments_reg) = {
            let proto = self.func(func_id as usize);
            (
                (proto.reg_count as usize).max(1),
                proto.param_count as usize,
                proto.rest_reg,
                proto.arguments_reg,
            )
        };

        let new_base = self.regs.len();
        // Never grow past the pinned capacity (would realloc and dangle a live
        // native window pointer) — throw a catchable RangeError instead.
        if self.regs_would_overflow(new_base + callee_regs) {
            return Err(Thrown::from_static("RangeError: Maximum call stack size exceeded"));
        }
        self.regs.resize(new_base + callee_regs, Value::UNDEFINED);
        self.regs[new_base] = this; // reg 0 = this
        let n = args.len().min(callee_params);
        for i in 0..n {
            self.regs[new_base + 1 + i] = args[i];
        }
        // Rest parameter: gather any args beyond the fixed params into an array.
        if let Some(rreg) = rest_reg {
            let extra = match self.rest_elements(args, self.func(func_id as usize).rest_from()) {
                Ok(extra) => extra,
                Err(t) => {
                    self.regs.truncate(new_base);
                    return Err(t);
                }
            };
            let arr = Value::heap(self.heap.alloc_array_settled(extra));
            self.regs[new_base + rreg as usize] = arr;
        }
        // `arguments`: ALL actual args (not just the declared params), so a
        // callback invoked here (e.g. an array-method callback that reads
        // `arguments[2]`) sees every argument — matching the direct Call op.
        let mut args_obj = u32::MAX;
        if let Some(areg) = arguments_reg {
            let (is_strict, simple, count_only) = {
                let p = self.func(func_id as usize);
                (p.is_strict, p.simple_params, p.args_count_only)
            };
            if count_only {
                self.regs[new_base + areg as usize] = Value::int(args.len() as i32);
            } else {
                // Sloppy + simple params ⇒ MAPPED: aliases the formal registers of
                // the frame about to be pushed (frames.len() is its index).
                let mapinfo =
                    (!is_strict && simple).then(|| (self.frames.len(), new_base, callee_params));
                let list = match self.copy_arguments(args) {
                    Ok(list) => list,
                    Err(t) => {
                        self.regs.truncate(new_base);
                        return Err(t);
                    }
                };
                let arr = self.build_arguments_object(list, callee, is_strict, mapinfo);
                self.regs[new_base + areg as usize] = arr;
                if mapinfo.is_some() {
                    args_obj = arr.heap_index();
                }
            }
        }

        let stop_depth = self.frames.len();
        let new_target = std::mem::replace(&mut self.pending_new_target, Value::UNDEFINED);
        // `execute_eval_program` reaches exactly this push (its script value is a
        // fresh Func/Closure, so every earlier arm of `call_value` falls through),
        // so this is where the one-shot eval-frame marker is consumed.
        let is_eval = std::mem::take(&mut self.pending_eval_frame);
        // The arguments arrived as a slice, not as a caller register window —
        // `f.arguments` falls back to the frame's own `arguments` object / params.
        self.frames.push(Frame {
            super_done: false,
            args_obj,
            eval_scope: u32::MAX,
            arg_win: u32::MAX,
            argc: 0,
            is_eval,
            construct_this: false,
            gen: u32::MAX,
            func: func_id,
            base: new_base,
            ip: 0,
            ret_dst: 0,
            closure,
            handlers: Vec::new(),
            new_target,
            callee,
        });
        #[cfg(jit_native)]
        if self.jit_enabled && self.jit.fn_state(func_id) == crate::codegen::FN_COMPILED {
            if let Some(r) = self.frame_run_compiled(func_id, stop_depth) {
                return r;
            }
        }
        self.run_loop(stop_depth)
    }

    /// `run_class_ctor` for `super(...)` when the parent is a class with a
    /// constructor of its own and the arguments lie in the calling
    /// constructor's window (`argc` registers from `arg_base` of the top
    /// frame, at `base`): what that function's explicit-constructor arm
    /// does, with the parent's body entered from the window. `None`, with
    /// nothing done, for every other parent (a built-in, a Proxy, a class
    /// with no constructor of its own, a decorated one, a second realm
    /// alive, a deferred `newTarget.prototype` to settle), which take
    /// `run_class_ctor`.
    ///
    /// A base parent's body that cannot see `new.target` runs frame-free, as
    /// a compiled `new` of that class runs it (`jit_new_base_class`); any
    /// other gets a frame, pushed as a call pushes one, and runs on its
    /// compiled body when it has one. Through `run_class_ctor` each level of
    /// a hierarchy copied its arguments out of the window, went through the
    /// general call (`call_value`, which tried the frame-free route, found a
    /// pending `new.target` and built the frame from the copy) and entered
    /// the body from there: two fifths of what a `super(...)` cost.
    /// Outcome of a frame-free derived constructor run (`call_derived_ctor_windowed`).
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn active_derived_ctor(&self) -> Option<&crate::vm::DerivedCtorState> {
        let top = self.derived_ctor_stack.last()?;
        if top.frame_depth == self.frames.len()
            && self.jit_tierc_activation.active
            && self.jit_tierc_activation_stack.len() == top.tierc_stack_len
            && self.jit_tierc_activation.callee == top.callee_idx
        {
            Some(top)
        } else {
            None
        }
    }

    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn active_derived_ctor_mut(&mut self) -> Option<&mut crate::vm::DerivedCtorState> {
        let fdepth = self.frames.len();
        let active = self.jit_tierc_activation.active;
        let tlen = self.jit_tierc_activation_stack.len();
        let callee = self.jit_tierc_activation.callee;
        let top = self.derived_ctor_stack.last_mut()?;
        if top.frame_depth == fdepth
            && active
            && tlen == top.tierc_stack_len
            && callee == top.callee_idx
        {
            Some(top)
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn in_derived_ctor_framefree(&self) -> bool {
        #[cfg(jit_native)]
        {
            self.active_derived_ctor().is_some()
        }
        #[cfg(not(jit_native))]
        {
            false
        }
    }

    /// Walk plain ctor-less derived subclasses (`!has_explicit_ctor &&
    /// ctor.is_none() && !has_private_names && dec.is_none() && !extends_null
    /// && !proto_of.has(cur)`) to the first explicit ancestor constructor or
    /// empty base class.
    pub(crate) fn resolve_ctor_chain_target(&self, start_ci: u32) -> Option<CtorChainTarget> {
        let mut cur = start_ci;
        for _ in 0..32 {
            let HeapObj::Class(c) = self.heap.get(cur) else {
                return None;
            };
            if c.dec.is_some() || c.extends_null {
                return None;
            }
            if c.has_explicit_ctor {
                let ctor = c.ctor?;
                return Some(if c.parent.is_some() {
                    CtorChainTarget::ExplicitDerived {
                        class_val: Value::heap(cur),
                        ctor,
                    }
                } else {
                    CtorChainTarget::ExplicitBase {
                        class_val: Value::heap(cur),
                        ctor,
                    }
                });
            }
            if c.ctor.is_some() || c.has_private_names {
                return None;
            }
            if let Some(p) = c.parent {
                if self.proto_of.has(cur) {
                    return None;
                }
                cur = p;
            } else {
                return Some(CtorChainTarget::EmptyBase);
            }
        }
        None
    }

    /// Cached O(1) resolution of `resolve_ctor_chain_target` + `class_body_fn`
    /// + `ic_plain_fn` for `jit_new_derived_class` and `super_parent_direct`,
    /// guarded by `versions[start_ci]` and `heap.chain_epoch` (with
    /// `guard_version` stamped on every walked class hop).
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn resolve_ctor_chain_cached(
        &mut self,
        start_ci: u32,
    ) -> Option<(usize, DerivedCtorChainEntry)> {
        let slot = (start_ci.wrapping_mul(0x9E37_79B1) >> 24) as usize & (DERIVED_CTOR_CHAIN_SLOTS - 1);
        let e = self.derived_ctor_chain_cache[slot];
        if e.start_ci == start_ci
            && e.start_ver == self.heap.version_of(start_ci)
            && e.chain_epoch == self.heap.chain_epoch
        {
            return (e.kind != CTOR_CHAIN_PLAIN).then_some((slot, e));
        }
        self.resolve_ctor_chain_cached_slow(start_ci, slot)
            .map(|entry| (slot, entry))
    }

    #[cfg(jit_native)]
    #[cold]
    #[inline(never)]
    fn resolve_ctor_chain_cached_slow(
        &mut self,
        start_ci: u32,
        slot: usize,
    ) -> Option<DerivedCtorChainEntry> {
        let mut hops = [0u32; 32];
        let mut nhops = 0usize;
        let mut cur = start_ci;
        let target = loop {
            if nhops >= hops.len() {
                return None;
            }
            let HeapObj::Class(c) = self.heap.get(cur) else {
                return None;
            };
            if c.dec.is_some() || c.extends_null {
                return None;
            }
            hops[nhops] = cur;
            nhops += 1;
            if c.has_explicit_ctor {
                let ctor = c.ctor?;
                break if c.parent.is_some() {
                    CtorChainTarget::ExplicitDerived {
                        class_val: Value::heap(cur),
                        ctor,
                    }
                } else {
                    CtorChainTarget::ExplicitBase {
                        class_val: Value::heap(cur),
                        ctor,
                    }
                };
            }
            if c.ctor.is_some() || c.has_private_names {
                return None;
            }
            if let Some(p) = c.parent {
                if self.proto_of.has(cur) {
                    return None;
                }
                if p == self.array_ctor && self.array_ctor != 0 {
                    // Ctor-less `class Sub extends Array {}` (e.g. linkedom's
                    // `NodeList`): materialize `start_ci.prototype` once and
                    // cache `kind = 3` so `jit_new_derived_class` allocates an
                    // `Array` directly without a throwaway `ObjMap` + `replace`.
                    if self.proto_of.has(p) {
                        return None;
                    }
                    let sub_proto = self.prototype_of(Value::heap(start_ci))?;
                    if !sub_proto.is_heap() {
                        return None;
                    }
                    // `hops[0]` (`start_ci`) is checked directly via `start_ver`; only
                    // ancestor hops (`hops[1..]`) and `p` rely on `chain_epoch`.
                    // Avoiding `guard_version(start_ci)` prevents flipping `VERSION_GUARD`
                    // on a class whose unmarked version is already baked into Tier O
                    // `GuardClass` / class ICs.
                    for &h in &hops[1..nhops] {
                        self.heap.guard_version(h);
                    }
                    self.heap.guard_version(p);
                    let entry = DerivedCtorChainEntry {
                        start_ci,
                        start_ver: self.heap.version_of(start_ci),
                        chain_epoch: self.heap.chain_epoch,
                        ctor_fid: 0,
                        closure: u32::MAX,
                        cached_jit_epoch: 0,
                        cached_global_epoch: 0,
                        kind: 3,
                        derived_ff_mode: 0,
                        slab_class: u8::MAX,
                        flags: 0,
                        target_val: sub_proto,
                        ctor_fn: Value::UNDEFINED,
                        class_word: 0,
                        cached_entry: 0,
                    };
                    self.derived_ctor_chain_cache[slot] = entry;
                    return Some(entry);
                }
                cur = p;
            } else {
                break CtorChainTarget::EmptyBase;
            }
        };
        let (kind, target_val, ctor_fn, ctor_fid, closure, has_private_names, has_field_thunk) =
            match target {
                CtorChainTarget::EmptyBase => (0u8, Value::UNDEFINED, Value::UNDEFINED, 0, u32::MAX, false, false),
                CtorChainTarget::ExplicitBase { class_val, ctor }
                | CtorChainTarget::ExplicitDerived { class_val, ctor } => {
                    let kind = if matches!(target, CtorChainTarget::ExplicitDerived { .. }) {
                        2u8
                    } else {
                        1u8
                    };
                    let f = self.class_body_fn(class_val, false)?;
                    let (fid, clo) = self.ic_plain_fn(f)?;
                    debug_assert_eq!(fid, ctor);
                    let (has_priv, has_thunk) = match self.heap.get(class_val.heap_index()) {
                        HeapObj::Class(c) => (c.has_private_names, c.field_thunk.is_some()),
                        _ => (true, true),
                    };
                    (kind, class_val, f, ctor, clo, has_priv, has_thunk)
                }
            };
        // `hops[0]` (`start_ci`) is guarded directly by `entry.start_ver` in both
        // `resolve_ctor_chain_cached`, `<stub:new_class>`, and `SuperCtorPlan`;
        // only ancestor hops (`hops[1..]`) rely on `heap.chain_epoch`. Leaving
        // `start_ci`'s version unmarked avoids spuriously invalidating already-
        // compiled `GuardClass` / class ICs (e.g. `Tokenizer.parse`) when a base
        // class is first promoted into `derived_ctor_chain_cache`.
        for &h in &hops[1..nhops] {
            self.heap.guard_version(h);
        }
        let (class_word, _) = crate::heap::class_words(start_ci);
        let mut flags = (u8::from(has_private_names) * CTOR_CHAIN_PRIV)
            | (u8::from(has_field_thunk) * CTOR_CHAIN_THUNK);
        #[cfg(not(feature = "safe-sandbox"))]
        let slab_class = if kind == 0 {
            let sc = crate::heap::val_slab_class(1).unwrap_or(u8::MAX);
            if sc != u8::MAX && start_ci < (crate::heap::FID_MIRROR_NONE & !crate::heap::FID_MIRROR_CLASS) {
                flags |= CTOR_CHAIN_NEW_CLASS_OK;
            }
            sc
        } else {
            let hint = self
                .ctor_field_hint
                .get(ctor_fid as usize)
                .copied()
                .unwrap_or(0) as usize;
            crate::heap::val_slab_class(hint.max(1)).unwrap_or(u8::MAX)
        };
        #[cfg(feature = "safe-sandbox")]
        let slab_class = u8::MAX;
        let entry = DerivedCtorChainEntry {
            start_ci,
            start_ver: self.heap.version_of(start_ci),
            chain_epoch: self.heap.chain_epoch,
            ctor_fid,
            closure,
            cached_jit_epoch: 0,
            cached_global_epoch: 0,
            kind,
            derived_ff_mode: 0,
            slab_class,
            flags,
            target_val,
            ctor_fn,
            class_word,
            cached_entry: 0,
        };
        self.derived_ctor_chain_cache[slot] = entry;
        Some(entry)
    }

    /// Promote a resolved `derived_ctor_chain_cache[slot]` entry so the zero-FFI
    /// `<stub:new_class>` stub can construct instances directly after the first
    /// construction has learned `ctor_field_hint[ctor_fid]`.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn promote_ctor_chain_new_class(&mut self, slot: usize, ci: u32, ctor_fid: u32) {
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let e = self.derived_ctor_chain_cache[slot];
            if e.start_ci != ci
                || (e.flags & (CTOR_CHAIN_PRIV | CTOR_CHAIN_THUNK)) != 0
                || ci >= (crate::heap::FID_MIRROR_NONE & !crate::heap::FID_MIRROR_CLASS)
            {
                return;
            }
            let hint = self
                .ctor_field_hint
                .get(ctor_fid as usize)
                .copied()
                .unwrap_or(0) as usize;
            let Some(sc) = crate::heap::val_slab_class(hint.max(1)) else {
                self.derived_ctor_chain_cache[slot].slab_class = u8::MAX;
                self.derived_ctor_chain_cache[slot].flags &= !CTOR_CHAIN_NEW_CLASS_OK;
                return;
            };
            self.derived_ctor_chain_cache[slot].slab_class = sc;
            if (e.flags & CTOR_CHAIN_NEW_CLASS_OK) != 0 {
                return;
            }
            let ok = match e.kind {
                0 => true,
                1 => self.ctor_params_native(ctor_fid) && self.ctor_body_framefree(ctor_fid),
                2 => self.ctor_params_native(ctor_fid) && self.ctor_derived_ff(ctor_fid) == 1,
                _ => false,
            };
            if ok {
                self.derived_ctor_chain_cache[slot].flags |= CTOR_CHAIN_NEW_CLASS_OK;
            }
        }
        #[cfg(feature = "safe-sandbox")]
        {
            let _ = (slot, ci, ctor_fid);
        }
    }

    /// Lets `<stub:new_class>` make the next instances of the plain function
    /// `cv`: called after a construction ran its body `fid` frame-free with
    /// the [[Prototype]] `proto`, while the function was at version `ver`
    /// (moved when its `prototype` is replaced, by the body among others).
    #[cfg(jit_native)]
    pub(crate) fn promote_plain_ctor(&mut self, cv: Value, ver: u32, fid: u32, closure: u32, proto: Value) {
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let ci = cv.heap_index();
            if !crate::vm::new_plain_stub_enabled() || !proto.is_heap() || self.heap.version_of(ci) != ver {
                return;
            }
            if !self.ctor_params_native(fid) {
                return;
            }
            let hint = self.ctor_field_hint.get(fid as usize).copied().unwrap_or(0) as usize;
            let Some(slab_class) = crate::heap::val_slab_class(hint.max(1)) else {
                return;
            };
            let slot = (ci.wrapping_mul(0x9E37_79B1) >> 24) as usize & (DERIVED_CTOR_CHAIN_SLOTS - 1);
            self.derived_ctor_chain_cache[slot] = DerivedCtorChainEntry {
                start_ci: ci,
                start_ver: ver,
                chain_epoch: self.heap.chain_epoch,
                ctor_fid: fid,
                closure,
                kind: CTOR_CHAIN_PLAIN,
                slab_class,
                flags: CTOR_CHAIN_NEW_CLASS_OK,
                target_val: proto,
                ctor_fn: cv,
                ..DerivedCtorChainEntry::EMPTY
            };
        }
        #[cfg(feature = "safe-sandbox")]
        {
            let _ = (cv, ver, fid, closure, proto);
        }
    }

    /// Whether the constructor stubs can set up the parameters of `fid`: they
    /// make the Array of a rest parameter where it follows the named ones
    /// (`CROSS_DYN_REST_ARRAY`), and nothing for `arguments`.
    #[cfg(jit_native)]
    pub(crate) fn ctor_params_native(&self, fid: u32) -> bool {
        let p = self.func(fid as usize);
        p.arguments_reg.is_none()
            && p.rest_reg.is_none_or(|r| {
                r == p.param_count.saturating_add(1) && crate::codegen::rest_array_entry_enabled()
            })
    }

    /// The register and the first argument of `fid`'s rest parameter.
    #[cfg(jit_native)]
    #[inline]
    fn rest_param(&self, fid: u32) -> Option<(usize, usize)> {
        let p = self.func(fid as usize);
        p.rest_reg.map(|r| (r as usize, p.rest_from()))
    }

    /// The Array of a rest parameter, of the arguments in the registers
    /// `at..at + argc` past the first `from`.
    #[cfg(jit_native)]
    fn rest_array_at(&mut self, at: usize, argc: usize, from: usize) -> Value {
        rest_array(&mut self.heap, self.obj_realm.is_empty(), &self.regs[at + from.min(argc)..at + argc])
    }

    /// Classify a derived constructor body for frame-free execution:
    /// - `1`: eligible AND `this_tdz` can be skipped (no `ThisCheck` at/before
    ///   the first `SuperCtor`, and no control-flow edge in `0..super_ip` can
    ///   jump past `super_ip`).
    /// - `2`: eligible with `this_tdz` tracked.
    /// - `3`: must run frame-backed (handlers, arrows, eval, `new.target`,
    ///   `arguments`, legacy fn props, generator/async).
    #[cfg(jit_native)]
    pub(crate) fn ctor_derived_ff(&mut self, fid: u32) -> u8 {
        let f = fid as usize;
        if let Some(&s) = self.ctor_derived_ff.get(f) {
            if s != 0 {
                return s;
            }
        }
        let mode = {
            let proto = self.func(f);
            if proto.is_generator
                || proto.is_async
                || (proto.rest_reg.is_some() && !crate::codegen::rest_array_entry_enabled())
                || proto.arguments_reg.is_some()
                || (crate::codegen::proto_has_handler_ops(proto)
                    && !crate::codegen::lazy_frame_free_opt(proto))
                || crate::codegen::proto_reads_legacy_fn_props(proto)
                || proto.code.iter().any(|op| {
                    matches!(
                        op,
                        Instr::LoadNewTarget { .. }
                            | Instr::MakeArrow { .. }
                            | Instr::DirectEval { .. }
                    )
                })
            {
                3u8
            } else {
                let first_super = proto.code.iter().position(|op| {
                    matches!(
                        op,
                        Instr::SuperCtor { .. } | Instr::SuperCtorSpread { .. }
                    )
                });
                let skip_tdz = match first_super {
                    Some(s) => {
                        let prefix_ok = proto.code[..s].iter().all(|op| {
                            if matches!(
                                op,
                                Instr::ThisCheck { .. }
                                    | Instr::Return { .. }
                                    | Instr::ReturnUndefined
                            ) {
                                return false;
                            }
                            crate::codegen::control_targets(op)
                                .into_iter()
                                .flatten()
                                .all(|t| (t as usize) <= s)
                        });
                        prefix_ok
                    }
                    None => false,
                };
                if skip_tdz { 1u8 } else { 2u8 }
            }
        };
        if self.ctor_derived_ff.len() <= f {
            self.ctor_derived_ff.resize(f + 1, 0);
        }
        self.ctor_derived_ff[f] = mode;
        mode
    }

    /// Execute a compiled derived class constructor frame-free over a fresh
    /// register window, tracking its state on `Vm::derived_ctor_stack` (rooted
    /// in `mark_roots`). Returns `None` with no side effect if the body is not
    /// eligible/compiled or bails at `ip == 0`; on a mid-body bail (`bail > 0`),
    /// materializes the exact `Frame` and finishes on the interpreter.
    #[cfg(jit_native)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn call_derived_ctor_windowed(
        &mut self,
        chain_slot: usize,
        entry_info: DerivedCtorChainEntry,
        this: Value,
        at: usize,
        argc: u16,
        new_target: Value,
    ) -> Option<Result<DerivedCtorOut, Thrown>> {
        let callee = entry_info.ctor_fn;
        let fid = entry_info.ctor_fid;
        let closure = entry_info.closure;
        let home_class = entry_info.target_val;
        if !self.jit_fused_ok()
            || self.jit_recurse_depth != 0
            || !self.pending_new_target.is_undefined()
            || self.pending_eval_frame
            || !self.closure_eval_scope.is_empty()
            || !self.obj_realm.is_empty()
            || !self.realm_global_objs.is_empty()
            || self.reentry_exhausted()
            || self.frames.is_empty()
        {
            return None;
        }
        let jit_epoch = self.jit.state_epoch();
        let (mode, entry) = if entry_info.cached_entry != 0
            && entry_info.cached_jit_epoch == jit_epoch
            && entry_info.cached_global_epoch == self.global_route_epoch
        {
            (
                entry_info.derived_ff_mode,
                entry_info.cached_entry as *const u8,
            )
        } else {
            if self.jit.fn_state(fid) != crate::codegen::FN_COMPILED
                || self.jit.cross_needs_frame(fid)
            {
                return None;
            }
            let mode = self.ctor_derived_ff(fid);
            if mode == 3 {
                return None;
            }
            if self.global_route_epoch != 0 {
                if !self.jit_globals_still_routable(fid) {
                    return None;
                }
                if !self.jit.cross_route_ok(fid, self.global_route_epoch) {
                    self.jit.refresh_cross_route_epoch(fid, self.global_route_epoch);
                }
            }
            let entry = {
                let jitfn = self.jit.get(fid)?;
                if jitfn.self_binding().is_some() {
                    return None;
                }
                jitfn.entry()
            };
            let cached = &mut self.derived_ctor_chain_cache[chain_slot];
            if cached.start_ci == entry_info.start_ci {
                cached.derived_ff_mode = mode;
                cached.cached_entry = entry as usize;
                cached.cached_jit_epoch = jit_epoch;
                cached.cached_global_epoch = self.global_route_epoch;
            }
            (mode, entry)
        };
        let (callee_regs, params) = {
            let proto = self.func(fid as usize);
            ((proto.reg_count as usize).max(1), proto.param_count as usize)
        };
        let win = self.regs.len();
        if self.regs_would_overflow(win + callee_regs) || win > u32::MAX as usize {
            return None;
        }
        let upvals_raw = if closure == crate::vm::NO_CLOSURE {
            0
        } else {
            self.resolve_upvals_raw(closure)
        };
        let callee_idx = callee.heap_index();
        let token = self.enter_tierc_activation(closure, callee_idx, true, upvals_raw)?;
        let tierc_stack_len = self.jit_tierc_activation_stack.len();
        let frame_depth = self.frames.len();
        self.regs
            .open_window(callee_regs, this, at, (argc as usize).min(params));
        self.bump_regs_hw(win + callee_regs);
        if let Some((r, from)) = self.rest_param(fid) {
            self.regs[win + r] = self.rest_array_at(at, argc as usize, from);
        }
        let this_tdz_skipped = mode == 1;
        let prev_tdz = if !this_tdz_skipped && this.is_heap() {
            let hi = this.heap_index();
            let had = self.this_tdz.contains(&hi);
            if !had {
                self.this_tdz.insert(hi);
            }
            had
        } else {
            true
        };
        if !self.derived_ctor_stack.push(crate::vm::DerivedCtorState {
            frame_depth,
            tierc_stack_len,
            new_target,
            home_class,
            this_obj: this,
            super_this_override: Value::UNDEFINED,
            callee_idx,
            super_done: 0,
            this_tdz_skipped: u8::from(this_tdz_skipped),
            has_private_names: u8::from(entry_info.has_private_names()),
            has_field_thunk: u8::from(entry_info.has_field_thunk()),
            _pad: 0,
        }) {
            self.leave_tierc_activation(token);
            self.regs.truncate(win);
            if !this_tdz_skipped && !prev_tdz && this.is_heap() {
                self.this_tdz.remove(&this.heap_index());
            }
            return None;
        }
        if self.heap.gc_requested() {
            self.maybe_gc();
        }
        let regs_ptr = unsafe { self.regs.as_mut_ptr().add(win) } as *mut u64;
        let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
        #[cfg(target_arch = "aarch64")]
let f = |a0: *mut u64, a1: *mut u32, a2: *mut core::ffi::c_void| -> u64 { #[allow(unused_unsafe)] unsafe { crate::codegen::a64::enter(entry as usize, [a0 as u64, a1 as u64, a2 as u64, 0, 0, 0, 0]) as u64 } };
#[cfg(not(target_arch = "aarch64"))]
let f: extern "efiapi" fn(*mut u64, *mut u32, *mut core::ffi::c_void) -> u64 =
            unsafe { core::mem::transmute(entry) };
        let mut bail: u32 = crate::codegen::NO_BAIL;
        self.run_loop_depth += 1;
        let bits = {
            let _prof = (self.run_loop_depth == 1)
                .then(|| crate::vm::prof::enter(crate::vm::prof::Phase::Jit));
            let route = self.route_run_begin();
            let r = f(regs_ptr, &mut bail as *mut u32, vm_ptr);
            self.route_run_end(route);
            r
        };
        self.run_loop_depth -= 1;
        let state = self.derived_ctor_stack.pop().expect("derived_ctor_stack underflow");
        self.leave_tierc_activation(token);
        if bail == crate::codegen::NO_BAIL {
            self.drop_lazy_handlers(win);
            self.regs.truncate(win);
            return Some(Ok(DerivedCtorOut {
                ret: Value::from_bits(bits),
                super_done: state.super_done != 0,
                super_this: state.super_this_override,
            }));
        }
        if let Some(tv) = self.pending_throw {
            if !self.has_lazy_handlers(win) {
                self.regs.truncate(win);
                return Some(Err(Thrown(self.throw_message(tv))));
            }
        } else if bail == 0 {
            self.drop_lazy_handlers(win);
            self.regs.truncate(win);
            if !this_tdz_skipped && !prev_tdz && this.is_heap() {
                self.this_tdz.remove(&this.heap_index());
            }
            return None;
        }
        Some(self.resume_frame_window_derived(callee, fid, closure, win, bail as usize, state))
    }

    /// Resume a frame-free derived constructor that bailed mid-body (`bail > 0`)
    /// or threw inside a lazy handler bracket by materializing its exact `Frame`
    /// (including `super_done`, `new_target`, `this_tdz`, `super_called`,
    /// `super_this`, and any deferred lazy handlers) over the existing window.
    #[cfg(jit_native)]
    #[cold]
    #[inline(never)]
    pub(crate) fn resume_frame_window_derived(
        &mut self,
        callee: Value,
        func_id: u32,
        closure: u32,
        win: usize,
        ip: usize,
        state: crate::vm::DerivedCtorState,
    ) -> Result<DerivedCtorOut, Thrown> {
        if self.frames.len() >= MAX_FRAMES {
            self.drop_lazy_handlers(win);
            if self.regs.len() > win {
                self.regs.truncate(win);
            }
            return Err(Thrown::from_static("RangeError: Maximum call stack size exceeded"));
        }
        if state.this_obj.is_heap() {
            let hi = state.this_obj.heap_index();
            if state.super_done == 0 && state.this_tdz_skipped != 0 {
                self.this_tdz.insert(hi);
            }
            if state.super_done != 0 {
                self.super_called.insert(hi);
                if state.super_this_override.is_heap() {
                    self.super_this.insert(hi, state.super_this_override);
                }
            }
        }
        let stop_depth = self.frames.len();
        self.frames.push(Frame {
            super_done: state.super_done != 0,
            args_obj: u32::MAX,
            eval_scope: u32::MAX,
            arg_win: u32::MAX,
            argc: 0,
            is_eval: false,
            construct_this: false,
            gen: u32::MAX,
            func: func_id,
            base: win,
            ip,
            ret_dst: 0,
            closure,
            handlers: Vec::new(),
            new_target: state.new_target,
            callee,
        });
        self.adopt_lazy_handlers(stop_depth);
        if !self.finish_lazy_throw(stop_depth) {
            if self.regs.len() > win {
                self.regs.truncate(win);
            }
            let tv = self.pending_throw.take().unwrap_or(Value::UNDEFINED);
            return Err(Thrown(self.throw_message(tv)));
        }
        let res = self.run_loop(stop_depth);
        if self.regs.len() > win {
            self.regs.truncate(win);
        }
        let ret = res?;
        let (super_done, super_this) = if state.this_obj.is_heap() {
            let hi = state.this_obj.heap_index();
            (
                state.super_done != 0 || self.super_called.contains(&hi),
                self.super_this
                    .get(&hi)
                    .copied()
                    .unwrap_or(state.super_this_override),
            )
        } else {
            (state.super_done != 0, state.super_this_override)
        };
        Ok(DerivedCtorOut {
            ret,
            super_done,
            super_this,
        })
    }

    #[cfg(jit_native)]
    #[inline(never)]
    fn super_collection_direct(
        &mut self,
        ctor: u32,
        obj: Value,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Option<Result<Value, Thrown>> {
        if ctor != self.array_ctor && argc != 0 && !self.get(base, arg_base).is_nullish() {
            return None;
        }
        if self.arr_proto == 0
            || !self.realm_ctor_main.is_empty()
            || (!self.pending_ctor_proto.is_empty()
                && self.pending_ctor_proto.contains_key(&obj.heap_index()))
        {
            return None;
        }
        let oidx = obj.heap_index();
        let (class, is_ctor) = match self.heap.get(oidx) {
            HeapObj::Object(m) => (m.class, m.is_ctor),
            _ => return None,
        };
        let sub_proto = if let Some(p) = self.proto_of.get_copied(oidx) {
            p
        } else if oidx == self.obj_proto {
            Value::NULL
        } else if let Some(cidx) = class {
            self.prototype_of(Value::heap(cidx)).unwrap_or_else(|| {
                if is_ctor && self.fn_proto != 0 {
                    Value::heap(self.fn_proto)
                } else if self.obj_proto != 0 {
                    Value::heap(self.obj_proto)
                } else {
                    Value::NULL
                }
            })
        } else if is_ctor && self.fn_proto != 0 {
            Value::heap(self.fn_proto)
        } else if self.obj_proto != 0 {
            Value::heap(self.obj_proto)
        } else {
            Value::NULL
        };
        if ctor != self.array_ctor {
            let empty = if ctor == self.set_ctor {
                HeapObj::Set(Vec::new())
            } else {
                HeapObj::Map { keys: Vec::new(), vals: Vec::new() }
            };
            self.heap.replace(oidx, empty);
            self.coll_index_invalidate(oidx);
            if sub_proto.is_heap() {
                self.proto_of.insert(oidx, sub_proto);
            }
            return Some(Ok(obj));
        }
        let mut virtual_len: Option<u32> = None;
        let items = if argc == 0 {
            Vec::new()
        } else if argc == 1 {
            let a0 = self.get(base, arg_base);
            if a0.is_number() {
                let (items, sparse) = match self.array_ctor_holes(a0.as_f64(), true) {
                    Ok(parts) => parts,
                    Err(err) => return Some(Err(err)),
                };
                virtual_len = sparse;
                items
            } else {
                let mut v = self.heap.take_arr_buf(1);
                v.push(a0);
                v
            }
        } else {
            let n = argc as usize;
            let mut v = if n <= crate::heap::ARR_POOL_MAX_CAP {
                self.heap.take_arr_buf(n)
            } else {
                Vec::with_capacity(n)
            };
            let start = base + arg_base as usize;
            if start + n <= self.regs.len() {
                v.extend_from_slice(&self.regs[start..start + n]);
            } else {
                for k in 0..argc {
                    v.push(self.get(base, arg_base + k));
                }
            }
            v
        };
        self.heap.replace(oidx, HeapObj::Array(items));
        if let Some(n) = virtual_len {
            self.array_js_len.insert(oidx, n);
        }
        if sub_proto.is_heap() {
            self.note_array_custom_proto(oidx, false);
            self.proto_of.insert(oidx, sub_proto);
        }
        Some(Ok(obj))
    }

    #[cfg(jit_native)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn super_parent_direct(
        &mut self,
        cval: Value,
        obj: Value,
        base: usize,
        ip: usize,
        arg_base: u16,
        argc: u16,
        new_target: Value,
    ) -> Option<Result<Value, Thrown>> {
        if !self.jit_enabled
            || !cval.is_heap()
            || !obj.is_heap()
            || !self.realm_global_objs.is_empty()
            || !self.obj_realm.is_empty()
        {
            return None;
        }
        // `class Sub extends Array` (or `Map`, `Set`): direct `super(...)` fast
        // path skipping `resolve_ctor_chain_cached`, `is_constructor`,
        // `arg_window`, `run_class_ctor`, `brand_builtin_subclass`, and
        // `object_get_prototype_of`.
        let ctor = cval.heap_index();
        if ctor != 0
            && (ctor == self.array_ctor || ctor == self.set_ctor || ctor == self.map_ctor)
            && crate::vm::array_subclass_super_fast_enabled()
        {
            if let Some(res) = self.super_collection_direct(ctor, obj, base, arg_base, argc) {
                return Some(res);
            }
        }
        let (chain_slot, entry) = self.resolve_ctor_chain_cached(cval.heap_index())?;
        if entry.kind == 3 {
            return None;
        }
        if entry.kind == 0 {
            if !self.pending_ctor_proto.is_empty()
                && self.pending_ctor_proto.contains_key(&obj.heap_index())
            {
                return None;
            }
            return Some(Ok(obj));
        }
        let target_val = entry.target_val;
        let derived = entry.kind == 2;
        // A base parent creates the instance, and reads a deferred
        // `newTarget.prototype` first: guest code, left to the general path.
        if !derived
            && !self.pending_ctor_proto.is_empty()
            && self.pending_ctor_proto.contains_key(&obj.heap_index())
        {
            return None;
        }
        let f = entry.ctor_fn;
        let (fid, closure) = (entry.ctor_fid, entry.closure);
        let had_super = if !derived {
            // A base parent's InitializeInstanceElements, at entry: its
            // brand, then its fields, before its constructor's parameters.
            if entry.has_private_names() {
                self.brand_instance(obj, target_val);
            }
            if entry.has_field_thunk() {
                if let Err(e) = self.run_field_thunk(obj, target_val) {
                    return Some(Err(e));
                }
            }
            false
        } else {
            // Try frame-free execution for compiled derived parents first!
            let at = base + arg_base as usize;
            if let Some(res) =
                self.call_derived_ctor_windowed(chain_slot, entry, obj, at, argc, new_target)
            {
                return Some(res.and_then(|out| {
                    if self.is_object_value(out.ret) {
                        Ok(out.ret)
                    } else if out.ret != Value::UNDEFINED {
                        Err(Thrown::from_static(
                            "TypeError: Derived constructors may only return object or undefined",
                        ))
                    } else if !out.super_done {
                        Err(Thrown::from_static(
                            "ReferenceError: Must call super constructor in derived class before returning from derived constructor",
                        ))
                    } else if out.super_this.is_heap() {
                        Ok(out.super_this)
                    } else {
                        Ok(obj)
                    }
                }));
            }
            // A derived parent's `this` is uninitialized until its own
            // `super(...)` completes.
            self.this_tdz.insert(obj.heap_index());
            self.super_called.remove(&obj.heap_index())
        };
        let ran = 'run: {
            if !derived {
                let at = base + arg_base as usize;
                if let Some(r) =
                    self.call_base_ctor_windowed(chain_slot, entry, obj, at, argc)
                {
                    break 'run r;
                }
            }
            // `new.target` goes through `super(...)` unchanged: the frame
            // pushed next takes it. When called from a frame-free derived ctor,
            // preserve the outer frame's IP rather than clobbering it with `ip + 1`.
            let caller_ip_next = if self.in_derived_ctor_framefree() {
                self.frames.last().map_or(0, |fr| fr.ip)
            } else {
                ip + 1
            };
            self.pending_new_target = new_target;
            if let Err(e) = self.setup_call(fid, closure, obj, base, arg_base, argc, 0, caller_ip_next, f) {
                self.pending_new_target = Value::UNDEFINED;
                break 'run Err(e);
            }
            let stop = self.frames.len() - 1;
            if self.jit.fn_state(fid) == crate::codegen::FN_COMPILED {
                if let Some(r) = self.frame_run_compiled(fid, stop) {
                    break 'run r;
                }
            }
            self.run_loop(stop)
        };
        let child_super_done = if derived {
            let done = self.super_called.contains(&obj.heap_index());
            if had_super {
                self.super_called.insert(obj.heap_index());
            }
            done
        } else {
            true
        };
        Some(ran.and_then(|r| {
            // As `run_class_ctor`: an object the body returns is the
            // instance; else (for derived) non-undefined or missing super()
            // throws; else what its own `super(...)` produced, else `obj`.
            if self.is_object_value(r) {
                Ok(r)
            } else if derived && r != Value::UNDEFINED {
                Err(Thrown::from_static(
                    "TypeError: Derived constructors may only return object or undefined",
                ))
            } else if derived && !child_super_done {
                Err(Thrown::from_static(
                    "ReferenceError: Must call super constructor in derived class before returning from derived constructor",
                ))
            } else if let Some(st) = self.super_this.get(&obj.heap_index()).copied() {
                Ok(st)
            } else {
                Ok(obj)
            }
        }))
    }

    /// Fast frame-free execution of a compiled base class constructor (`kind == 1`
    /// in [`DerivedCtorChainEntry`]), reusing the cached native entry pointer
    /// (`cached_entry` / `derived_ff_mode`) so `super()` chains skip repeated
    /// `ctor_body_framefree`, `jit.fn_state`, `jit.cross_entry`, and `func()` lookups.
    #[cfg(jit_native)]
    fn call_base_ctor_windowed(
        &mut self,
        chain_slot: usize,
        entry_info: DerivedCtorChainEntry,
        this: Value,
        at: usize,
        argc: u16,
    ) -> Option<Result<Value, Thrown>> {
        let callee = entry_info.ctor_fn;
        let fid = entry_info.ctor_fid;
        let closure = entry_info.closure;
        if !self.jit_fused_ok()
            || self.jit_recurse_depth != 0
            || !self.pending_new_target.is_undefined()
            || self.pending_eval_frame
            || !self.closure_eval_scope.is_empty()
            || !self.obj_realm.is_empty()
            || !self.realm_global_objs.is_empty()
            || self.reentry_exhausted()
            || self.frames.is_empty()
        {
            return None;
        }
        let jit_epoch = self.jit.state_epoch();
        let entry = if entry_info.cached_entry != 0
            && entry_info.derived_ff_mode == 1
            && entry_info.cached_jit_epoch == jit_epoch
            && entry_info.cached_global_epoch == self.global_route_epoch
        {
            entry_info.cached_entry as *const u8
        } else {
            if entry_info.derived_ff_mode == 3
                && entry_info.cached_jit_epoch == jit_epoch
                && entry_info.cached_global_epoch == self.global_route_epoch
            {
                return None;
            }
            if !self.ctor_body_framefree(fid)
                || self.jit.fn_state(fid) != crate::codegen::FN_COMPILED
            {
                return None;
            }
            {
                let proto = self.func(fid as usize);
                if proto.arguments_reg.is_some() {
                    let cached = &mut self.derived_ctor_chain_cache[chain_slot];
                    if cached.start_ci == entry_info.start_ci {
                        cached.derived_ff_mode = 3;
                        cached.cached_jit_epoch = jit_epoch;
                        cached.cached_global_epoch = self.global_route_epoch;
                    }
                    return None;
                }
            }
            if self.global_route_epoch != 0 {
                if !self.jit_globals_still_routable(fid) {
                    return None;
                }
                if !self.jit.cross_route_ok(fid, self.global_route_epoch) {
                    self.jit.refresh_cross_route_epoch(fid, self.global_route_epoch);
                }
            }
            let Some((e, _, _, _)) = self.jit.cross_entry_lane(fid) else {
                // Fall back to `call_compiled_windowed` for int-tier bodies.
                return self.call_compiled_windowed(
                    callee,
                    this,
                    WinArgs::Regs { at, argc },
                    fid,
                    closure,
                );
            };
            let cached = &mut self.derived_ctor_chain_cache[chain_slot];
            if cached.start_ci == entry_info.start_ci {
                cached.derived_ff_mode = 1;
                cached.cached_entry = e as usize;
                cached.cached_jit_epoch = jit_epoch;
                cached.cached_global_epoch = self.global_route_epoch;
            }
            e
        };
        let (callee_regs, params) = {
            let proto = self.func(fid as usize);
            ((proto.reg_count as usize).max(1), proto.param_count as usize)
        };
        let win = self.regs.len();
        if self.regs_would_overflow(win + callee_regs) || win > u32::MAX as usize {
            return None;
        }
        let upvals_raw = if closure == crate::vm::NO_CLOSURE {
            0
        } else {
            self.resolve_upvals_raw(closure)
        };
        let token = self.enter_tierc_activation(closure, callee.heap_index(), true, upvals_raw)?;
        self.regs
            .open_window(callee_regs, this, at, (argc as usize).min(params));
        self.bump_regs_hw(win + callee_regs);
        if let Some((r, from)) = self.rest_param(fid) {
            self.regs[win + r] = self.rest_array_at(at, argc as usize, from);
        }
        if self.heap.gc_requested() {
            self.maybe_gc();
        }
        let regs_ptr = unsafe { self.regs.as_mut_ptr().add(win) } as *mut u64;
        let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
        #[cfg(target_arch = "aarch64")]
let f = |a0: *mut u64, a1: *mut u32, a2: *mut core::ffi::c_void| -> u64 { #[allow(unused_unsafe)] unsafe { crate::codegen::a64::enter(entry as usize, [a0 as u64, a1 as u64, a2 as u64, 0, 0, 0, 0]) as u64 } };
#[cfg(not(target_arch = "aarch64"))]
let f: extern "efiapi" fn(*mut u64, *mut u32, *mut core::ffi::c_void) -> u64 =
            unsafe { core::mem::transmute(entry) };
        let mut bail: u32 = crate::codegen::NO_BAIL;
        self.run_loop_depth += 1;
        let bits = {
            let _prof = (self.run_loop_depth == 1)
                .then(|| crate::vm::prof::enter(crate::vm::prof::Phase::Jit));
            let route = self.route_run_begin();
            let r = f(regs_ptr, &mut bail as *mut u32, vm_ptr);
            self.route_run_end(route);
            r
        };
        self.run_loop_depth -= 1;
        self.leave_tierc_activation(token);
        if bail == crate::codegen::NO_BAIL {
            self.drop_lazy_handlers(win);
            self.regs.truncate(win);
            return Some(Ok(Value::from_bits(bits)));
        }
        if let Some(tv) = self.pending_throw {
            if !self.has_lazy_handlers(win) {
                self.regs.truncate(win);
                return Some(Err(Thrown(self.throw_message(tv))));
            }
        } else if bail == 0 {
            self.drop_lazy_handlers(win);
            self.regs.truncate(win);
            return None;
        }
        Some(self.finish_compiled_windowed(
            callee,
            fid,
            closure,
            WINDOWED_BAILED,
            ((bail as u64) << 32) | (win as u64),
        ))
    }

    /// Whether a constructor function's body can be run frame-free by `new`:
    /// nothing in it can observe the frame's `new.target` (a `new.target`
    /// read, an arrow that captures it, a direct `eval`). Scanned once per
    /// function (`ctor_framefree`).
    #[cfg(jit_native)]
    pub(crate) fn ctor_body_framefree(&mut self, fid: u32) -> bool {
        let f = fid as usize;
        if let Some(&s) = self.ctor_framefree.get(f) {
            if s != 0 {
                return s == 1;
            }
        }
        let ok = !self.func(f).code.iter().any(|op| {
            matches!(
                op,
                Instr::LoadNewTarget { .. } | Instr::MakeArrow { .. } | Instr::DirectEval { .. }
            )
        });
        if self.ctor_framefree.len() <= f {
            self.ctor_framefree.resize(f + 1, 0);
        }
        self.ctor_framefree[f] = if ok { 1 } else { 2 };
        ok
    }

    /// Call the compiled function `callee` frame-free: its body run over a
    /// fresh register window at the top of the file, under an activation
    /// that names its closure, exactly as a compiled caller's native
    /// cross-call runs it (`jit_cross_call_impl`), with `this` already bound
    /// by the caller. `None`, with nothing done, unless every condition of
    /// that call holds here: a body with a frame-free entry (Tier C with no
    /// handler ops, or the int tier's), no `arguments` object to build, not a
    /// construction or an eval frame, no direct-eval scope and no second
    /// realm alive, its direct global routes intact. A bail past the entry
    /// finishes the activation on the interpreter over the same window.
    ///
    /// Without this a promise reaction, a `Map.prototype.forEach` callback, a
    /// `replace` function, a getter read by a builtin, and every other call
    /// a builtin makes paid a `Frame` push and pop and `try_run_jit`'s
    /// frame-backed entry around a body that needs none of it.
    #[cfg(jit_native)]
    #[inline(always)]
    pub(crate) fn call_compiled_windowed(
        &mut self,
        callee: Value,
        this: Value,
        args: WinArgs<'_>,
        fid: u32,
        closure: u32,
    ) -> Option<Result<Value, Thrown>> {
        self.call_windowed_with_handler(callee, this, args, fid, closure, None)
    }

    /// Only dispatch knows the unwind boundary. When its caller will catch
    /// the pending value, no host-visible error string is needed.
    #[cfg(jit_native)]
    #[inline(always)]
    pub(crate) fn call_windowed_with_handler(
        &mut self,
        callee: Value,
        this: Value,
        args: WinArgs<'_>,
        fid: u32,
        closure: u32,
        stop: Option<usize>,
    ) -> Option<Result<Value, Thrown>> {
        // The run reports in two registers; only a throw or a resumed bail
        // builds a `Result` out of line. Returned as the 24-byte
        // `Option<Result>` it was, the result went through a stack slot that
        // the caller re-read with one 16-byte load over the callee's two
        // 8-byte stores, which the CPU cannot forward: a stall on every
        // compiled call a builtin or getter made (6% of class-features).
        //
        // Which holds only while this wrapper is part of its caller and the
        // run is not part of it: left to the inliner, the run (one caller)
        // was folded in here, the whole became too large for the callers,
        // and the `Option<Result>` was back in memory between the two (3% of
        // a `replace` with a function: 52 of 1,684 samples on that load).
        let (kind, bits) = self.call_compiled_windowed_raw(callee, this, args, fid, closure);
        match kind {
            WINDOWED_DONE => Some(Ok(Value::from_bits(bits))),
            WINDOWED_NOT_RUN => None,
            WINDOWED_THREW if stop.is_some_and(|depth| self.handler_within(depth)) => {
                Some(Err(Thrown(String::new())))
            }
            _ => Some(self.finish_compiled_windowed(callee, fid, closure, kind, bits)),
        }
    }

    /// The result of a windowed run that threw or bailed past its entry
    /// (`call_compiled_windowed_raw`'s `WINDOWED_THREW` / `WINDOWED_BAILED`).
    #[cfg(jit_native)]
    #[cold]
    #[inline(never)]
    pub(crate) fn finish_compiled_windowed(
        &mut self,
        callee: Value,
        fid: u32,
        closure: u32,
        kind: u32,
        bits: u64,
    ) -> Result<Value, Thrown> {
        if kind == WINDOWED_THREW {
            return Err(Thrown(self.throw_message(Value::from_bits(bits))));
        }
        // A guard bail past the entry: native code already ran `[0, bail)`,
        // so the activation resumes there over the same window.
        let (bail, win) = ((bits >> 32) as usize, (bits & 0xFFFF_FFFF) as usize);
        let resumed = self.resume_frame_window(callee, fid, closure, win, bail);
        // The resumed frame's pop releases the window; a resume refused at
        // the frame limit never pushed one.
        if self.regs.len() > win {
            self.regs.truncate(win);
        }
        resumed
    }

    /// [`Vm::call_compiled_windowed`]'s run, as `(kind, bits)`: the value's
    /// bits for `WINDOWED_DONE`, the thrown value's for `WINDOWED_THREW`,
    /// `bail << 32 | window` for `WINDOWED_BAILED`, nothing for
    /// `WINDOWED_NOT_RUN` (nothing done).
    #[cfg(jit_native)]
    #[inline(never)]
    fn call_compiled_windowed_raw(
        &mut self,
        callee: Value,
        this: Value,
        args: WinArgs<'_>,
        fid: u32,
        closure: u32,
    ) -> (u32, u64) {
        const NOT_RUN: (u32, u64) = (WINDOWED_NOT_RUN, 0);
        if self.jit.fn_state(fid) != crate::codegen::FN_COMPILED
            || !self.jit_fused_ok()
            || self.jit_recurse_depth != 0
            || !self.pending_new_target.is_undefined()
            || self.pending_eval_frame
            || !self.closure_eval_scope.is_empty()
            || !self.obj_realm.is_empty()
            || !self.realm_global_objs.is_empty()
            // The cap on native re-entry is `run_loop`'s to raise.
            || self.reentry_exhausted()
        {
            return NOT_RUN;
        }
        // A frame-free activation always has a frame under it: the compiled
        // caller's, or the frame of the code that called the builtin. The
        // helpers a Tier C body calls rely on that (a frame call records the
        // caller's resume point in the top frame). A job or a timer callback
        // the host runs has none, and takes a frame of its own. An int-tier
        // body calls no helper but its own self-call, which pushes the frames
        // it needs (`jit_self_call_impl`, `jit_self_call_at_impl`), so the
        // host's jobs run it frame-free too: a promise reaction's callback.
        let frameless = self.frames.is_empty();
        if frameless && !job_int_window_enabled() {
            return NOT_RUN;
        }
        // A Tier C body's frame-free entry, run under an activation; or an
        // int-tier body, which needs neither a frame nor an activation and
        // only its self-binding rechecked (`try_run_jit`).
        let (entry, activate) = match self.jit.cross_entry(fid) {
            Some((entry, _, _, _)) if !frameless => (entry, true),
            _ => {
                let Some(body) = self.jit.int_body(fid) else {
                    return NOT_RUN;
                };
                let rebound = body.self_binding().is_some_and(|(slot, expect)| {
                    self.globals.get(slot as usize).map(|v| v.bits()) != Some(expect)
                });
                if rebound {
                    return NOT_RUN;
                }
                (body.entry(), false)
            }
        };
        let (callee_regs, params) = {
            let proto = self.func(fid as usize);
            if proto.arguments_reg.is_some() || (proto.rest_reg.is_some() && !activate) {
                return NOT_RUN;
            }
            ((proto.reg_count as usize).max(1), proto.param_count as usize)
        };
        if self.global_route_epoch != 0 {
            if !self.jit_globals_still_routable(fid) {
                return NOT_RUN;
            }
            // Proved for this epoch: say so in the function's call record,
            // as the cross-call helper does after the same proof
            // (`jit_cross_call_impl`). The native call stub compares that
            // record's epoch with the VM's and declines on a difference, and
            // only that helper brought it up to date. A function compiled
            // before the epoch last moved (the Node layer defines `process`,
            // `URL`, the timers, ... as it starts) and reached only this way
            // afterwards (a getter, a method called through `call`, a parent
            // constructor) was declined by every stub from then on, and each
            // call of it went through the runtime: a quarter of a million
            // getter reads a document in defuddle.
            if !self.jit.cross_route_ok(fid, self.global_route_epoch) {
                self.jit.refresh_cross_route_epoch(fid, self.global_route_epoch);
            }
        }
        let win = self.regs.len();
        // `win` rides in 32 bits of a bailed run's report.
        if self.regs_would_overflow(win + callee_regs) || win > u32::MAX as usize {
            return NOT_RUN;
        }
        // A full activation stack declines before any effect. An int-tier
        // body has no activation to name its callee, and no frame: the
        // callee is kept on the host root stack while its body runs (a
        // getter can delete the property that was the only reference to it).
        let rooted = self.host_result_roots.len();
        let token = if activate {
            let upvals_raw = self.resolve_upvals_raw(closure);
            let Some(token) = self.enter_tierc_activation(closure, callee.heap_index(), true, upvals_raw) else {
                return NOT_RUN;
            };
            Some(token)
        } else {
            self.host_result_roots.push(callee);
            None
        };
        // The whole window `undefined`, as a frame push leaves it.
        self.regs.resize(win + callee_regs, Value::UNDEFINED);
        self.bump_regs_hw(win + callee_regs);
        self.regs[win] = this;
        match args {
            WinArgs::Slice(args) => {
                let n = args.len().min(params);
                for (i, &arg) in args[..n].iter().enumerate() {
                    self.regs[win + 1 + i] = arg;
                }
                if let Some((r, from)) = self.rest_param(fid) {
                    let list = args.get(from..).unwrap_or(&[]);
                    self.regs[win + r] = rest_array(&mut self.heap, self.obj_realm.is_empty(), list);
                }
            }
            // The caller's window is below `win`, in the same pinned file.
            WinArgs::Regs { at, argc } => {
                for i in 0..(argc as usize).min(params) {
                    self.regs[win + 1 + i] = self.regs[at + i];
                }
                if let Some((r, from)) = self.rest_param(fid) {
                    self.regs[win + r] = self.rest_array_at(at, argc as usize, from);
                }
            }
        }
        // The loop's safe point at a frame transition. The arguments are in
        // the window and the callee and its closure are the activation's
        // roots (an int-tier body's callee is on the host root stack); the
        // collector moves nothing, so `upvals_raw` stays good.
        self.maybe_gc();
        let regs_ptr = unsafe { self.regs.as_mut_ptr().add(win) } as *mut u64;
        let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
        // SAFETY: `entry` is `fid`'s Tier C win64 code `(regs, bail, vm) ->
        // bits` (mapped once, and parked rather than freed if the body is
        // evicted); the window has `callee_regs` valid slots in the pinned
        // register file; `vm_ptr` is valid for the call.
        #[cfg(target_arch = "aarch64")]
let f = |a0: *mut u64, a1: *mut u32, a2: *mut core::ffi::c_void| -> u64 { #[allow(unused_unsafe)] unsafe { crate::codegen::a64::enter(entry as usize, [a0 as u64, a1 as u64, a2 as u64, 0, 0, 0, 0]) as u64 } };
#[cfg(not(target_arch = "aarch64"))]
let f: extern "efiapi" fn(*mut u64, *mut u32, *mut core::ffi::c_void) -> u64 =
            unsafe { core::mem::transmute(entry) };
        let mut bail: u32 = crate::codegen::NO_BAIL;
        // A Rust-stack re-entry like a nested `run_loop`, charged like one.
        self.run_loop_depth += 1;
        let bits = {
            let _prof = (self.run_loop_depth == 1)
                .then(|| crate::vm::prof::enter(crate::vm::prof::Phase::Jit));
            let route = self.route_run_begin();
            let r = f(regs_ptr, &mut bail as *mut u32, vm_ptr);
            self.route_run_end(route);
            r
        };
        self.run_loop_depth -= 1;
        if let Some(token) = token {
            self.leave_tierc_activation(token);
        }
        self.host_result_roots.truncate(rooted);
        if bail == crate::codegen::NO_BAIL {
            self.regs.truncate(win);
            return (WINDOWED_DONE, bits);
        }
        if let Some(tv) = self.pending_throw {
            // A callee of the native body threw: unwind, never resume. The
            // activation had no frame, so no handler of its own.
            self.regs.truncate(win);
            return (WINDOWED_THREW, tv.bits());
        }
        if bail == 0 {
            // Nothing ran: the ordinary call starts this activation again.
            self.regs.truncate(win);
            return NOT_RUN;
        }
        // A guard bail past the entry: `finish_compiled_windowed` resumes the
        // activation at `bail` over the same window.
        (WINDOWED_BAILED, (bail as u64) << 32 | win as u64)
    }

    /// Run the frame `call_value_plain_body` just pushed for `fid` (at
    /// `stop`) on its compiled whole-function body, as the interpreter loop
    /// does at a frame's first instruction but without entering the loop: a
    /// return pops the frame as `Return` does, a bail resumes the interpreter
    /// at the bail instruction in that frame, and a throw unwinds from it as
    /// `run_loop` does. `None`, with nothing done, when the loop's own
    /// conditions for entering the body do not hold or the body is not
    /// compiled yet (the loop counts the call and compiles it).
    ///
    /// A builtin that calls a compiled function (a promise reaction, a sort
    /// comparator, an array callback that captures) paid for `run_loop` and
    /// the dispatch function's entry around every call only to reach this
    /// same native entry: a fifth of a reaction job.
    #[cfg(jit_native)]
    #[inline]
    fn frame_run_compiled(&mut self, fid: u32, stop: usize) -> Option<Result<Value, Thrown>> {
        if !self.jit_enabled
            || self.jit_recurse_depth != 0
            || self.jit.get(fid).is_none()
            || !self.jit_func_eligible(fid)
            // The cap on native re-entry is `run_loop`'s to raise.
            || self.reentry_exhausted()
        {
            return None;
        }
        // The loop's safe point at a frame transition: the arguments are in
        // the new frame's window.
        self.maybe_gc();
        let base = self.frames[stop].base;
        // A Rust-stack re-entry like a nested `run_loop`, charged like one.
        self.run_loop_depth += 1;
        let ran = self.try_run_jit(fid, base);
        self.run_loop_depth -= 1;
        let (v, bail) = ran?;
        if bail == crate::codegen::NO_BAIL {
            let _ = self.pop_frame_with(v, stop);
            return Some(Ok(v));
        }
        let top = self.frames.len() - 1;
        self.frames[top].ip = bail as usize;
        if let Some(tv) = self.pending_throw {
            // A callee of the native body threw: `run_loop`'s own unwind for
            // a throw out of its frame.
            if self.unwind_to_handler(tv, stop) {
                self.pending_throw = None;
                return Some(self.run_loop(stop));
            }
            return Some(Err(Thrown(self.throw_message(tv))));
        }
        if bail == 0 {
            // Nothing ran: the loop's first instruction is this frame's.
            return None;
        }
        Some(self.run_loop(stop))
    }

    /// The target, `this` and arguments a call of the bound function `f` with
    /// `args` reaches, through every level of a bind-of-bind chain (see the
    /// call in `call_value`). `None` where the allocator refuses the list.
    pub(crate) fn unwrap_bound_call(&self, f: Value, args: &[Value]) -> Option<(Value, Value, Vec<Value>)> {
        let mut levels: Vec<&[Value]> = Vec::new();
        let (mut target, mut this) = (f, Value::UNDEFINED);
        while target.is_heap() {
            match self.heap.get(target.heap_index()) {
                HeapObj::Bound {
                    target: t,
                    this: th,
                    args: bargs,
                } => {
                    levels.push(bargs);
                    this = *th;
                    target = *t;
                }
                _ => break,
            }
        }
        let n = levels.iter().map(|b| b.len()).sum::<usize>() + args.len();
        let mut all = Vec::new();
        all.try_reserve_exact(n).ok()?;
        for bargs in levels.iter().rev() {
            all.extend_from_slice(bargs);
        }
        all.extend_from_slice(args);
        Some((target, this, all))
    }

    /// Resume `callee`'s activation on the interpreter at bytecode `ip`, over
    /// the register window already populated at `base` — the continuation of
    /// a native callback entry that bailed mid-body (see
    /// `invoke_cb_windowed`). The window holds `this`, the arguments and every
    /// register the native code materialised up to `ip`, so no prologue runs:
    /// no `this` binding, no argument copy, no `arguments` object (the native
    /// entry never compiles a callback that materialises one). Realm context
    /// is installed as `call_value_plain` installs it.
    #[cfg(jit_native)]
    pub(crate) fn resume_frame_window(
        &mut self,
        callee: Value,
        func_id: u32,
        closure: u32,
        base: usize,
        ip: usize,
    ) -> Result<Value, Thrown> {
        if self.realm_global_objs.is_empty() {
            return self.resume_frame_window_body(callee, func_id, closure, base, ip);
        }
        let caller_native_realm = self.native_callee_realm.take();
        let caller_active_realm = self.active_realm;
        let callee_realm = self.get_function_realm(callee);
        self.active_realm = self.realm_global_obj(callee_realm);
        let result = self.resume_frame_window_body(callee, func_id, closure, base, ip);
        self.active_realm = caller_active_realm;
        self.native_callee_realm = caller_native_realm;
        result
    }

    #[cfg(jit_native)]
    fn resume_frame_window_body(
        &mut self,
        callee: Value,
        func_id: u32,
        closure: u32,
        base: usize,
        ip: usize,
    ) -> Result<Value, Thrown> {
        if self.frames.len() >= MAX_FRAMES {
            self.drop_lazy_handlers(base);
            return Err(Thrown::from_static("RangeError: Maximum call stack size exceeded"));
        }
        let stop_depth = self.frames.len();
        let new_target = std::mem::replace(&mut self.pending_new_target, Value::UNDEFINED);
        let is_eval = std::mem::take(&mut self.pending_eval_frame);
        self.frames.push(Frame {
            super_done: false,
            args_obj: u32::MAX,
            eval_scope: u32::MAX,
            arg_win: u32::MAX,
            argc: 0,
            is_eval,
            construct_this: false,
            gen: u32::MAX,
            func: func_id,
            base,
            ip,
            ret_dst: 0,
            closure,
            handlers: Vec::new(),
            new_target,
            callee,
        });
        self.adopt_lazy_handlers(stop_depth);
        if !self.finish_lazy_throw(stop_depth) {
            let tv = self.pending_throw.take().unwrap_or(Value::UNDEFINED);
            return Err(Thrown(self.throw_message(tv)));
        }
        self.run_loop(stop_depth)
    }

    /// Bind each named top-level function to its reserved global slot as a
    /// heap function object, so `Call` of a global resolves correctly. The
    /// compiler marks function-name globals; here we fill them.
    pub(crate) fn hoist_functions(&mut self) {
        for (id, f) in self.program.functions.iter().enumerate() {
            if let Some(slot) = function_global_slot(f) {
                let v = Value::heap(self.heap.alloc(HeapObj::Func(id as u32)));
                if (slot as usize) < self.globals.len() {
                    self.globals[slot as usize] = v;
                    self.bump_global_gen(slot);
                }
            }
        }
    }

    /// Hand out the next slot of the run-time global pool (see `EVAL_POOL`),
    /// seeded with `seed`. A JIT build reserved the pool's capacity at boot,
    /// so there the pushes below never reallocate `globals` / `global_gens`
    /// (the JIT pins both); the profiles without a JIT may grow them (see
    /// `EVAL_POOL_RESERVE`). `what` names the consumer in the exhaustion error.
    pub(crate) fn alloc_global_pool_slot(
        &mut self,
        seed: Value,
        what: &str,
    ) -> Result<u32, Thrown> {
        let cap = self.program.global_count as usize + FIELD_POOL + EVAL_POOL;
        let s = self.eval_global_next as usize;
        if s >= cap {
            return Err(Thrown(format!(
                "RangeError: too many global bindings: the {EVAL_POOL}-slot pool for \
                 {what} is exhausted"
            )));
        }
        debug_assert_eq!(self.globals.len(), s);
        #[cfg(jit_native)]
        debug_assert!(s < self.globals.capacity() && s < self.global_gens.capacity());
        self.globals.push(seed);
        self.global_gens.push(0);
        self.eval_global_next += 1;
        self.bump_global_gen(s as u32);
        Ok(s as u32)
    }

    /// Resolve a global NAME referenced inside an `eval` to a live global slot.
    /// Names already in the compile-time program reuse their slot; genuinely new
    /// names (sloppy `x = 1`, `var x`, hoisted fns, or builtins the program never
    /// named) draw a fresh EVAL_POOL slot, seeded UNINITIALIZED so a read before a
    /// write is a ReferenceError (matching sloppy global-scope semantics).
    /// Get-or-create the live global slot for `name` in ShadowRealm `rid`'s
    /// own binding table (fresh slots start UNINITIALIZED). For a
    /// `$262.createRealm()` child (rid = its global object's heap index) a fresh
    /// slot is SEEDED from the child global object's own property — the facade
    /// intrinsics (`Object`, `TypeError`, the realm's own `eval`/`Function`) and
    /// any value main-realm code put there (`other.x = 1`) — falling back to the
    /// shared main-realm builtin (stage-1: intrinsics without realm identity),
    /// else UNINITIALIZED (a read before any write is a ReferenceError).
    pub(crate) fn realm_global_slot(&mut self, rid: u32, name: &str) -> Result<u32, Thrown> {
        if let Some(&s) = self
            .realm_globals
            .iter()
            .find(|&&(r, _)| r == rid)
            .and_then(|(_, m)| m.get(name))
        {
            return Ok(s);
        }
        let seed = if self.realm_global_objs.contains_key(&rid) {
            let own = match self.heap.get(rid) {
                HeapObj::Object(m) => m.get(name),
                _ => None,
            };
            match own {
                Some(v) => v,
                None => match self.builtin_globals.get(name) {
                    Some(&b) => Value::heap(b),
                    None => Value::UNINITIALIZED,
                },
            }
        } else {
            Value::UNINITIALIZED
        };
        let s = self.alloc_global_pool_slot(seed, "ShadowRealm global names")?;
        self.pool_slot_names
            .insert(s, crate::vm::PoolSlotName::Realm(name.into()));
        if let Some((_, m)) = self.realm_globals.iter_mut().find(|(r, _)| *r == rid) {
            m.insert(name.to_string(), s);
        } else {
            let mut m = rustc_hash::FxHashMap::default();
            m.insert(name.to_string(), s);
            self.realm_globals.push((rid, m));
        }
        Ok(s)
    }

    pub(crate) fn eval_global_slot(&mut self, name: &str) -> Result<u32, Thrown> {
        // Code evaluating inside a ShadowRealm binds NON-BUILTIN names to the
        // realm's OWN slot table — its `var x` never collides with (or sees)
        // the incubating realm's `x`. Builtins stay shared (single-intrinsics
        // model; per-realm intrinsics are a separate feature).
        if let Some(rid) = self.active_realm {
            // A $262.createRealm child binds EVERY name (builtins included) in
            // its own table — `realm_global_slot` seeds fresh slots from the
            // child's global object, so `TypeError` resolves to the CHILD's
            // facade constructor and `var x` lands on the child global.
            if self.realm_global_objs.contains_key(&rid) {
                return self.realm_global_slot(rid, name);
            }
            if !self.builtin_globals.contains_key(name) {
                return self.realm_global_slot(rid, name);
            }
        }
        if let Some(i) = self.main_global_pos(name) {
            return Ok(i as u32);
        }
        if let Some(&s) = self.eval_global_map.get(name) {
            return Ok(s);
        }
        // A builtin the main program never referenced still resolves in eval'd
        // code (`eval("new RangeError()")`, `eval("Object.keys(x)")`): seed the
        // fresh slot with the builtin value rather than the never-declared
        // sentinel. A genuinely-undeclared name stays UNINITIALIZED → ReferenceError.
        //
        // Only while the global object's binding IS still that builtin. A
        // program that replaced it (`globalThis.print = f`, a getter defined
        // over it) holds the replacement as an own property, and one that
        // deleted it holds nothing: either way the slot starts UNINITIALIZED,
        // and a read falls back to the global object exactly as for any other
        // name (`get_prop` of the own property; the builtin table, which
        // respects the deletion; else a ReferenceError). Seeding the builtin
        // there made eval and `new Function` code call the original `print`
        // after the program had silenced it, and see a deleted builtin.
        let builtin = self.builtin_globals.get(name).copied();
        let replaced = builtin.is_some()
            && (self.deleted_globals.contains(name)
                || (self.global_this != 0
                    && matches!(
                        self.heap.get(self.global_this),
                        HeapObj::Object(m) if m.pos(name).is_some()
                    )));
        let seed = match builtin {
            Some(v) if !replaced => Value::heap(v),
            _ => Value::UNINITIALIZED,
        };
        // A plain {w, e, c} data property the global object already holds
        // (`globalThis.d = v` before any code named `d`) moves into the new
        // slot, which presents exactly that descriptor: every read and write
        // of `d` from the code being compiled is then a slot access, in every
        // tier, instead of the global-object fallback. Anything else (an
        // accessor, other attributes, a ShadowRealm's binding, a replaced
        // builtin, whose slot presents the builtin's descriptor) stays put.
        let migrate = seed.is_uninitialized()
            && builtin.is_none()
            && self.active_realm.is_none()
            && self.global_this != 0
            && matches!(
                self.heap.get(self.global_this),
                HeapObj::Object(m) if m.pos(name).is_some_and(|i| {
                    let a = m.attr_at(i);
                    !a.accessor && a.writable && a.enumerable && a.configurable
                })
            );
        // Allocate first: an exhausted pool must leave the property where it is.
        let s = self.alloc_global_pool_slot(seed, "global names introduced by eval")?;
        if migrate {
            if let HeapObj::Object(m) = self.heap.get_mut(self.global_this) {
                if let Some(v) = m.get(name) {
                    m.remove(name);
                    self.globals[s as usize] = v;
                }
            }
            self.heap.bump_version(self.global_this);
            self.bump_global_gen(s);
        }
        self.eval_global_map.insert(name.to_string(), s);
        self.eval_global_names.insert(s, name.to_string());
        Ok(s)
    }

    /// Parse, compile, and run an `eval` code string (indirect eval — global,
    /// sloppy scope), returning its completion value. ADDITIVE: the broader suite
    /// never reaches this (calling `eval` previously threw ReferenceError), so it
    /// cannot regress non-eval programs. Classes inside eval are supported via the
    /// `eval_classes` runtime class table (class-id operands re-indexed like funcs).
    /// The NAME behind a global slot: a main-program global, or an
    /// EVAL_POOL slot recorded in eval_global_map.
    pub(crate) fn global_slot_name(&self, idx: u32) -> Option<String> {
        self.global_slot_name_ref(idx).map(str::to_string)
    }

    /// [`Vm::global_slot_name`] without the copy.
    #[inline]
    pub(crate) fn global_slot_name_ref(&self, idx: u32) -> Option<&str> {
        match self.program.global_names.get(idx as usize) {
            Some(name) => Some(name),
            None => self.eval_global_names.get(&idx).map(String::as_str),
        }
    }

    /// The main program's slot for `name` (its first position in
    /// `program.global_names`), in one lookup.
    #[inline]
    pub(crate) fn main_global_pos(&self, name: &str) -> Option<usize> {
        self.main_global_index.get(name).map(|&i| i as usize)
    }

    /// The global SLOT behind a name — the inverse of `global_slot_name`. Main-program
    /// compile-time names first, then bindings a later script/eval introduced.
    pub(crate) fn global_slot_of_name(&self, name: &str) -> Option<u32> {
        if let Some(i) = self.main_global_pos(name) {
            return Some(i as u32);
        }
        self.eval_global_map.get(name).copied()
    }

    /// The own-property descriptor a SLOT-BACKED global binding PRESENTS as, when the
    /// global object has no real `ObjMap` entry for it yet. `None` when the name is not
    /// a live global binding at all.
    ///
    /// The global object's properties and the global slots are two views of one thing,
    /// and this is the conversion between them. Both consumers need it:
    ///
    /// * `object_get_own_property_descriptor`, to report a binding that lives only in a
    ///   slot;
    /// * `object_define_property`, to MATERIALIZE that binding before applying a partial
    ///   descriptor on top of it. Without the materialization step,
    ///   `Object.defineProperty(globalThis, "foo", {writable: false})` on the live
    ///   binding `foo = 1` created a fresh property with NO value — so `foo` read
    ///   `undefined` where node reads `1`, and the property lost its enumerability
    ///   (staging/sm/Proxy/regress-bug1037770). Latent while `LoadGlobal` still read
    ///   the raw slot; live once it routes through the real own descriptor.
    ///
    /// The three classifications, which is why this is one function and not three:
    /// a SCRIPT-declared `var`/function binding is `{writable, enumerable,
    /// NON-configurable}`; an IMPLICIT global (sloppy assignment to an undeclared name)
    /// and an `eval`-declared `var`/function are CreateDataProperty-shaped —
    /// `{writable, enumerable, configurable}`; a BUILT-IN is `{writable,
    /// non-enumerable, configurable}`; and `NaN`/`Infinity`/`undefined` are frozen.
    pub(crate) fn global_slot_binding_descriptor(
        &self,
        key: &str,
    ) -> Option<(Value, crate::heap::PropAttr)> {
        if self.global_this == 0 {
            return None;
        }
        let v = self.global_by_name(key)?;
        // The slot behind the name: the main program's, else one a later
        // script or eval introduced (`eval_global_map`).
        let named = self.main_global_pos(key);
        let pool = if named.is_none() {
            self.eval_global_map.get(key).copied()
        } else {
            None
        };
        let script_decl = named.is_some_and(|i| {
            self.program.hoisted_globals.contains(&(i as u32))
                || self.program.decl_globals.contains(&(i as u32))
        }) || pool.is_some_and(|s| self.eval_var_globals.contains(&s));
        // An eval `var`/function binding and an implicit global (`x = 1` in
        // sloppy code) are CreateDataProperty-shaped: {w, e, c}. Both live in
        // their slot; for a later script's name that slot is an eval pool one.
        let slot = named.map(|i| i as u32).or(pool);
        let implicit = !script_decl
            && !self.builtin_globals.contains_key(key)
            && slot
                .and_then(|s| self.globals.get(s as usize))
                .is_some_and(|v| !v.is_uninitialized());
        let attr = |writable, enumerable, configurable| crate::heap::PropAttr {
            writable,
            enumerable,
            configurable,
            accessor: false,
            setter: Value::UNDEFINED,
        };
        Some(match key {
            "NaN" | "Infinity" | "undefined" => (v, attr(false, false, false)),
            _ if script_decl => (v, attr(true, true, false)),
            _ if implicit => (v, attr(true, true, true)),
            _ => (v, attr(true, false, true)),
        })
    }

    /// The global-object properties held in eval POOL slots (an eval
    /// `var`/function, an implicit global a later script created, a prelude's
    /// declarations), in slot order. Key listings walk the main program's
    /// slot-backed properties from `program.global_names`; these have no
    /// entry there. Builtins (listed from `builtin_globals`), lexicals (not
    /// properties at all), deleted names and internal names are left out.
    pub(crate) fn eval_pool_property_names(&self) -> Vec<&str> {
        if self.eval_global_names.is_empty() {
            return Vec::new();
        }
        let mut v: Vec<(u32, &str)> = self
            .eval_global_names
            .iter()
            .filter(|&(&s, name)| {
                self.globals
                    .get(s as usize)
                    .is_some_and(|g| !g.is_uninitialized())
                    && !self.eval_lexical_globals.contains(&s)
                    && !self.builtin_globals.contains_key(name.as_str())
                    && !self.deleted_globals.contains(name.as_str())
                    && !crate::vm::helpers_numeric::is_hidden_key(name)
                    && name.as_str() != crate::vm::native::ANNEXB_REF_ERROR_NAME
                    && name.as_str() != crate::vm::native::HOST_CALL_NAME
                    && name.as_str() != crate::vm::native::PY_TENSOR_NAME
            })
            .map(|(&s, n)| (s, n.as_str()))
            .collect();
        crate::cold_sort::sort_by_key(&mut v, |&(s, _)| s);
        v.into_iter().map(|(_, n)| n).collect()
    }

    /// [[Set]] on the global object, with the global object as the receiver,
    /// for a name that has a global slot: `Some(true)` once the slot holds the
    /// value, `None` to take the general path.
    ///
    /// * An existing slot-backed binding that no real own property shadows is
    ///   a writable data property, and OrdinarySet replaces its value in place
    ///   and keeps its attributes: the slot takes the value.
    /// * An ABSENT name becomes CreateDataProperty's {w, e, c}, the shape a
    ///   slot presents for it (`global_slot_binding_descriptor`), when the
    ///   global object is extensible and nothing on its prototype chain could
    ///   govern the write (no Proxy, no property of that name).
    ///
    /// The general path added a real own property instead, and from then on
    /// `global_real_own_route` sent every bare read and write of the name
    /// through [[Get]]/[[Set]]: one `globalThis.x = v` made each later `x`
    /// about fifty times slower in both tiers, and an embedder's
    /// `window.x = v` is the common way to publish a global.
    pub(crate) fn global_slot_set(&mut self, key: &str, val: Value) -> Option<bool> {
        if matches!(key, "NaN" | "Infinity" | "undefined") {
            return None;
        }
        let gi = self.global_this;
        let (has_own, extensible) = match self.heap.get(gi) {
            HeapObj::Object(m) => (m.pos(key).is_some(), m.extensible),
            _ => return None,
        };
        if has_own {
            return None;
        }
        let slot = self.global_slot_of_name(key)?;
        if self.global_name_is_lexical(key) {
            return None;
        }
        let cur = *self.globals.get(slot as usize)?;
        if cur.is_uninitialized() {
            if !extensible || self.global_by_name(key).is_some() || self.global_proto_chain_has_proxy() {
                return None;
            }
            let proto = self.object_get_prototype_of(Value::heap(gi));
            if proto.is_heap() && !matches!(self.has_property_str_dyn(proto, key), Ok(false)) {
                return None;
            }
            if !self.deleted_globals.is_empty() {
                self.deleted_globals.remove(key);
            }
        }
        self.globals[slot as usize] = val;
        // A Rust-side store: the slot-generation guard's bytecode scan cannot
        // see it (the `globalThis.f = g` rebind).
        self.bump_global_gen(slot);
        Some(true)
    }

    /// Give every slot-backed binding of the global object a real own property
    /// carrying the descriptor it presents (`global_slot_binding_descriptor`),
    /// as `defineProperty` does for one key. SetIntegrityLevel needs it: its
    /// per-key walk changes attributes, and a binding that lives only in a slot
    /// has nowhere to keep them, so `Object.freeze(globalThis)` left every
    /// `var`, function and builtin writable. Afterwards each property shadows
    /// its slot and the global-route machinery sends access through it.
    pub(crate) fn materialize_global_slot_bindings(&mut self) {
        if self.global_this == 0 {
            return;
        }
        let mut names: Vec<String> = Vec::new();
        for (i, n) in self.program.global_names.iter().enumerate() {
            if self.globals.get(i).is_some_and(|v| !v.is_uninitialized())
                && !self.program.lexical_globals.contains(&(i as u32))
            {
                names.push(n.clone());
            }
        }
        names.extend(self.eval_pool_property_names().into_iter().map(str::to_string));
        names.extend(self.builtin_globals.keys().cloned());
        for name in names {
            if matches!(name.as_str(), "NaN" | "Infinity" | "undefined")
                || crate::vm::helpers_numeric::is_hidden_key(&name)
                || name == crate::vm::native::ANNEXB_REF_ERROR_NAME
                || name == crate::vm::native::HOST_CALL_NAME
                || name == crate::vm::native::PY_TENSOR_NAME
            {
                continue;
            }
            let absent = matches!(
                self.heap.get(self.global_this),
                HeapObj::Object(m) if m.pos(&name).is_none()
            );
            if !absent {
                continue;
            }
            let Some((v, a)) = self.global_slot_binding_descriptor(&name) else {
                continue;
            };
            if let HeapObj::Object(m) = self.heap.get_mut(self.global_this) {
                m.define(&name, v, a);
            }
            self.heap.write_barrier_val(self.global_this, v);
            self.note_global_own_property_change(self.global_this, &name);
        }
        self.heap.bump_version(self.global_this);
    }

    /// Whether the global object's prototype chain holds a Proxy. Found
    /// through the ordinary objects in front of it, so no trap runs. A sloppy
    /// assignment to an unresolvable name is `Set(globalObject, name)`, whose
    /// OrdinarySet reaches that Proxy's `set` trap even when its `has` trap
    /// denied the name, so such a store goes through [[Set]].
    pub(crate) fn global_proto_chain_has_proxy(&mut self) -> bool {
        if self.global_this == 0 {
            return false;
        }
        let mut cur = Value::heap(self.global_this);
        // Bounded: setPrototypeOf rejects a cycle among ordinary objects.
        for _ in 0..10_000 {
            let p = self.object_get_prototype_of(cur);
            if !p.is_heap() {
                return false;
            }
            if self.proxy_parts(p.heap_index()).is_some() {
                return true;
            }
            cur = p;
        }
        false
    }

    /// The CHEAP precondition for `global_real_own_route`: does the global object carry
    /// any real own property at all? One heap load and an `is_empty`. False for every
    /// program that never writes `globalThis.x = …` or `defineProperty(globalThis, …)`,
    /// which keeps the O(#globals) name lookup inside `global_real_own_route` off
    /// `LoadGlobal`'s hot path.
    #[inline]
    pub(crate) fn global_obj_has_own_keys(&self) -> bool {
        self.global_this != 0
            && matches!(self.heap.get(self.global_this), HeapObj::Object(m) if !m.is_empty())
    }

    /// True when the global OBJECT carries a REAL own property (an ObjMap entry,
    /// e.g. from `Object.defineProperty(this, "x", {writable:false})`) behind
    /// global slot `idx`. The slot fast path models every slot-backed binding as
    /// a plain writable data property, so once real attributes exist the write
    /// must route through [[Set]] on the global object instead. Inline 512-byte
    /// bitset probe (refreshed once per `(global_this_ver, global_route_epoch)`).
    #[inline(always)]
    pub(crate) fn global_real_own_route(&self, idx: u32) -> bool {
        let g = self.global_this;
        if g == 0 {
            return false;
        }
        let gver = self.heap.version_of(g);
        let epoch = self.global_route_epoch;
        if epoch != u32::MAX
            && gver == self.global_own_bits_gver.get()
            && epoch == self.global_own_bits_epoch.get()
            && (idx as usize) < GLOBAL_OWN_INLINE_BITS
        {
            return (self.global_own_bits[(idx >> 6) as usize].get() & (1u64 << (idx & 63))) != 0;
        }
        self.global_real_own_route_slow(idx, gver)
    }

    #[cold]
    #[inline(never)]
    fn global_real_own_route_slow(&self, idx: u32, gver: u32) -> bool {
        let epoch = self.global_route_epoch;
        let obj = match self.heap.get(self.global_this) {
            HeapObj::Object(m) if !m.is_empty() => Some(m),
            _ => None,
        };
        if epoch != u32::MAX
            && (gver != self.global_own_bits_gver.get() || epoch != self.global_own_bits_epoch.get())
        {
            for w in self.global_own_bits.iter() {
                w.set(0);
            }
            if let Some(m) = obj {
                if self.main_global_index.len() == self.program.global_names.len() {
                    for (_, k) in m.slot_keys() {
                        if let Some(slot) = self.global_slot_of_name(k) {
                            let s = slot as usize;
                            if s < GLOBAL_OWN_INLINE_BITS {
                                let cell = &self.global_own_bits[s >> 6];
                                cell.set(cell.get() | (1u64 << (s & 63)));
                            }
                        }
                    }
                } else {
                    for (i, n) in self
                        .program
                        .global_names
                        .iter()
                        .enumerate()
                        .take(GLOBAL_OWN_INLINE_BITS)
                    {
                        if m.pos(n).is_some() {
                            let cell = &self.global_own_bits[i >> 6];
                            cell.set(cell.get() | (1u64 << (i & 63)));
                        }
                    }
                    for (&slot, n) in &self.eval_global_names {
                        let s = slot as usize;
                        if s < GLOBAL_OWN_INLINE_BITS && m.pos(n).is_some() {
                            let cell = &self.global_own_bits[s >> 6];
                            cell.set(cell.get() | (1u64 << (s & 63)));
                        }
                    }
                }
            }
            self.global_own_bits_gver.set(gver);
            self.global_own_bits_epoch.set(epoch);
        }
        if epoch != u32::MAX && (idx as usize) < GLOBAL_OWN_INLINE_BITS {
            return (self.global_own_bits[(idx >> 6) as usize].get() & (1u64 << (idx & 63))) != 0;
        }
        match obj {
            Some(m) => self
                .global_slot_name_ref(idx)
                .is_some_and(|n| m.pos(n).is_some()),
            None => false,
        }
    }

    /// Return global slot `slot` to the never-initialized sentinel — the ONE way a
    /// slot may go backwards — and bump [`Vm::global_route_epoch`] so already-compiled
    /// code stops trusting its compile-time "this slot is live" finding.
    ///
    /// Every writer of `Value::UNINITIALIZED` into `globals` AFTER startup must come
    /// through here. `delete implicitG` (the `DeleteGlobal` op) and
    /// `delete globalThis.implicitG` (`delete_prop`'s global arm) are the two callers;
    /// they used to disagree — only the first cleared the slot at all, so the second
    /// left `read()` answering `5` in BOTH tiers where node throws.
    pub(crate) fn uninitialize_global(&mut self, slot: u32) {
        if let Some(g) = self.globals.get_mut(slot as usize) {
            *g = Value::UNINITIALIZED;
        }
        self.bump_global_gen(slot);
        self.note_global_route_change();
    }

    /// Bump global slot `slot`'s generation. Every NON-BYTECODE Rust write to
    /// `globals[slot]` must call this (all such writers are cold paths); the
    /// baked `slot_guard` generation compare in spliced leaf calls then misses
    /// and the site degrades to the per-call helper — exactly what a baked
    /// bits-guard miss does today. The globals and generation tables are sized
    /// together at boot and never reallocated. Wrapping keeps compares exact.
    #[inline]
    pub(crate) fn bump_global_gen(&mut self, slot: u32) {
        if let Some(g) = self.global_gens.get_mut(slot as usize) {
            *g = g.wrapping_add(1);
        }
        #[cfg(jit_native)]
        if !self.folded_globals.is_empty() {
            self.unfold_global(slot);
        }
    }

    /// Whether `slot` holds a function that nothing has written over, and that
    /// no installed bytecode can: a function declaration's, nearly always. A
    /// Tier O body may then hold the function itself. `bump_global_gen` hears
    /// of every write that could still come, and of new code that has one.
    #[cfg(jit_native)]
    pub(crate) fn foldable_fn_global(&self, slot: u32) -> bool {
        slot < self.program.global_count
            && !self.bytecode_stored_slots.contains(&slot)
            && self.folded_globals.get(&slot).copied().unwrap_or(true)
            && self.globals.get(slot as usize).is_some_and(|v| {
                v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::Func(_) | HeapObj::Closure { .. })
            })
    }

    /// A Tier O body is being made that holds `slot`'s function. A running
    /// one may call it after the slot has another, so it is kept for good.
    #[cfg(jit_native)]
    pub(crate) fn fold_global(&mut self, slot: u32) {
        if self.folded_globals.insert(slot, true).is_none() {
            self.jit_const_strings.push(self.globals[slot as usize]);
        }
    }

    /// `slot` is written, or may be from now on: no body holds its function
    /// after this, nor is one made that does.
    #[cfg(jit_native)]
    #[cold]
    fn unfold_global(&mut self, slot: u32) {
        if let Some(folded @ true) = self.folded_globals.get_mut(&slot) {
            *folded = false;
            self.note_global_route_change();
            self.jit.opt_drop_bodies();
        }
    }

    /// Bump the global-route epoch: some global slot no longer matches what compiled
    /// code assumes about it. Saturating rather than wrapping — a wrap could land back
    /// on an epoch a stale memo entry recorded as valid.
    #[inline]
    pub(crate) fn note_global_route_change(&mut self) {
        self.global_route_epoch = self.global_route_epoch.saturating_add(1);
        if self.global_route_epoch == u32::MAX {
            self.jit_global_route_ok.clear();
        }
        // Native code already running validated its routes before this.
        self.jit_route_dirty = 1;
        #[cfg(jit_native)]
        {
            self.jit.hot.route_dirty = 1;
            self.jit.opt_routes_changed();
        }
    }

    /// A native run is about to start, its function's direct global routes
    /// validated for the current epoch (`jit_globals_still_routable`): it
    /// runs with `jit_route_dirty` clear. Answers what the flag held, for
    /// [`Self::route_run_end`].
    #[cfg(jit_native)]
    #[inline(always)]
    pub(crate) fn route_run_begin(&mut self) -> u8 {
        self.jit.hot.route_dirty = 0;
        std::mem::replace(&mut self.jit_route_dirty, 0)
    }

    /// The native run [`Self::route_run_begin`] opened has ended: the code
    /// that called it is stale if it was before (`prev`), or if a route
    /// changed during the run.
    #[cfg(jit_native)]
    #[inline(always)]
    pub(crate) fn route_run_end(&mut self, prev: u8) {
        self.jit_route_dirty |= prev;
        self.jit.hot.route_dirty = self.jit_route_dirty;
    }

    /// A REAL own property has appeared on (or been redefined on) the global object.
    /// If it shadows a live global SLOT, every store to that slot is now an
    /// OrdinarySet through `[[Set]]` — so already-compiled code that emitted a raw
    /// slot write must stop being entered.
    ///
    /// The compile-time gates catch this when the property exists *before* the
    /// compile. This is the after-the-fact half: with a region already compiled,
    /// `Object.defineProperty(globalThis, "x", {set})` left the setter unrun where the
    /// interpreter ran it on every iteration.
    ///
    /// Narrow on purpose — the shadowing test means `globalThis.someNewName = v` in a
    /// loop does not churn the epoch (and so does not repeatedly clear the memo).
    #[inline]
    pub(crate) fn note_global_own_property_change(&mut self, obj_idx: u32, key: &str) {
        if self.global_this == 0 || obj_idx != self.global_this {
            return;
        }
        if let Some(slot) = self.global_slot_of_name(key) {
            self.note_global_route_change();
            // The property now IS the binding (a define, a delete, a getter
            // or setter put on it): a spliced call keyed on the slot's
            // generation (W12 `slot_guard`) must miss as well, or a hot loop
            // keeps calling the function the slot held before.
            self.bump_global_gen(slot);
        }
    }

    /// The per-slot predicate that EVERY JIT admission gate and the entry-time
    /// revalidation share, so they can never drift apart — the single source B66 asked
    /// for. A raw `[r12 + slot*8]` access is observationally identical to the
    /// interpreter's Load/StoreGlobal only when both hold:
    ///
    /// * the slot is LIVE. An `UNINITIALIZED` slot is not an empty binding: a script's
    ///   GlobalDeclarationInstantiation parks var/function bindings as own properties
    ///   of the global object and leaves the slot sentinel on purpose, and `delete`
    ///   puts the sentinel back on a binding that must now throw.
    /// * the global object does NOT shadow it with a real own property. Such a
    ///   property IS the binding: a load must run its getter and a store its setter,
    ///   and a raw slot access does neither.
    #[inline]
    pub(crate) fn global_slot_directly_routable(&self, slot: u32) -> bool {
        if self
            .globals
            .get(slot as usize)
            .is_none_or(|v| v.is_uninitialized())
        {
            return false;
        }
        if !self.global_obj_has_own_keys() || !self.global_real_own_route(slot) {
            return true;
        }
        // A global LEXICAL (`let x` / `const x` at top level) is NOT a property of the
        // global object, so a same-named own entry does not govern its write and the
        // slot stays authoritative. `StoreGlobal`'s interpreter arm makes exactly this
        // exception (`!global_name_is_lexical`); omitting it here would decline
        // compilation for `let Array`-style shadowing, which is merely slower — but
        // the two must agree, because this predicate is what claims to BE the
        // interpreter's rule.
        let name = self.global_slot_name(slot).unwrap_or_default();
        self.global_name_is_lexical(&name)
    }

    /// Store-specific half of [`Self::global_slot_directly_routable`]. A raw
    /// slot write must additionally prove that the binding is mutable. Dynamic
    /// `$262.evalScript` installation can add a persistent const binding after
    /// native code was compiled, so this predicate is also used by epoch-time
    /// revalidation rather than only by cold planners.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn global_store_slot_directly_routable(&self, slot: u32) -> bool {
        self.global_slot_directly_routable(slot)
            && !self.program.const_globals.contains(&slot)
            && !self.eval_const_globals.contains(&slot)
    }

    /// Entry-time revalidation for Tier A/C: may `func_id`'s compiled body still be
    /// entered, given what has happened to the globals it accesses directly?
    ///
    /// Cost in a normal program is the `!= 0` compare in the caller — this function is
    /// not even called. Once some global HAS gone backwards, the answer is memoized per
    /// `(func_id, epoch)`, so a hot survivor rescans its body once per epoch, not once
    /// per call.
    ///
    /// Returning `false` does NOT evict: the compiled code stays installed and this
    /// call interprets, exactly like the SROA shape guard in `try_run_osr`. If the
    /// binding is later re-created the next epoch bump re-validates it and native
    /// execution resumes on its own.
    #[cfg(jit_native)]
    pub(crate) fn jit_globals_still_routable(&mut self, func_id: u32) -> bool {
        let epoch = self.global_route_epoch;
        let idx = func_id as usize;
        if let Some(&(seen, ok)) = self.jit_global_route_ok.get(idx) {
            if seen == epoch {
                return ok;
            }
        }
        let proto: *const crate::bytecode::FuncProto = self.func(idx);
        let slow = self.jit.fn_slow_global_loads(func_id);
        // SAFETY: program and leaked eval FuncProtos are immutable while running.
        let mut ok = self.code_globals_routable(&unsafe { &*proto }.code, slow);
        if ok {
            if let Some(inlined) = self.jit.opt_inlined_callees(func_id) {
                for &cid in inlined {
                    let cproto: *const crate::bytecode::FuncProto = self.func(cid as usize);
                    if !self.code_globals_routable(&unsafe { &*cproto }.code, None) {
                        ok = false;
                        break;
                    }
                }
            }
        }
        if self.jit_global_route_ok.len() <= idx {
            self.jit_global_route_ok.resize(idx + 1, (0, false));
        }
        self.jit_global_route_ok[idx] = (epoch, ok);
        ok
    }

    /// `jit_globals_still_routable` for the region of the loop headed at
    /// `head`, over the loop's code alone.
    #[cfg(jit_native)]
    pub(crate) fn region_globals_still_routable(&self, func_id: u32, head: u32) -> bool {
        let Some(region) = self.jit.get_region(func_id, head) else {
            return false;
        };
        let (seen, ok) = region.routes().get();
        if seen == self.global_route_epoch {
            return ok;
        }
        let (start, end) = region.bounds();
        let ok = self.code_globals_routable(&self.func(func_id as usize).code[start as usize..=end as usize], None);
        region.routes().set((self.global_route_epoch, ok));
        ok
    }

    /// Whether compiled code may touch the global slots `code` names
    /// directly, but for the reads of `slow`, which take the slow path.
    #[cfg(jit_native)]
    pub(crate) fn code_globals_routable(&self, code: &[Instr], slow: Option<&rustc_hash::FxHashSet<u32>>) -> bool {
        code.iter().all(|ins| match *ins {
            Instr::LoadGlobal { idx, .. } | Instr::LoadGlobalOrUndefined { idx, .. } => {
                slow.is_some_and(|s| s.contains(&idx)) || self.global_slot_directly_routable(idx)
            }
            Instr::StoreGlobal { idx, .. }
            | Instr::StoreGlobalStrict { idx, .. }
            | Instr::StoreGlobalResolved { idx, .. } => self.global_store_slot_directly_routable(idx),
            _ => true,
        })
    }

    pub(crate) fn do_eval(
        &mut self,
        code: &str,
        force_strict: bool,
        force_new_target_ok: bool,
        this_override: Option<Value>,
        // The caller's class context, when the call site is inside a class
        // element: (home class id, static element, derived-class constructor,
        // the class's inner NAME binding is unshadowed here).
        inherit_super: Option<(u32, bool, bool, bool)>,
        ban_arguments: bool,
        direct: bool,
        caller_new_target: Value,
        caller_home_obj: Option<Value>,
        var_env_global: bool,
        param_collisions: Option<Vec<String>>,
        lexical_collisions: Vec<String>,
        // (ordered caller bindings, their cells, the subset that lives in a
        // function ENCLOSING the caller — readable but not the eval's varEnv —
        // and the subset that is a CATCH PARAMETER of the caller: an eval'd
        // `var` of that name still declares into the caller's varEnv (Annex
        // B.3.5) while reads/writes keep resolving to the param cell).
        caller_scope: Option<(Vec<String>, Vec<Value>, Vec<String>, Vec<String>)>,
        eval_scope_idx: Option<u32>,
        exact_src: Option<&[u8]>,
        // An embedder's expression inside its own wrapper code
        // (`ScriptState::eval_wrapped_in_context`): see `SourceOrigin`.
        origin: Option<crate::compile::SourceOrigin>,
    ) -> Result<Value, Thrown> {
        // One-shot CreateDynamicFunction marker (set by build_function_kind):
        // consumed HERE, at entry, so a parse failure below cannot leak it
        // into an unrelated later eval. Dynamic functions charge their exact
        // assembled source before standalone parameter parsing/allocation, so
        // the marker also suppresses exactly this matching second charge.
        let fn_ctor = std::mem::take(&mut self.pending_fn_ctor_eval);
        // Likewise one-shot: the DirectEval arm asking to remember the program
        // this compile installs (see `direct_eval_cache`).
        let mut cache_entry = self.direct_eval_want.take();
        // One-shot too: the module scope the DirectEval arm found for its
        // caller (`Vm::module_scope_of`). Only a direct eval is given one.
        let module_scope = std::mem::take(&mut self.eval_caller_scope).filter(|_| direct);
        self.require_external_code_enabled()?;
        // This is the common gate for every runtime compiler entry: direct and
        // indirect eval, Function constructors, ShadowRealm.evaluate, and the
        // embedder's global-context eval helper all arrive here. Charge before
        // parsing so repeated syntax errors cannot spend unaccounted parser
        // work. The sticky recorder status makes the limit terminal even when
        // guest code catches the returned RangeError.
        #[cfg(feature = "instrument")]
        if !fn_ctor {
            self.instrument_dynamic_code_attempt(code.len())
                .map_err(|message| Thrown(message.into()))?;
        }
        // `new Function(...)` compiles a fresh wrapper program around a
        // function expression and runs it for the function object, so the
        // same parameters and body compiled, installed and retained the same
        // code again on every call: a loop doing `new Function(src)` (a syntax
        // check, a template engine) grew the VM without bound
        // (f2i-com/zipp.org#53). Outside any caller context (CreateDynamic-
        // Function is never direct, sloppy unless its body says otherwise, and
        // global-scoped) the result depends only on the assembled source, so
        // a repeat re-runs the installed program, which makes a fresh function
        // object over the same code, without parsing or compiling. Main realm
        // only; bounded in source size and entries.
        let fn_ctor_key: Option<&[u8]> = (fn_ctor
            && !direct
            && !force_strict
            && this_override.is_none()
            && inherit_super.is_none()
            && caller_home_obj.is_none()
            && caller_scope.is_none()
            && eval_scope_idx.is_none()
            && !var_env_global
            && self.active_realm.is_none()
            && self.realm_global_objs.is_empty())
        .then(|| exact_src.unwrap_or(code.as_bytes()))
        .filter(|key| key.len() <= FN_CTOR_CACHE_MAX_SOURCE);
        if let Some(key) = fn_ctor_key {
            if let Some(&base_func) = self.fn_ctor_cache.get(key) {
                return self.execute_eval_program(
                    base_func,
                    None,
                    None,
                    caller_new_target,
                    None,
                    None,
                    None,
                );
            }
        }
        // An indirect eval, or a host's evaluation, of a source run before: the
        // same reuse, under the DirectEval arm's conditions.
        if !direct
            && !fn_ctor
            && var_env_global
            && this_override.is_none()
            && exact_src.is_none()
            && origin.is_none()
            && code.len() <= crate::vm::DIRECT_EVAL_CACHE_MAX_SOURCE
            && !code.contains('`')
            && self.eval_reuse_allowed()
        {
            let key = crate::vm::DirectEvalKey {
                func_id: u32::MAX,
                site: u16::MAX,
                flags: (force_strict as u8) | (force_new_target_ok as u8) << 1 | (ban_arguments as u8) << 2,
                mask: 0,
                src: code,
            };
            if let Some((base_func, decls)) = self.cached_direct_eval(&key) {
                if let Some(d) = decls {
                    self.declare_eval(&d, true, false, None)?;
                }
                return self.execute_eval_program(base_func, None, None, caller_new_target, None, None, None);
            }
            cache_entry = self.direct_eval_want.take();
        }
        // 1. Parse: the true Script goal plus what only the call site knows
        // (caller strictness, new.target / super validity). `import`/`export`
        // are rejected by the parser itself under this goal, so the old
        // explicit statement scan is gone.
        let ast = crate::front::parse_eval(
            code,
            exact_src,
            crate::front::EvalFlags {
                force_strict,
                allow_new_target: force_new_target_ok,
                allow_super: inherit_super.is_some() || caller_home_obj.is_some(),
            },
        )
        .map_err(Thrown)?;
        // CreateDynamicFunction parses the body STRING on its own as a
        // FunctionBody. The assembled `(function anonymous(..) {\n<body>\n})`
        // is only that when the body did not close the wrapper early: a body
        // like `}); evil(); (function(){` otherwise makes a three-statement
        // Script that runs `evil()` during construction and returns a function
        // of the caller's choosing. Any early close leaves more than the one
        // bare function expression (extra statements, or a call / sequence /
        // binary expression around it), so requiring exactly that shape before
        // anything compiles or runs is equivalent to the standalone body parse.
        if fn_ctor
            && !matches!(
                ast.body.as_slice(),
                [crate::parse::ast::Stmt::Expr(crate::parse::ast::Expr::Function(_))]
            )
        {
            return Err(Thrown::from_static("SyntaxError: function body is not a standalone FunctionBody"));
        }
        // A direct eval in a PARAMETER DEFAULT: its sloppy var/function names
        // may not collide with the param-scope bindings (params + implicit
        // `arguments`) — SyntaxError BEFORE anything runs or is declared.
        if param_collisions.is_some() || !lexical_collisions.is_empty() {
            // `ast.strict` folds force_strict and the directive prologue.
            if !ast.strict {
                for n in crate::compile::eval_var_and_fn_names(&ast) {
                    if param_collisions
                        .as_ref()
                        .map_or(false, |c| c.iter().any(|c| *c == n))
                    {
                        return Err(Thrown::join3(
                            "SyntaxError: Identifier '",
                            &n,
                            "' has already been declared",
                        ));
                    }
                    // EvalDeclarationInstantiation step 5: a var/function name
                    // colliding with a LEXICAL binding between the eval's
                    // lexEnv and its varEnv (the calling function) is a
                    // SyntaxError, before any binding is created.
                    if lexical_collisions.iter().any(|c| *c == n) {
                        return Err(Thrown::join3(
                            "SyntaxError: Identifier '",
                            &n,
                            "' has already been declared",
                        ));
                    }
                }
            }
        }
        // UsingDeclaration is not allowed at eval top level (eval-code is not
        // a "using"-eligible scope: spec UsingDeclaration static semantics).
        if ast.body.iter().any(|s| {
            matches!(s, crate::parse::ast::Stmt::VarDecl(d)
                if matches!(d.kind,
                    crate::parse::ast::VarKind::Using
                        | crate::parse::ast::VarKind::AwaitUsing))
        }) {
            return Err(Thrown::from_static("SyntaxError: using declarations may not appear at eval top level"));
        }
        // A DIRECT eval sees the caller's lexical private scope: the declared
        // NAMES gate the compile-time early error; the brand CHAIN drives the
        // runtime declaring-class resolution inside the eval'd code.
        let (visible, caller_chain) = if direct {
            match self.current_private_brands() {
                Some(ch) => {
                    let mut s = rustc_hash::FxHashSet::default();
                    for b in ch {
                        if let Some(names) = self.brand_private_names.get(b) {
                            for (n, _) in names {
                                s.insert(n.clone());
                            }
                        }
                    }
                    (s, Some(ch.clone()))
                }
                None => (rustc_hash::FxHashSet::default(), None),
            }
        } else {
            (rustc_hash::FxHashSet::default(), None)
        };
        // The bindings the eval'd code can read as free names and may not
        // assign: the `const`s and imports of the module whose code called
        // a direct eval, else the main program's top-level `const`s. An
        // assignment compiles to the TypeError it is in the declaring
        // program's own code; compiled as a store to a global of that name,
        // `const k = 1; eval("k = 2")` changed `k`. Where the name may be
        // an eval's `var` in the calling function (a sloppy function's
        // eval), the compiled store asks that first. Not in another realm,
        // whose names are its own.
        let outer_consts = match module_scope {
            Some(s) => Some(self.module_scopes[s as usize].consts.clone()),
            None if self.active_realm.is_none() => self.main_const_names(),
            None => None,
        };
        // And the main program's `let`s and classes, which are uninitialized
        // until their declarations run: an assignment before that is the
        // ReferenceError it is in the program's own code, where the plain
        // store of a free name would have initialized the binding. (A
        // module's are its own bindings, not globals.)
        let outer_lexicals = match module_scope {
            None if self.active_realm.is_none() => self.main_lexical_names(),
            _ => None,
        };
        // 2. Compile in eval mode (top-level returns its completion value).
        let eval_prog = match crate::compile::compile_eval(
            &ast,
            code,
            force_strict,
            force_new_target_ok,
            // The caller class's inner NAME comes from its ClassDef, so a class
            // EXPRESSION's name (which has no outer binding at all) is visible
            // to the eval'd code too.
            inherit_super.map(
                |(cid, stat, derived, name_ok)| crate::compile::EvalClassCtx {
                    static_ctx: stat,
                    derived_ctor: derived,
                    name: Some(self.class_def(cid as usize).name.clone())
                        .filter(|n| name_ok && !n.is_empty()),
                },
            ),
            ban_arguments,
            visible,
            false,
            caller_home_obj.is_some(),
            caller_scope
                .as_ref()
                .map(|(n, _, _, _)| n.clone())
                .unwrap_or_default(),
            caller_scope
                .as_ref()
                .map(|(_, _, o, _)| o.clone())
                .unwrap_or_default(),
            caller_scope
                .as_ref()
                .map(|(_, _, _, cp)| cp.clone())
                .unwrap_or_default(),
            eval_scope_idx.is_some(),
            // CreateDynamicFunction (`new Function` & kin): suppress the
            // "anonymous" wrapper's self-name binding — one-shot, consumed
            // at do_eval entry above.
            fn_ctor,
            origin,
            // Installed just below, with nothing installed in between.
            Some(self.static_key_plan_budget()),
            outer_consts,
            outer_lexicals,
        ) {
            Ok(p) => p,
            Err(e) => return Err(Thrown::from_compile_error(e)),
        };
        drop(ast);
        if let Some(key) = fn_ctor_key {
            let (_, base_func, _) = self.prepare_eval_program(
                eval_prog,
                false,
                None,
                var_env_global,
                None,
                None,
                None,
                None,
                false,
            )?;
            if self.fn_ctor_cache.len() < FN_CTOR_CACHE_MAX_ENTRIES {
                self.fn_ctor_cache.insert(key.into(), base_func);
            }
            return self.execute_eval_program(
                base_func,
                None,
                caller_chain,
                caller_new_target,
                None,
                None,
                None,
            );
        }
        self.eval_cache_entry = cache_entry.filter(|_| cacheable_eval_program(&eval_prog));
        self.eval_link_scope = module_scope;
        self.run_eval_program(
            eval_prog,
            this_override,
            false,
            inherit_super.map(|(h, _, _, _)| h),
            caller_chain,
            caller_new_target,
            caller_home_obj,
            var_env_global,
            caller_scope.map(|(_, c, _, _)| c),
            eval_scope_idx,
        )
        .map(|(v, _)| v)
    }

    /// The `Array.fromAsync` implementation, as a lazily-compiled JS polyfill
    /// (an async function value). Spec behaviour expressed in JS so it reuses the
    /// engine's `for await`/`await` machinery; compiled once via `do_eval`, then
    /// cached + GC-rooted. Called with `this` = the receiver constructor C; returns
    /// a Promise the top-level microtask drain progresses.
    pub(crate) fn from_async_polyfill(&mut self) -> Result<Value, Thrown> {
        if let Some(f) = self.from_async_fn {
            return Ok(f);
        }
        // Drives iteration manually (it.next()/await) instead of `for await`, so
        // the observable Get/Call sequence matches the proposal exactly: ONE
        // GetMethod per iterator symbol, the async-from-sync VALUE await, and
        // AsyncIteratorClose on exactly the abrupt completions the spec closes on
        // (k-limit, sync-value await, mapfn, define) — never on next() itself.
        //
        // The iterator keys arrive as SYMBOL VALUES built here from the
        // engine-internal well-known keys ("@@asyncIterator"/"@@iterator" —
        // see `well_known_symbol_key`), never as those strings written in the
        // polyfill source (a guest string spelled "@@…" is escaped so it
        // cannot alias a symbol) and never as `Symbol.asyncIterator`. The spec
        // says %Symbol.asyncIterator%, an intrinsic; reading it off the global
        // `Symbol` binding lets user code redirect it:
        //
        //     globalThis.Symbol = { asyncIterator: Symbol("asyncIterator"), … };
        //     Array.fromAsync(objWithThatFakeKey)   // must NOT call the fake
        //
        // (`built-ins/Array/fromAsync/asyncitems-uses-intrinsic-iterator-symbols`
        // is exactly that test.) This was latent only because a bare `Symbol` in a
        // polyfill used to read the raw global SLOT and so could not see an own
        // property shadowing it on the global object; fixing `LoadGlobal` to route
        // through a real own descriptor made the shadow visible and the bug live.
        //
        // Every other intrinsic it needs arrives as a factory parameter
        // (`compile_polyfill`) for the same reason: `method.call(items)`,
        // `mapfn.call(..)`, `Object.defineProperty`, `Math.*` and the global
        // `Object` / `Array` / `TypeError` names were all reachable by user
        // code, so patching `Function.prototype.call` or instrumenting
        // `Object.defineProperty` changed or broke the builtin. The iterator's
        // `next` is read ONCE, as GetIteratorFromMethod does, and each result
        // property is defined through a null-prototype descriptor so an
        // inherited `get` / `set` cannot turn it into an accessor descriptor.
        const SRC: &str = r#"(function (apply, defineProperty, Object, Array, TypeError, asyncIteratorSym, iteratorSym) {
 'use strict';
 return async function fromAsync(items, mapfn, thisArg) {
  'use strict';
  var C = this;
  if (items === undefined || items === null)
    throw new TypeError('Array.fromAsync requires an array-like or iterable object');
  var mapping = mapfn !== undefined;
  if (mapping && typeof mapfn !== 'function')
    throw new TypeError('Array.fromAsync mapper is not a function');
  var method = items[asyncIteratorSym];
  if (method === undefined || method === null) method = undefined;
  else if (typeof method !== 'function') throw new TypeError('@@asyncIterator is not a function');
  var isSync = false;
  if (method === undefined) {
    var syncMethod = items[iteratorSym];
    if (syncMethod === undefined || syncMethod === null) syncMethod = undefined;
    else if (typeof syncMethod !== 'function') throw new TypeError('@@iterator is not a function');
    if (syncMethod !== undefined) { method = syncMethod; isSync = true; }
  }
  if (method !== undefined) {
    var it = apply(method, items, []);
    if (Object(it) !== it) throw new TypeError('iterator is not an object');
    var next = it.next;
    var A = (typeof C === 'function') ? new C() : [];
    var k = 0;
    var closing = false;
    try {
      for (;;) {
        closing = false;
        if (k >= 9007199254740991) {
          closing = true;
          throw new TypeError('Array.fromAsync result exceeds the maximum length');
        }
        var res = await apply(next, it, []);
        if (Object(res) !== res) throw new TypeError('iterator result is not an object');
        if (res.done) break;
        var v = res.value;
        closing = true;
        if (isSync) v = await v;
        var mapped = mapping ? await apply(mapfn, thisArg, [v, k]) : v;
        defineProperty(A, k, { __proto__: null, value: mapped, writable: true, enumerable: true, configurable: true });
        k = k + 1;
      }
    } catch (e) {
      if (closing) {
        try {
          var ret = it.return;
          if (ret !== undefined && ret !== null) await apply(ret, it, []);
        } catch (_ignored) {}
      }
      throw e;
    }
    A.length = k;
    return A;
  } else {
    var arrayLike = Object(items);
    var ln = +arrayLike.length;
    var len = ln !== ln || ln <= 0 ? 0 : ln >= 9007199254740991 ? 9007199254740991 : ln - ln % 1;
    var A = (typeof C === 'function') ? new C(len) : new Array(len);
    var k = 0;
    while (k < len) {
      var kValue = await arrayLike[k];
      var mapped = mapping ? await apply(mapfn, thisArg, [kValue, k]) : kValue;
      defineProperty(A, k, { __proto__: null, value: mapped, writable: true, enumerable: true, configurable: true });
      k = k + 1;
    }
    A.length = len;
    return A;
  }
 };
})"#;
        let f = self.compile_polyfill(SRC)?;
        self.from_async_fn = Some(f);
        Ok(f)
    }

    /// `%AsyncIteratorPrototype%[@@asyncDispose]`, as a lazily-compiled JS polyfill
    /// (an async function). Reads `this.return`; if nullish, resolves to undefined;
    /// a present non-callable `return` rejects with a TypeError; otherwise calls it
    /// and awaits the result (so a rejected result rejects), resolving to undefined.
    /// Compiled once via `do_eval`, cached + GC-rooted; called with `this` = the
    /// iterator and returns a Promise.
    pub(crate) fn async_dispose_polyfill(&mut self) -> Result<Value, Thrown> {
        if let Some(f) = self.async_dispose_fn {
            return Ok(f);
        }
        // Intrinsics arrive as factory parameters: see `compile_polyfill`.
        const SRC: &str = r#"(function (apply, defineProperty, Object, Array, TypeError) {
 return async function() {
  var O = this;
  var ret = O.return;
  if (ret === undefined || ret === null) return undefined;
  if (typeof ret !== 'function')
    throw new TypeError('the iterator [Symbol.iterator] return method is not callable');
  await apply(ret, O, []);
  return undefined;
 };
})"#;
        let f = self.compile_polyfill(SRC)?;
        self.async_dispose_fn = Some(f);
        Ok(f)
    }

    /// GetDisposeMethod(V, ~async-dispose~) step 1.b.iii: when only `@@dispose`
    /// exists, the method the spec stores is NOT the sync method itself but a
    /// wrapper that calls it and resolves with **undefined** — the sync method's
    /// return value is deliberately discarded. Handing the raw sync method to the
    /// async disposal loop instead made `Dispose`'s `Await(result)` await whatever
    /// it returned, so a `[Symbol.dispose]` returning a never-settling promise hung
    /// `await using` and `AsyncDisposableStack.prototype.disposeAsync` forever
    /// (staging/explicit-resource-management/async-disposal-from-sync-method-
    /// returning-a-promise.js).
    ///
    /// Returns the shim BODY, to be used as
    /// `Bound { target: shim, this: syncMethod, args: vec![resource] }`: calling
    /// that thunk runs `syncMethod.call(resource)` and yields undefined.
    pub(crate) fn sync_dispose_shim(&mut self) -> Result<Value, Thrown> {
        if let Some(f) = self.sync_dispose_shim_fn {
            return Ok(f);
        }
        // `apply` is the pristine Reflect.apply (see `compile_polyfill`), not
        // `this.call`: a patched Function.prototype.call must not observe it.
        const SRC: &str = r#"(function (apply) {
 return function(O) { "use strict"; apply(this, O, []); };
})"#;
        let f = self.compile_polyfill(SRC)?;
        self.sync_dispose_shim_fn = Some(f);
        Ok(f)
    }

    /// Compile one of the JS-implemented builtins above. `src` is a FACTORY
    /// `(function (apply, defineProperty, Object, Array, TypeError) { … })`
    /// returning the implementation, called here with the intrinsics
    /// themselves: `Reflect.apply` and `Object.defineProperty` as FRESH native
    /// function objects (nothing user code can have reached, let alone
    /// patched) and the original `Object` / `Array` / `TypeError`
    /// constructors setup recorded. The spec steps they stand in for — Call,
    /// CreateDataPropertyOrThrow, ToObject, ArrayCreate, %TypeError% — are
    /// ones user code can neither observe nor redirect.
    fn compile_polyfill(&mut self, src: &str) -> Result<Value, Thrown> {
        let factory = self.do_eval(
            src,
            false,
            false,
            None,
            None,
            false,
            false,
            Value::UNDEFINED,
            None,
            false,
            None,
            Vec::new(),
            None,
            None,
            None,
            None,
        )?;
        // `factory` and the fresh natives live in Rust locals until the call
        // captures them.
        let _gc = self.gc_lock_guard();
        let apply = Value::heap(
            self.heap
                .alloc(HeapObj::Native(crate::vm::native::REFLECT_APPLY)),
        );
        let define = Value::heap(
            self.heap
                .alloc(HeapObj::Native(crate::vm::native::OBJ_DEFINE_PROPERTY)),
        );
        let ctor = |vm: &Self, name: &str| {
            vm.builtin_globals
                .get(name)
                .map_or(Value::UNDEFINED, |&i| Value::heap(i))
        };
        // The well-known iterator symbols as VALUES: a property read with one
        // uses its `prop_key`, so the polyfill reaches the real symbol-keyed
        // member whatever the guest did to `globalThis.Symbol` — and without
        // writing an internal "@@…" key in guest source, which is escaped.
        let sym = |vm: &mut Self, key: &str| {
            Value::heap(vm.heap.alloc(HeapObj::Symbol {
                desc: Value::UNDEFINED,
                prop_key: crate::heap::SymbolKey::named(key),
            }))
        };
        let async_iterator = sym(self, "@@asyncIterator");
        let iterator = sym(self, "@@iterator");
        let args = [
            apply,
            define,
            ctor(self, "Object"),
            ctor(self, "Array"),
            ctor(self, "TypeError"),
            async_iterator,
            iterator,
        ];
        self.call_value(factory, Value::UNDEFINED, &args)
    }
}
