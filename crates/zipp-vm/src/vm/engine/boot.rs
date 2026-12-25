// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;

/// A [`RegexAuditEntry`] for a program's identity and resident bytes.
#[cfg(target_pointer_width = "32")]
fn regex_audit_entry(identity: usize, bytes: usize) -> RegexAuditEntry {
    (identity as u64) << 32 | bytes as u64
}
#[cfg(not(target_pointer_width = "32"))]
fn regex_audit_entry(identity: usize, bytes: usize) -> RegexAuditEntry {
    (identity, bytes)
}

/// The identity and resident bytes of a [`RegexAuditEntry`].
#[cfg(target_pointer_width = "32")]
fn regex_audit_parts(entry: RegexAuditEntry) -> (usize, usize) {
    ((entry >> 32) as usize, entry as u32 as usize)
}
#[cfg(not(target_pointer_width = "32"))]
fn regex_audit_parts(entry: RegexAuditEntry) -> (usize, usize) {
    entry
}

/// The global slots that the program's bytecode stores can reach: the
/// fail-closed set `slot_guard_key` keys on (eval and Function registration
/// extend it at run time, in `eval_prog`).
#[cfg(jit_native)]
fn bytecode_stored_slots(program: &Program) -> rustc_hash::FxHashSet<u32> {
    let mut slots = rustc_hash::FxHashSet::default();
    for f in &program.functions {
        for ins in &f.code {
            match *ins {
                crate::bytecode::Instr::StoreGlobal { idx, .. }
                | crate::bytecode::Instr::StoreGlobalStrict { idx, .. }
                | crate::bytecode::Instr::StoreGlobalResolved { idx, .. }
                | crate::bytecode::Instr::StoreGlobalDyn { idx, .. }
                | crate::bytecode::Instr::EvalScopeSet { idx, .. } => {
                    slots.insert(idx);
                }
                _ => {}
            }
        }
    }
    slots
}

/// Without the x86-64 JIT nothing reads the set (`slot_guard_key` is its one
/// reader), so the walk over every instruction of the program is skipped and
/// the set stays empty. For a Python engine that walk was the whole compiled
/// runtime, about 85,000 instructions, at every start.
#[cfg(not(jit_native))]
fn bytecode_stored_slots(_: &Program) -> rustc_hash::FxHashSet<u32> {
    rustc_hash::FxHashSet::default()
}

/// A JavaScript program with at least this many functions is a large one.
///
/// In October 2026 every bundled application measured ran slower with the
/// JIT on than off (TypeScript's compiler 1.33x, Prettier 1.36x, Babel 1.12x,
/// a three.js and lodash bundle 1.24x, Vue's server renderer 1.06x, React's
/// 1.04x), and a large program ran interpreted. The benchmark rows and test
/// programs that the JIT did speed up had at most a few dozen functions;
/// React's renderer has 311, Preact's 92.
///
/// On x86-64 a large program now starts with the JIT on, its compile
/// thresholds raised for its size (`Jit::set_large_program_thresholds`), and
/// `ZIPP_NO_JIT_LARGE=1` runs it interpreted as before. On ARM64 every
/// JavaScript program runs interpreted unless `ZIPP_JIT_LARGE=1` (see
/// [`jit_wanted`]). `ZIPP_NOJIT` turns the JIT off for any program.
#[cfg(jit_native)]
const JIT_LARGE_PROGRAM_FUNCS: usize = 256;

/// Whether a VM over `program` starts with its JIT on (see
/// [`JIT_LARGE_PROGRAM_FUNCS`]). A Python program keeps it: its runtime
/// stays interpreted already and its own bodies are what compiles.
///
/// ARM64's JIT compiles only call-free int32 functions, and a VM with its JIT
/// on never enters the lite loop or the loop runner, which run every other
/// JavaScript function faster than the plain dispatch loop. The entry
/// program's size says nothing about the modules it imports, so there a
/// JavaScript program of any size starts interpreted.
#[cfg(jit_native)]
fn jit_wanted(program: &Program) -> bool {
    if crate::env_var_os("ZIPP_NOJIT").is_some() || !a64_jit_allowed() {
        return false;
    }
    if program.python_natives
        || program.php_natives
        || program.rust_natives
        || (program.functions.len() < JIT_LARGE_PROGRAM_FUNCS)
        || crate::env_var_os("ZIPP_JIT_LARGE").is_some()
    {
        return true;
    }
    crate::env_var_os("ZIPP_NO_JIT_LARGE").is_none()
}

/// Whether the ARM64 back end is on (`ZIPP_A64_JIT`). Without it an ARM64 VM
/// interprets, in the lite loop and loop runner.
#[cfg(jit_native)]
#[inline]
fn a64_jit_allowed() -> bool {
    #[cfg(target_arch = "aarch64")]
    return crate::codegen::a64::jit_on();
    #[cfg(not(target_arch = "aarch64"))]
    true
}

/// Whether a VM over a JavaScript program of [`JIT_LARGE_PROGRAM_FUNCS`] or
/// more functions starts with its JIT on (see [`jit_wanted`]).
#[allow(dead_code)]
pub(crate) fn large_programs_run_jit() -> bool {
    #[cfg(jit_native)]
    return crate::env_var_os("ZIPP_NOJIT").is_none()
        && a64_jit_allowed()
        && crate::env_var_os("ZIPP_NO_JIT_LARGE").is_none();
    #[cfg(not(jit_native))]
    false
}

#[inline]
fn module_func_range_contains(ranges: &[(u32, u32, u32)], func_id: u32) -> bool {
    ranges
        .binary_search_by(|&(start, end, _)| {
            if func_id < start {
                std::cmp::Ordering::Greater
            } else if func_id >= end {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

impl<'p> Vm<'p> {
    /// Resolve a (unified) function id to its FuncProto: a compile-time program
    /// function for `id < main_func_count`, else a runtime `eval`/`new Function`
    /// function. Both sources have stable addresses (the leaked eval boxes and
    /// the borrowed program), so raw pointers taken from the result stay valid.
    /// Returns `&'p` (the program lifetime), NOT a `&self`-bound borrow: program
    /// functions live in the `&'p Program`, and eval functions are leaked
    /// (`&'static`, which coerces to `&'p`). This lets callers hold the FuncProto
    /// reference across `&mut self` operations and use it where a `'p`-lived
    /// string constant (e.g. an interned method-name key) is needed.
    #[inline]
    pub(crate) fn func(&self, id: usize) -> &'p crate::bytecode::FuncProto {
        at!(self.funcs, id)
    }

    /// [`Self::func`] for a main-program function id, `None` for any other.
    /// What reads a main-program function's code reads it here rather than
    /// in `program`, where a deferred body's stub stays after the body
    /// replaces it (`engine::lazy_install`).
    #[inline]
    pub(crate) fn main_func(&self, id: usize) -> Option<&'p crate::bytecode::FuncProto> {
        if id < self.main_func_count {
            Some(self.funcs[id])
        } else {
            None
        }
    }

    /// Functions installed at run time (`eval`, `new Function`, modules).
    pub(crate) fn runtime_function_count(&self) -> usize {
        self.eval_funcs.len()
    }

    /// Give a runtime-installed function the next unified id.
    pub(crate) fn install_func(&mut self, f: &'p crate::bytecode::FuncProto) {
        debug_assert_eq!(self.funcs.len(), self.main_func_count + self.eval_funcs.len());
        self.eval_funcs.push(f);
        self.funcs.push(f);
    }

    /// The code of `f` is about to be installed: a slot it stores to is no
    /// longer one the program's scan proved store-free.
    #[cfg_attr(not(jit_native), allow(dead_code))]
    pub(crate) fn note_code_stores(&mut self, f: &crate::bytecode::FuncProto) {
        #[cfg(jit_native)]
        for ins in &f.code {
            match *ins {
                Instr::StoreGlobal { idx, .. }
                | Instr::StoreGlobalStrict { idx, .. }
                | Instr::StoreGlobalResolved { idx, .. }
                | Instr::StoreGlobalDyn { idx, .. }
                | Instr::EvalScopeSet { idx, .. } => {
                    if self.bytecode_stored_slots.insert(idx) {
                        self.bump_global_gen(idx);
                    }
                }
                _ => {}
            }
        }
        #[cfg(not(jit_native))]
        let _ = f;
    }

    /// Whether `func_id` belongs to a loader-installed ES module rather than
    /// to an ordinary `eval` / `new Function` program. Both kinds share the
    /// runtime function table, so every optimization that accepts immutable
    /// module code must use these exact loader-recorded ranges as its boundary.
    #[inline]
    pub(crate) fn loader_module_func(&self, func_id: u32) -> bool {
        module_func_range_contains(&self.module_func_ranges, func_id)
    }

    /// The module scope a direct eval in function `func_id` resolves its free
    /// names in, if that function is a module's or came from an eval in one.
    pub(crate) fn module_scope_of(&self, func_id: u32) -> Option<u32> {
        let after = self.module_scope_ranges.partition_point(|&(start, _, _)| start <= func_id);
        let &(_, end, scope) = self.module_scope_ranges.get(after.checked_sub(1)?)?;
        (func_id < end).then_some(scope)
    }

    /// Whether `slot` is a top-level `const` of the main program. Nothing but
    /// its declaration writes one, once: its own code cannot, nor what is
    /// compiled at run time (`main_const_names`). An import's local, listed
    /// with them, follows the binding it stands for.
    #[cfg(jit_native)]
    pub(crate) fn main_const(&self, slot: u32) -> bool {
        self.program.const_globals.binary_search(&slot).is_ok()
            && !self.program.module_imports.iter().any(|m| m.local_slot == slot)
    }

    /// The names of the main program's top-level `const`s, for a run-time
    /// compile: code it compiles may read them and not assign them.
    pub(crate) fn main_const_names(&mut self) -> Option<std::sync::Arc<rustc_hash::FxHashSet<Box<str>>>> {
        if self.main_consts.is_none() {
            let names: rustc_hash::FxHashSet<Box<str>> = self
                .program
                .const_globals
                .iter()
                .filter_map(|&slot| self.program.global_names.get(slot as usize))
                .map(|n| n.as_str().into())
                .collect();
            self.main_consts = Some((!names.is_empty()).then(|| std::sync::Arc::new(names)));
        }
        self.main_consts.clone().flatten()
    }

    /// The names of the main program's top-level `let`s and classes (its
    /// lexical bindings that are not `const`), for a run-time compile.
    pub(crate) fn main_lexical_names(&mut self) -> Option<std::sync::Arc<rustc_hash::FxHashSet<Box<str>>>> {
        if self.main_lexicals.is_none() {
            let names: rustc_hash::FxHashSet<Box<str>> = self
                .program
                .lexical_globals
                .iter()
                .filter(|&slot| !self.program.const_globals.contains(slot))
                .filter_map(|&slot| self.program.global_names.get(slot as usize))
                .map(|n| n.as_str().into())
                .collect();
            self.main_lexicals = Some((!names.is_empty()).then(|| std::sync::Arc::new(names)));
        }
        self.main_lexicals.clone().flatten()
    }

    /// Record an immutable module function id range `[start, end)` while
    /// preserving sorted order for `module_func_range_contains`'s binary search.
    pub(crate) fn push_module_func_range(&mut self, start: u32, end: u32, ns: u32) {
        if start >= end {
            return;
        }
        if self
            .module_func_ranges
            .last()
            .is_none_or(|&(_, last_end, _)| last_end <= start)
        {
            self.module_func_ranges.push((start, end, ns));
        } else {
            let pos = self
                .module_func_ranges
                .partition_point(|&(s, _, _)| s < start);
            self.module_func_ranges.insert(pos, (start, end, ns));
        }
    }

    /// Whether `func_id` belongs to the main program (either initially compiled
    /// under `main_func_count`, or a nested function of a pre-parser-skipped
    /// main-program body lazily installed at runtime).
    #[inline(always)]
    pub(crate) fn is_main_func(&self, func_id: u32) -> bool {
        if (func_id as usize) < self.main_func_count {
            return true;
        }
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        if !self.lazy_func_ranges.is_empty() {
            return self.is_lazy_main_func_cold(func_id);
        }
        false
    }

    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    #[cold]
    #[inline(never)]
    fn is_lazy_main_func_cold(&self, func_id: u32) -> bool {
        self.lazy_func_ranges
            .iter()
            .any(|&(start, end)| func_id >= start && func_id < end)
    }

    /// Whether `func_id` belongs to immutable code the native tiers may compile.
    ///
    /// Main-program functions have always been eligible. Runtime-installed
    /// functions are too: `prepare_eval_program` leaks their protos at stable
    /// addresses and assigns ids only after the remap, and an id past
    /// `main_func_count` names one installed function for the life of the VM.
    /// Loader-installed ES modules (their exact ranges in `module_func_ranges`)
    /// and ordinary `eval` / `new Function` code each keep an off switch
    /// (`ZIPP_NO_MODULE_JIT`, `ZIPP_NO_EVAL_JIT`). Until the eval switch
    /// existed, a script an embedder ran through `eval_in_context` never left
    /// the interpreter: a pure loop took 35 ms there and 2 ms as main code.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn jit_func_eligible(&self, func_id: u32) -> bool {
        if (func_id as usize) < self.main_func_count {
            return true;
        }
        self.jit_installed_func_eligible(func_id)
    }

    /// The runtime-installed half of `jit_func_eligible`, out of line so the
    /// main-code check stays one compare at every call and backedge.
    #[cfg(jit_native)]
    #[inline(never)]
    fn jit_installed_func_eligible(&self, func_id: u32) -> bool {
        if (func_id as usize).wrapping_sub(self.main_func_count) >= self.eval_funcs.len() {
            return false;
        }
        // The default: no meter and both kinds' switches on, so a module
        // function and an eval function answer alike and the range search
        // below is not needed (it was 2% of an interpreted torch loop, which
        // asks at every frame entry and back-edge of the Python runtime).
        #[cfg(feature = "instrument")]
        let metered = self.instr_rec.is_some();
        #[cfg(not(feature = "instrument"))]
        let metered = false;
        if !metered && jit_module_functions_enabled() && jit_eval_functions_enabled() {
            return true;
        }
        // Ranges are appended as the monotonically-growing runtime function
        // table is installed. Failed eval/module preparations can leave gaps,
        // but cannot reorder later ids, so binary search is valid and avoids a
        // module-count-linear tax at every hot backedge.
        if self.loader_module_func(func_id) {
            jit_module_functions_enabled()
        } else {
            // A metered VM keeps eval code in the interpreter, as it always
            // ran there: the native tiers charge a step budget only roughly
            // (a counted loop with a branch is charged four steps more than
            // the interpreter counts, a self-recursive function a quarter
            // less) and poll a heap ceiling per native entry, so code run
            // through `eval_in_context` under limits overshot by tens of
            // megabytes and stopped at a different step.
            #[cfg(feature = "instrument")]
            if self.instr_rec.is_some() {
                return false;
            }
            jit_eval_functions_enabled()
        }
    }

    /// Resolve a (unified) class id to its ClassDef: a compile-time program class
    /// for `id < main_class_count`, else a runtime `eval` class. Mirrors `func`.
    #[inline]
    pub(crate) fn class_def(&self, id: usize) -> &crate::bytecode::ClassDef {
        if id < self.main_class_count {
            &self.program.classes[id]
        } else {
            self.eval_classes[id - self.main_class_count]
        }
    }

    /// A VM over `program` whose run-time code (`eval`, `new Function`,
    /// modules) lives in an arena of its own that is never freed. An embedder's
    /// state owns its arena instead (`Vm::new_with_arena`), so dropping the
    /// state frees that code.
    pub fn new(program: &'p Program) -> Vm<'p> {
        Self::new_with_arena(
            program,
            Box::leak(Box::new(crate::vm::eval_arena::EvalArena::default())),
        )
    }

    /// A VM over `program` that installs its run-time functions and classes
    /// in `eval_arena`, which must outlive it (the embedding keeps both in
    /// one owner).
    pub(crate) fn new_with_arena(
        program: &'p Program,
        eval_arena: &'p crate::vm::eval_arena::EvalArena,
    ) -> Vm<'p> {
        let mut heap = Heap::new();
        let report_unhandled = crate::env_var("ZIPP_REPORT_UNHANDLED").is_ok_and(|v| v == "1");
        let fatal_rejections = crate::unhandled_rejections_fatal() && !report_unhandled;
        // Pre-load string constants of every function into the heap so
        // `LoadConst` of a string resolves to a stable heap index. We rewrite
        // string-constant slots to carry their heap index as an Int payload
        // marker is avoided — instead the compiler emits heap Values directly
        // (see `intern_strings`).
        // `global_count` real slots, plus a fixed POOL of extra slots the JIT uses
        // as scratch "field globals" for object scalar-replacement (SROA): a
        // field-promoted region's GetProp/SetProp are rewritten to Load/StoreGlobal
        // on pool slots, and the interpreter syncs object.field ↔ pool slot around
        // the native run. A JIT build RESERVES the whole pool here so the globals
        // Vec never reallocates at runtime (the JIT pins its base pointer); see
        // `EVAL_POOL_RESERVE`. The eval pool's slots join the live length only
        // as they are handed out.
        let pool_reserve = program.global_count as usize + FIELD_POOL + EVAL_POOL_RESERVE;
        let mut globals = Vec::with_capacity(pool_reserve);
        globals.resize(program.global_count as usize + FIELD_POOL, Value::UNDEFINED);
        // Real global slots start as the never-declared sentinel: a LoadGlobal of
        // one throws ReferenceError unless a builtin (setup_globals), a hoisted
        // function, a top-level `var` (hoisted to undefined just below), or a
        // StoreGlobal writes it first. The JIT scratch pool (past global_count)
        // stays undefined.
        for slot in globals.iter_mut().take(program.global_count as usize) {
            *slot = Value::UNINITIALIZED;
        }
        for &slot in &program.hoisted_globals {
            if (slot as usize) < globals.len() {
                globals[slot as usize] = Value::UNDEFINED;
            }
        }
        // Slot-generation table (same length/no-realloc contract as `globals`)
        // and the fail-closed set of slots bytecode stores can reach — the
        // complement is what `slot_guard` keying may bake a generation for.
        // Eval/Function registration extends the set at runtime (`eval_prog`).
        let mut global_gens = Vec::with_capacity(pool_reserve);
        global_gens.resize(globals.len(), 0u32);
        let bytecode_stored_slots = bytecode_stored_slots(program);
        let _ = &mut heap;
        let (static_key_plan_sites, static_key_plan_retained_bytes) =
            crate::bytecode::static_key_plan_usage(&program.functions).unwrap_or((
                crate::bytecode::STATIC_KEY_PLAN_VM_MAX_SITES,
                crate::bytecode::STATIC_KEY_PLAN_MAX_RETAINED_BYTES,
            ));
        #[cfg(jit_native)]
        let opt_worker = crate::codegen::OptWorker::default();
        #[allow(unused_mut)]
        let mut vm = Vm {
            #[cfg(jit_native)]
            _opt_worker: opt_worker.guard(),
            program,
            eval_funcs: Vec::new(),
            funcs: program.functions.iter().collect(),
            entered_code: Vec::new(),
            #[cfg(not(feature = "meter-only"))]
            frame_descs: Vec::new(),
            #[cfg(not(feature = "meter-only"))]
            interp_ta_loops: Vec::new(),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            lazy: None,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            lazy_gmap: Vec::new(),
            static_key_plan_sites,
            static_key_plan_retained_bytes,
            main_func_count: program.functions.len(),
            eval_classes: Vec::new(),
            eval_arena,
            eval_func_tail: None,
            eval_class_tail: None,
            main_class_count: program.classes.len(),
            eval_global_map: rustc_hash::FxHashMap::default(),
            eval_global_names: rustc_hash::FxHashMap::default(),
            main_global_index: {
                let mut m = rustc_hash::FxHashMap::default();
                m.reserve(program.global_names.len());
                for (i, n) in program.global_names.iter().enumerate() {
                    m.entry(n.as_str()).or_insert(i as u32);
                }
                m
            },
            pool_slot_names: rustc_hash::FxHashMap::default(),
            eval_global_next: program.global_count + FIELD_POOL as u32,
            builtin_globals: rustc_hash::FxHashMap::default(),
            builtin_ns_slots: [u32::MAX; crate::vm::helpers_misc::BUILTIN_NS_COUNT],
            math_bare_memo: [(u32::MAX, u32::MAX); crate::bytecode::MATH_FN_COUNT],
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            math_method_bits: [0; crate::bytecode::MATH_FN_COUNT],
            class_values: vec![ClassSlot::default(); program.classes.len()],
            mi_class_epoch: 0,
            #[cfg(jit_native)]
            class_epochs: [0; 256],
            class_proto_epoch: 0,
            class_member_gc_epoch: 1,
            class_member_cache: (0..crate::vm::props::CLASS_MEMBER_CACHE_SLOTS)
                .map(|_| std::cell::Cell::new(crate::vm::props::ClassMemberSlot::EMPTY))
                .collect(),
            chain_cache: (0..crate::vm::props::CHAIN_CACHE_SLOTS)
                .map(|_| std::cell::Cell::new(crate::vm::props::ChainSlot::EMPTY))
                .collect(),
            global_own_bits_gver: std::cell::Cell::new(0),
            global_own_bits_epoch: std::cell::Cell::new(u32::MAX),
            global_own_bits: (0..crate::vm::engine::GLOBAL_OWN_INLINE_WORDS)
                .map(|_| std::cell::Cell::new(0u64))
                .collect(),
            ascii_case_cache: vec![(0, 0, 0, 0, 0); 256].into_boxed_slice(),
            #[cfg(jit_native)]
            static_append_shape_cache: vec![(0, 0, 0); 2048].into_boxed_slice(),
            #[cfg(jit_native)]
            mi_recv: rustc_hash::FxHashMap::default(),
            idx_key_scratch: String::new(),
            keyed_slot_memo: Vec::new(),
            #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
            own_slot_cache: crate::vm::ic::new_own_slot_cache(),
            #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
            own_slot_cache: (0..crate::vm::ic::OWN_SLOT_CACHE_SLOTS)
                .map(|_| std::cell::Cell::new(crate::vm::ic::OwnSlot::EMPTY))
                .collect(),
            json_default_tj: None,
            site_ics: Vec::new(),
            #[cfg(feature = "python")]
            py_rt: None,
            dynamic_ic_bytes: 0,
            const_string_cache: rustc_hash::FxHashMap::default(),
            const_string_fresh: Vec::new(),
            global_buffers: Vec::new(),
            const_string_dense: Vec::new(),
            const_string_texts: rustc_hash::FxHashMap::default(),
            key_str_cache: rustc_hash::FxHashMap::default(),
            index_key_strs: Vec::new(),
            key_value_front: (0..crate::vm::props::KEY_VALUE_FRONT_SLOTS)
                .map(|_| std::cell::Cell::new(crate::vm::props::KeyValueFront::EMPTY))
                .collect(),
            proxy_trap_front: (0..crate::vm::props::TRAP_FRONT_SLOTS)
                .map(|_| std::cell::Cell::new(crate::vm::props::TrapFront::EMPTY))
                .collect(),
            enum_key_cache: Vec::new(),
            forin_lists: Vec::new(),
            forin_list_roots: Vec::new(),
            forin_list_roots_old: 0,
            for_in_top_ver: 0,
            for_in_classes: [(0, 0, 0); 8],
            const_string_cache_enabled: crate::env_var_os("ZIPP_NO_CONST_STRING_CACHE").is_none(),
            #[cfg(not(target_arch = "wasm32"))]
            builtin_stats_enabled: crate::vm::builtins::builtin_stats_enabled_for_vm(),
            heap,
            #[cfg(jit_native)]
            globals_raw: globals.as_mut_ptr().expose_provenance() as u64,
            globals,
            global_gens,
            bytecode_stored_slots,
            #[cfg(jit_native)]
            folded_globals: Default::default(),
            regs: RegisterFile::new(),
            frames: FrameStack::new(),
            #[cfg(feature = "instrument")]
            instr_rec: None,
            #[cfg(all(feature = "instrument", not(feature = "meter-only")))]
            step_hot: i64::MAX,
            heap_audit_extra: std::cell::Cell::new(0),
            #[cfg(feature = "instrument")]
            jit_steps: 0,
            output: Vec::new(),
            errput: Vec::new(),
            console_order: Vec::new(),
            console_sink: None,
            raw_output_sink: None,
            host: None,
            host_ctx: None,
            start_mono_ms: crate::vm::clock::now_mono_ms(),
            pending_throw: None,
            pending_new_target: Value::UNDEFINED,
            apply_scratch: Vec::new(),
            rest_layouts: Vec::new(),
            #[cfg(jit_native)]
            native_sites: Vec::new(),
            #[cfg(jit_native)]
            own_asks: Vec::new(),
            #[cfg(jit_native)]
            tag_asks: Vec::new(),
            #[cfg(jit_native)]
            plain_tag: Value::UNDEFINED,
            #[cfg(jit_native)]
            date_day: (0, [1970, 0, 1]),
            pending_eval_frame: false,
            pending_fn_ctor_eval: false,
            fn_ctor_cache: rustc_hash::FxHashMap::default(),
            direct_eval_cache: rustc_hash::FxHashMap::default(),
            direct_eval_entries: Vec::new(),
            indirect_eval_entries: 0,
            direct_eval_want: None,
            eval_cache_entry: None,
            external_code_disabled: false,
            pending_yield: None,
            pending_yield_handlers: Vec::new(),
            pending_yield_eval_scope: u32::MAX,
            pending_yield_raw: false,
            pending_await: None,
            async_inline_frame: usize::MAX,
            async_inline_budget: 0,
            async_gen_deferred: u32::MAX,
            async_inline_activation: u32::MAX,
            async_nest: 0,
            await_subscribed: false,
            cap_capture: None,
            microtasks: std::collections::VecDeque::new(),
            active_microtasks: Vec::new(),
            microtasks_old: 0,
            promise_resolution_roots: Vec::new(),
            unhandled_rejections: Vec::new(),
            rejecting_thrown_job: false,
            uncaught_timer_errors: Vec::new(),
            report_unhandled,
            track_rejections: fatal_rejections,
            pending_rejections: Vec::new(),
            notified_rejections: Vec::new(),
            rejection_sink: None,
            rejection_hook: None,
            fatal_rejections,
            uncaught_in_promise: false,
            coll_proof_cache: [(u32::MAX, 0, 0, 0); crate::vm::COLL_PROOF_SLOTS],
            template_raws: Default::default(),
            template_cache: rustc_hash::FxHashMap::default(),
            #[cfg(jit_native)]
            jit_shape_slot: rustc_hash::FxHashMap::default(),
            #[cfg(jit_native)]
            jit_acc_route: rustc_hash::FxHashSet::default(),
            #[cfg(jit_native)]
            jit_shape_slot_sites: rustc_hash::FxHashSet::default(),
            #[cfg(jit_native)]
            jit_add_ways: Vec::new(),
            #[cfg(jit_native)]
            jit_add_memo: Vec::new(),
            #[cfg(jit_native)]
            jit_add_memo_raw: 0,
            #[cfg(jit_native)]
            opt_poly_obs: rustc_hash::FxHashMap::default(),
            #[cfg(jit_native)]
            opt_poly_replans: rustc_hash::FxHashMap::default(),
            #[cfg(jit_native)]
            opt_poly_harvest_gained: rustc_hash::FxHashSet::default(),
            #[cfg(jit_native)]
            opt_harvest_budget: Vec::new(),
            #[cfg(jit_native)]
            opt_harvest_budget_raw: 0,
            sym_add_memo: Vec::new(),
            #[cfg(jit_native)]
            class_set_memo: Vec::new(),
            #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
            short_cb_warm: Box::new([0; 256]),
            #[cfg(jit_native)]
            class_set_memo_raw: 0,
            #[cfg(jit_native)]
            jit_accessor_bits: 0,
            keyed_literals: None,
            #[cfg(jit_native)]
            keyed_literal_pins: Default::default(),
            #[cfg(jit_native)]
            sym_add_memo_raw: 0,
            #[cfg(jit_native)]
            add_run_memo: Vec::new(),
            #[cfg(jit_native)]
            add_run_memo_raw: 0,
            #[cfg(jit_native)]
            derived_ctor_chain_cache:
                [super::DerivedCtorChainEntry::EMPTY; super::DERIVED_CTOR_CHAIN_SLOTS],
            #[cfg(jit_native)]
            native_cb_cache:
                [crate::vm::misc_methods::NativeCbCacheEntry::EMPTY;
                    crate::vm::misc_methods::NATIVE_CB_CACHE_SLOTS],
            #[cfg(jit_native)]
            jit_class_reads: Vec::new(),
            #[cfg(jit_native)]
            jit_leaf_reads: Box::default(),
            #[cfg(jit_native)]
            jit_method_memo: Box::default(),
            #[cfg(jit_native)]
            jit_suspending_memo: Box::default(),
            #[cfg(jit_native)]
            jit_private_class_flags: rustc_hash::FxHashMap::default(),
            #[cfg(jit_native)]
            ctor_stores: rustc_hash::FxHashMap::default(),
            #[cfg(jit_native)]
            ctor_inlines: rustc_hash::FxHashMap::default(),
            #[cfg(jit_native)]
            static_uses: Default::default(),
            #[cfg(jit_native)]
            ctor_store_last: Default::default(),
            #[cfg(jit_native)]
            ctor_framefree: Vec::new(),
            #[cfg(jit_native)]
            ctor_derived_ff: Vec::new(),
            #[cfg(jit_native)]
            derived_ctor_stack: DerivedCtorStack::new_boxed(),
            #[cfg(jit_native)]
            derived_ctor_stack_raw: 0,
            shape_key_plans: Default::default(),
            for_in_barren: rustc_hash::FxHashMap::default(),
            for_in_silent: rustc_hash::FxHashMap::default(),
            regexp_string_iters: Default::default(),
            matchall_batches: Default::default(),
            matchall_caps_scratch: Vec::new(),
            matchall_flat_scratch: Vec::new(),
            regex_subject_units: None,
            #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
            regex_ascii_stretch: crate::vm::proxy_regexp::RegexAsciiStretch::NONE,
            #[cfg(feature = "safe-sandbox")]
            sandbox_caps: crate::vm::host_api::SandboxCaps::DEFAULT,
            #[cfg(feature = "safe-sandbox")]
            regex_transient_bytes: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(jit_native)]
            regexp_scalar_exec_pending: None,
            #[cfg(jit_native)]
            exec_spans: crate::vm::ExecSpansCache::EMPTY,
            // Keep the safe profile's fixed Annex-B record resident from VM
            // creation, eliminating the first successful RegExp's otherwise
            // infallible Vec growth. Initial legacy statics are empty strings.
            #[cfg(feature = "safe-sandbox")]
            regexp_last: vec![Value::heap(crate::heap::INTERN_EMPTY); 14],
            #[cfg(not(feature = "safe-sandbox"))]
            regexp_last: Vec::new(),
            iterator_drain_steps: 0,
            typeof_strs: [Value::UNDEFINED; 8],
            regexp_last_lazy: None,
            run_loop_depth: 0,
            stack_floor: super::super::helpers_misc::declared_stack_floor(),
            native_recursion_depth: 0,
            builtin_call_depth: 0,
            builtin_call_cap: super::super::builtin_call_cap(),
            tail_reuse_streak: 0,
            array_stringify_active: Vec::new(),
            regexp_exact_source: Default::default(),
            regex_compile_cache: rustc_hash::FxHashMap::default(),
            regex_core_cache: Vec::new(),
            gc_mark_stack: Vec::new(),
            gc_ephemerons: Default::default(),
            regexp_literal_sites: rustc_hash::FxHashMap::default(),
            regexp_literal_cores: rustc_hash::FxHashMap::default(),
            regexp_vehicle: 0,
            #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
            regexp_lit_cache: Vec::new(),
            json_shapes: Default::default(),
            json_key_plans: Default::default(),
            json_poll_at: usize::MAX,
            regex_twin_defer: rustc_hash::FxHashMap::default(),
            handler_pool: Vec::new(),
            activation_regs_pool: Vec::new(),
            #[cfg(jit_native)]
            lazy_handlers: Vec::new(),
            regex_program_audit_scratch: std::cell::RefCell::new(Vec::new()),
            collection_index: crate::slot_table::SlotTable::default(),
            coll_numbers: crate::slot_table::SlotTable::default(),
            iter_pair: Default::default(),
            iter_next_bits: [0; 3],
            next_private_brand: 2,
            method_brand: crate::slot_table::SlotTable::default(),
            func_needs_brands: Vec::new(),
            ctor_owner: crate::slot_table::SlotTable::default(),
            brand_private_names: rustc_hash::FxHashMap::default(),
            priv_keys: rustc_hash::FxHashMap::default(),
            priv_map_brands: 0,
            priv_sites: rustc_hash::FxHashMap::default(),
            priv_chains: rustc_hash::FxHashMap::default(),
            priv_unfit: rustc_hash::FxHashSet::default(),
            brand_names_pruned_len: 0,
            brand_owner: Default::default(),
            private_memo: Vec::new(),
            private_epoch: 0,
            prototypes: crate::slot_table::SlotTable::default(),
            class_proto_owner: Default::default(),
            #[cfg(jit_native)]
            const_watched_objs: Default::default(),
            #[cfg(jit_native)]
            const_watched_invalidated: Default::default(),
            #[cfg(jit_native)]
            pure_factory_info: Default::default(),
            #[cfg(jit_native)]
            pure_factory_memo: Vec::new(),
            ctor_initial_name: Default::default(),
            proto_of: crate::slot_table::ProtoTable::default(),
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            lite: Default::default(),
            ctor_field_hint: Vec::new(),
            fn_props: crate::slot_table::PropsTable::default(),
            arr_props: crate::slot_table::PropsTable::default(),
            regexp_result_props: crate::slot_table::SlotTable::default(),
            ab_max: Default::default(),
            ta_tracking: Default::default(),
            async_activations: Vec::new(),
            dv_tracking: Default::default(),
            deleted_callable_intrinsics: rustc_hash::FxHashSet::default(),
            fn_name_override: crate::slot_table::SlotTable::default(),
            deleted_globals: rustc_hash::FxHashSet::default(),
            global_route_epoch: 0,
            #[cfg(jit_native)]
            jit_proto_slots: Default::default(),
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            ab_detach_epoch: 1,
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            ta_read_cache: Box::new([TaReadSlot::EMPTY; TA_READ_CACHE_LEN]),
            #[cfg(all(
                jit_native,
                not(any(feature = "meter-only", feature = "safe-sandbox"))
            ))]
            ta_read_cache_raw: 0,
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            dv_cache: DvCacheSlot::EMPTY,
            #[cfg(all(jit_native, not(any(feature = "meter-only", feature = "safe-sandbox"))))]
            dv_windows: [DvWindow::EMPTY; DV_WINDOWS],
            jit_route_dirty: 0,
            jit_global_route_ok: Vec::new(),
            strict_unresolvable_globals: Vec::new(),
            array_length_nonwritable: crate::slot_table::SlotSet::default(),
            array_js_len: crate::slot_table::SlotTable::default(),
            array_proto_has_index: false,
            super_called: crate::slot_table::SlotSet::default(),
            this_tdz: crate::slot_table::SlotSet::default(),
            super_this: crate::slot_table::SlotTable::default(),
            pending_ctor_proto: crate::slot_table::SlotTable::default(),
            private_fields: crate::slot_table::SlotTable::default(),
            private_name_ids: rustc_hash::FxHashMap::default(),
            eval_fn_idx: 0,
            closure_eval_scope: crate::vm::JitGuardedMap::new(),
            eval_scope_parent: Default::default(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_ambiguous: rustc_hash::FxHashMap::default(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_ns_slots: std::collections::HashMap::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_source_slots: std::collections::HashMap::new(),
            module_metas: Default::default(),
            module_func_ranges: Vec::new(),
            module_scopes: Vec::new(),
            module_scope_ranges: Vec::new(),
            eval_caller_scope: None,
            eval_link_scope: None,
            main_consts: None,
            main_lexicals: None,
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            lazy_func_ranges: Vec::new(),
            import_meta: 0,
            can_block: crate::env_var("ZIPP_CAN_BLOCK").map_or(true, |v| v != "0"),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_loading: std::collections::HashSet::new(),
            pending_module_body: None,
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_body_promise: std::collections::HashMap::new(),
            pending_module_body_marker: false,
            module_body_results: Default::default(),
            link_pending_deps: Vec::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            deferred_ns_cache: std::collections::HashMap::new(),
            deferred_ns_state: crate::vm::DeferredNsState::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            executing_modules: std::collections::HashSet::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_errors: std::collections::HashMap::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_dfs: std::collections::HashMap::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_dfs_stack: Vec::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_dfs_next: 0,
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_dfs_seg_base: 0,
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_link_stack: Vec::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_cycle_root: std::collections::HashMap::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_requests_cache: std::collections::HashMap::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_tla_cache: std::collections::HashMap::new(),
            active_realm: None,
            realm_globals: Vec::new(),
            realm_global_objs: crate::vm::RealmGuardedMap::new(),
            realm_fns: Default::default(),
            native_callee_realm: None,
            realm_throw_type_errors: Default::default(),
            async_waiters: Vec::new(),
            timer_queue: Vec::new(),
            timer_unref: rustc_hash::FxHashSet::default(),
            vm_start_mono_ms: crate::vm::clock::now_mono_ms(),
            #[cfg(not(feature = "wasm-single-agent"))]
            agent_shared: None,
            #[cfg(not(feature = "wasm-single-agent"))]
            agent_role: agents::AgentRole::Main,
            #[cfg(not(feature = "wasm-single-agent"))]
            broadcast_cb: Value::UNDEFINED,
            #[cfg(feature = "wasm-single-agent")]
            agent_reports: std::collections::VecDeque::new(),
            mailbox: std::sync::Arc::new(agents::Mailbox::default()),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            deferred_mods: rustc_hash::FxHashMap::default(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_pending_reexports: std::collections::HashMap::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_forward: std::collections::HashMap::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_canon_memo: std::collections::HashMap::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_real_dirs: rustc_hash::FxHashMap::default(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_spec_memo: std::collections::HashMap::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_pending_resolved: std::collections::HashMap::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_static_exports: std::collections::HashMap::new(),
            sloppy_eval_memo: Vec::new(),
            in_probe_sites: Vec::new(),
            obj_proto: 0,
            fn_proto: 0,
            function_ctor: 0,
            gen_fn_ctor: 0,
            gen_fn_proto: 0,
            async_fn_ctor: 0,
            async_fn_proto: 0,
            asyncgen_fn_ctor: 0,
            asyncgen_fn_proto: 0,
            arr_proto: 0,
            arr_proto_len: 0,
            array_ctor: 0,
            #[cfg(jit_native)]
            object_ctor: 0,
            global_fn_intrinsics: [0; crate::bytecode::GlobalFn::COUNT],
            regexp_method_intrinsics: [0; crate::bytecode::RegExpMethod::COUNT],
            str_split_intrinsic: 0,
            regexp_protocol_intrinsics: [0;
                crate::vm::proxy_regexp::REGEXP_PROTOCOL_INTRINSIC_COUNT],
            str_proto: 0,
            map_proto: 0,
            map_ctor: 0,
            set_ctor: 0,
            date_ctor: 0,
            #[cfg(jit_native)]
            cb_buf: [Value::UNDEFINED; crate::vm::inline_callback::CB_BUF],
            coll_intrinsic_memo: [[None; crate::vm::COLL_MEMO_NAMES]; 2],
            weakmap_intrinsic_memo: [None; 5],
            #[cfg(jit_native)]
            arr_iter_next_memo: (0, u32::MAX),
            str_proto_baseline: rustc_hash::FxHashMap::default(),
            arr_proto_baseline: rustc_hash::FxHashMap::default(),
            str_intrinsic_memo: [None; crate::vm::STR_MEMO_NAMES],
            arr_intrinsic_memo: [None; crate::vm::ARR_MEMO_NAMES],
            set_proto: 0,
            date_proto: 0,
            promise_proto: 0,
            num_proto: 0,
            bool_proto: 0,
            weakmap_proto: 0,
            weakset_proto: 0,
            weakref_proto: 0,
            finreg_proto: 0,
            error_protos: [0; 8],
            error_ctors: [0; 8],
            symbol_proto: 0,
            symbol_ctor: 0,
            bigint_proto: 0,
            bigint_ctor: 0,
            regexp_proto: 0,
            regexp_ctor: 0,
            regexp_string_iter_proto: 0,
            regexp_custom_state: 0,
            fn_custom_proto: 0,
            ta_base_ctor: 0,
            ta_base_proto: 0,
            ta_ctors: [0; 12],
            ta_protos: [0; 12],
            arraybuffer_ctor: 0,
            arraybuffer_proto: 0,
            dataview_ctor: 0,
            dataview_proto: 0,
            dataview_proto_shape: crate::shape::DICT,
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            dataview_proto_clean_ver: u32::MAX,
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            dataview_proto_vals_ptr: std::ptr::null(),
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            dataview_native_base: 0,
            dataview_numeric_getter_bits: [Value::UNDEFINED.bits(); 8],
            dataview_numeric_setter_bits: [Value::UNDEFINED.bits(); 8],
            dataview_bigint_bits: [Value::UNDEFINED.bits(); 4],
            sab_ctor: 0,
            sab_proto: 0,
            shared_buffers: Default::default(),
            immutable_buffers: Default::default(),
            pinned_buffers: Default::default(),
            error_stacks: Default::default(),
            script_name: None,
            jit_new_site: (super::super::error_stack::NO_JIT_SITE, 0),
            #[cfg(jit_native)]
            new_class_memo: (0, 0, 0, 0, 0),
            #[cfg(jit_native)]
            new_stored_memo: (0, 0, 0, 0, 0),
            fn_name_cells: crate::slot_table::SlotSet::default(),
            const_cells: crate::slot_table::SlotSet::default(),
            const_cells_nonempty: 0,
            fn_name_cells_nonempty: 0,
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            typed_module_cache: std::collections::HashMap::new(),
            pending_gen_callee: Value::UNDEFINED,
            #[cfg(jit_native)]
            ic_suspending: Value::UNDEFINED,
            gen_callee: crate::slot_table::SlotTable::default(),
            eval_script_gdi: false,
            eval_cjs_module: false,
            eval_lexical_globals: Default::default(),
            eval_const_globals: Default::default(),
            immutable_module_consts: Default::default(),
            eval_var_globals: Default::default(),
            eval_prelude_mode: false,
            arguments_objs: crate::slot_table::SlotTable::default(),
            gen_args_obj: Default::default(),
            gen_inline_ok: Vec::new(),
            module_base_dir: None,
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_root: None,
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_max_bytes: None,
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_read_bytes: std::collections::HashMap::new(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_total_bytes: 0,
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_load_depth: 0,
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_cache: std::collections::HashMap::new(),
            module_namespaces: Default::default(),
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_own: std::collections::HashMap::new(),
            closure_home: ClosureHomeTable::default(),
            closure_new_target: crate::slot_table::SlotTable::default(),
            finalize_shapes: rustc_hash::FxHashMap::default(),
            finalize_memo: [(u32::MAX, u16::MAX, 0); crate::vm::natives::FINALIZE_MEMO_SLOTS],
            #[cfg(not(feature = "safe-sandbox"))]
            species_witness: core::cell::Cell::new(crate::vm::ArraySpeciesWitness::default()),
            species_memo: core::cell::Cell::new((u32::MAX, 0, u32::MAX, 0, 0)),
            spreadable_memo: core::cell::Cell::new((u32::MAX, u32::MAX)),
            obj_proto_add_clear_ver: core::cell::Cell::new(u32::MAX),
            iter_result_shape: None,
            then_absent_shape: crate::shape::DICT,
            descriptor_shapes: [None; 2],
            step_tokens: vec![(u32::MAX, 0, 0); crate::vm::STEP_TOKEN_SLOTS].into_boxed_slice(),
            from_async_fn: None,
            async_dispose_fn: None,
            sync_dispose_shim_fn: None,
            weakref_ctor: 0,
            text_encoder_proto: 0,
            text_decoder_proto: 0,
            text_encoder_ctor: 0,
            text_decoder_ctor: 0,
            finreg_ctor: 0,
            weakmap_ctor: 0,
            weakset_ctor: 0,
            disposablestack_ctor: 0,
            disposablestack_proto: 0,
            dispose_stacks: rustc_hash::FxHashMap::default(),
            dispose_async_state: Vec::new(),
            asyncdisposablestack_ctor: 0,
            asyncdisposablestack_proto: 0,
            async_stacks: Default::default(),
            suppressederror_ctor: 0,
            suppressederror_proto: 0,
            shadowrealm_ctor: 0,
            shadowrealm_proto: 0,
            shadow_realms: Default::default(),
            shadow_fn_realm: Default::default(),
            abstractmodulesource_ctor: 0,
            abstractmodulesource_proto: 0,
            module_source_proto: 0,
            resolver_pair_next: 1,
            resolved_pairs: Vec::new(),
            promise_ctor_intrinsic: 0,
            promise_then_intrinsic: 0,
            promise_pristine_slots: None,
            promise_resolve_memo: (0, 0),
            array_then_memo: (0, 0),
            matchall_fast_slots: None,
            gc_runs: 0,
            matchall_spares: Default::default(),
            #[cfg(jit_native)]
            regexp_iter_protocol: std::cell::Cell::new(None),
            regexp_proto_fast_slots: std::cell::Cell::new(None),
            fn_proto_clean: std::cell::Cell::new(None),
            #[cfg(not(target_arch = "wasm32"))]
            realms: vec![rustc_hash::FxHashMap::default()], // realm 0 = main
            #[cfg(target_arch = "wasm32")]
            realms: Vec::new(),
            obj_realm: crate::vm::RealmGuardedMap::new(),
            realm_ctor_main: Default::default(),
            fn_proto_override: rustc_hash::FxHashMap::default(),
            instanceof_memo: vec![crate::vm::InstanceofMemo::EMPTY; crate::vm::INSTANCEOF_MEMO_SLOTS].into_boxed_slice(),
            #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
            instanceof_pair_memo: {
                let b = vec![
                    crate::vm::InstanceofPairMemo::EMPTY;
                    crate::vm::INSTANCEOF_PAIR_SLOTS
                ]
                .into_boxed_slice();
                b
            },
            #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
            instanceof_pair_memo_raw: 0,
            fn_props_gen: 0,
            fn_props_has_call: 0,
            fn_props_has_apply: 0,
            fn_props_has_bind: 0,
            #[cfg(jit_native)]
            es5_proto_memo: Vec::new(),
            #[cfg(jit_native)]
            es5_proto_memo_raw: 0,
            #[cfg(jit_native)]
            es5_proto_memo_occupied: Vec::new(),
            #[cfg(jit_native)]
            dict_prop_memo: Vec::new(),
            #[cfg(jit_native)]
            dict_prop_memo_raw: 0,
            #[cfg(jit_native)]
            shape_prop_memo: Vec::new(),
            #[cfg(jit_native)]
            shape_prop_memo_raw: 0,
            #[cfg(jit_native)]
            coll_lookup_memo: Vec::new(),
            #[cfg(jit_native)]
            coll_lookup_memo_raw: 0,
            #[cfg(jit_native)]
            arr_push_sub_cache: (0, 0, 0),
            #[cfg(jit_native)]
            arr_sub_proto_bits: 0,
            #[cfg(jit_native)]
            arr_sub_proto_ver: 0,
            #[cfg(jit_native)]
            arr_sub_proto_epoch: 0,
            init_prop_cache: [(0, 0); 1024],
            obj_proto_desc_clean_ver: std::cell::Cell::new(None),
            #[cfg(jit_native)]
            class_prop_memo: Vec::new(),
            #[cfg(jit_native)]
            class_prop_memo_raw: 0,
            #[cfg(jit_native)]
            prop_key_map: rustc_hash::FxHashMap::default(),
            #[cfg(jit_native)]
            prop_key_cache: Vec::new(),
            #[cfg(jit_native)]
            keyed_id_memo: Vec::new(),
            #[cfg(jit_native)]
            keyed_id_memo_raw: 0,
            #[cfg(jit_native)]
            keyed_slot_memo_raw: 0,
            #[cfg(jit_native)]
            keyed_get_ic: rustc_hash::FxHashMap::default(),
            #[cfg(jit_native)]
            keyed_set_ic: rustc_hash::FxHashMap::default(),
            #[cfg(any(not(feature = "wasm-no-fs-loader"), jit_native))]
            deferred_ns_nonempty: 0,
            #[cfg(jit_native)]
            fn_proto_shape: 0,
            #[cfg(jit_native)]
            fn_proto_call_slot: 0,
            #[cfg(jit_native)]
            fn_call_native_bits: 0,
            #[cfg(jit_native)]
            fn_proto_apply_slot: 0,
            #[cfg(jit_native)]
            fn_apply_native_bits: 0,
            #[cfg(jit_native)]
            array_ctor_bits: 0,
            #[cfg(jit_native)]
            array_is_array_bits: 0,
            #[cfg(jit_native)]
            proto_has_own_bits: 0,
            #[cfg(jit_native)]
            proto_to_string_bits: 0,
            #[cfg(any(feature = "node", jit_native))]
            obj_proto_setup_ver: u32::MAX,
            #[cfg(jit_native)]
            sym_iterator_bits: 0,
            #[cfg(jit_native)]
            arr_proto_iter_slot_ptr: 0,
            #[cfg(jit_native)]
            arr_proto_iter_ver: u32::MAX,
            #[cfg(jit_native)]
            str_proto_cca_slot_ptr: 0,
            #[cfg(jit_native)]
            str_proto_cca_fn_bits: 0,
            fn_proto_readonly: rustc_hash::FxHashSet::default(),
            objproto_method_memo: [(crate::shape::DICT, 0, 0); 3],
            is_htmldda: Default::default(),
            htmldda_idx: u32::MAX,
            htmldda_scalar_enabled: crate::env_var_os("ZIPP_NO_HTMLDDA_SCALAR").is_none(),
            #[cfg(jit_native)]
            typeof_special_max: u32::MAX,
            proxy_ctor: 0,
            temporal_ns: 0,
            duration_ctor: 0,
            duration_proto: 0,
            plaindate_ctor: 0,
            plaindate_proto: 0,
            plaintime_ctor: 0,
            plaintime_proto: 0,
            plaindatetime_ctor: 0,
            plaindatetime_proto: 0,
            instant_ctor: 0,
            instant_proto: 0,
            plainyearmonth_ctor: 0,
            plainyearmonth_proto: 0,
            plainmonthday_ctor: 0,
            plainmonthday_proto: 0,
            zoneddatetime_ctor: 0,
            zoneddatetime_proto: 0,
            #[cfg(not(feature = "wasm-lite"))]
            zdt_tz: Default::default(),
            #[cfg(not(feature = "wasm-lite"))]
            temporal_cal: Default::default(),
            intl_ns: 0,
            intl_ctors: [0; crate::vm::native::INTL_KINDS],
            intl_protos: [0; crate::vm::native::INTL_KINDS],
            #[cfg(not(feature = "wasm-lite"))]
            #[cfg(not(feature = "wasm-lite"))]
            intl_fallback_syms: Default::default(),
            symbol_counter: 0,
            symbol_registry: rustc_hash::FxHashMap::default(),
            symbol_keys: rustc_hash::FxHashMap::default(),
            symbols_fresh: Vec::new(),
            iterator_proto_root: 0,
            iterator_helper_proto: 0,
            gen_proto: 0,
            asyncgen_proto: 0,
            default_array_iter: Value::UNDEFINED,
            default_array_iter_next: Value::UNDEFINED,
            default_set_iter: Value::UNDEFINED,
            default_map_iter: Value::UNDEFINED,
            default_string_iter: Value::UNDEFINED,
            default_ta_iter: Value::UNDEFINED,
            iter_proto_memo: Default::default(),
            gen_next_memo: Default::default(),
            gen_return_memo: Default::default(),
            #[cfg(jit_native)]
            gen_iter_memo: Default::default(),
            #[cfg(jit_native)]
            gen_chain: Vec::new(),
            iter_method_memo: Default::default(),
            #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
            array_iter_witness: Default::default(),
            array_subproto_iter_memo: Default::default(),
            regexp_proto_slots: Default::default(),
            #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
            str_match_slot_memo: std::cell::Cell::new((u32::MAX, 0)),
            throw_type_error: Value::UNDEFINED,
            iterator_ctor: 0,
            dollar262: 0,
            host_262: true,
            array_iter_proto: 0,
            map_iter_proto: 0,
            set_iter_proto: 0,
            string_iter_proto: 0,
            global_this: 0,
            #[cfg(jit_native)]
            global_this_bits: Value::UNDEFINED.bits(),
            rng_state: 0x9E37_79B9_7F4A_7C15, // fixed seed (golden-ratio constant)
            #[cfg(jit_native)]
            jit: {
                let mut jit = crate::codegen::Jit::new();
                jit.opt_worker = opt_worker;
                // A Python program compiles only its Python-emitted bodies;
                // see `Jit::set_python_program`.
                jit.set_python_program(program.python_natives, &program.functions);
                #[cfg(feature = "php")]
                jit.set_php_program(program.php_natives, &program.functions);
                #[cfg(feature = "rust")]
                jit.set_rust_program(program.rust_natives, &program.functions);
                jit.set_large_program_thresholds(
                    program.functions.len(),
                    program.python_natives,
                    program.php_natives || program.rust_natives,
                );
                jit
            },
            
            #[cfg(jit_native)]
            jit_enabled: jit_wanted(program),
            #[cfg(jit_native)]
            jit_refused: crate::env_var_os("ZIPP_NOJIT").is_some(),
            #[cfg(jit_native)]
            jit_recurse_depth: 0,
            #[cfg(jit_native)]
            jit_call_cap: super::super::native_call_cap(),
            #[cfg(jit_native)]
            jit_tierc_activation: TiercActivationState::EMPTY,
            #[cfg(jit_native)]
            jit_tierc_activation_stack: ActivationRootStack::EMPTY,
            #[cfg(jit_native)]
            osr_deopt_exempt: false,
            iter_raw_step: (Value::UNDEFINED, Value::UNDEFINED),
            #[cfg(jit_native)]
            jit_const_strings: Vec::new(),
            #[cfg(jit_native)]
            jit_big_literals: rustc_hash::FxHashMap::default(),
            #[cfg(jit_native)]
            jit_const_strings_old: 0,
            #[cfg(jit_native)]
            const_props_rooted_fns: rustc_hash::FxHashSet::default(),
            #[cfg(jit_native)]
            mi_cache: Vec::new(),
            #[cfg(jit_native)]
            mi_runs: Vec::new(),
            // The sentinel version never equals a live object's, so the first
            // use recomputes against the real `%Function.prototype%`.
            #[cfg(jit_native)]
            ci_pristine: crate::vm::CiPristine::EMPTY,
            ta_len_base: (0, 0, 0),
            ta_len_kind_ver: [0; 12],
            ta_len_kinds: 0,
            ta_meth_kind_ver: [0; 12],
            ta_meth_kinds: 0,
            ta_meth_slots: vec![(u32::MAX, 0); crate::vm::native::TA_PROTO_METHODS.len()].into_boxed_slice(),
            ta_species_memo: [(u32::MAX, u32::MAX, u32::MAX, 0, 0); 12],
            #[cfg(jit_native)]
            reg_capacity: 0,
            #[cfg(jit_native)]
            regs_end_raw: 0,
            #[cfg(jit_native)]
            regs_hw: 0,
            // 0 until set_gc_floor() runs after setup; until then nothing is
            // collectable, so an early GC (if any) is a no-op.
            gc_floor: 0,
            #[cfg(not(feature = "safe-sandbox"))]
            gc_lock: 0,
            #[cfg(feature = "safe-sandbox")]
            gc_lock: std::rc::Rc::new(std::cell::Cell::new(0)),
            gc_stress: crate::env_var_os("ZIPP_GC_STRESS").is_some(),
            weak_containers: Default::default(),
            weak_young_entries: Vec::new(),
            weak_nonmap_containers: Vec::new(),
            key_str_fresh: Vec::new(),
            prototypes_fresh: Vec::new(),
            kept_alive: rustc_hash::FxHashSet::default(),
            host_result_roots: Vec::new(),
            #[cfg(jit_native)]
            new_sites: Vec::new(),
            #[cfg(feature = "node")]
            node_installed: false,
            #[cfg(feature = "node")]
            node_partial: [String::new(), String::new()],
            #[cfg(feature = "node")]
            node_exit_hook: Value::UNDEFINED,
            #[cfg(feature = "node")]
            node_tick_hook: Value::UNDEFINED,
            #[cfg(feature = "node")]
            node_tick_pending: false,
            #[cfg(feature = "node")]
            node_host: Value::UNDEFINED,
            #[cfg(feature = "node")]
            node_outer: Vec::new(),
            #[cfg(feature = "node")]
            node_cjs: Value::UNDEFINED,
            #[cfg(not(feature = "wasm-no-fs-loader"))]
            module_texts: rustc_hash::FxHashMap::default(),
            #[cfg(feature = "php")]
            php_output: Vec::new(),
            #[cfg(feature = "php")]
            php_included: rustc_hash::FxHashSet::default(),
            #[cfg(feature = "php")]
            php_gd_images: Vec::new(),
            #[cfg(feature = "php")]
            php_fast: None,
            #[cfg(feature = "php")]
            php_empty_cow_arr: Value::UNDEFINED,
            #[cfg(feature = "rust")]
            rust_output: Vec::new(),
            #[cfg(feature = "rust")]
            rust_stderr: Vec::new(),
            #[cfg(feature = "rust")]
            rust_state: None,
            #[cfg(feature = "webassembly")]
            wasm: None,
            #[cfg(feature = "webassembly")]
            wasm_resident: 0,
            #[cfg(feature = "webassembly")]
            wasm_ns: Value::UNDEFINED,
            #[cfg(feature = "webassembly")]
            wasm_layer: Value::UNDEFINED,
            uncaught_timer_throw: None,
            #[cfg(feature = "plugin-host")]
            plugin_natives: Vec::new(),
            #[cfg(feature = "plugin-host")]
            plugin_states: rustc_hash::FxHashMap::default(),
            #[cfg(feature = "plugin-host")]
            plugin_last_error: None,
            #[cfg(feature = "plugin-host")]
            plugin_raw_output: String::new(),
        };
        if vm.gc_stress {
            vm.heap.set_jit_slow_flag(crate::heap::JIT_SLOW_GC_STRESS, true);
        }
        if !vm.htmldda_scalar_enabled {
            vm.heap.set_jit_slow_flag(crate::heap::JIT_SLOW_TRUTHY_HEAP, true);
        }
        #[cfg(jit_native)]
        {
            vm.jit.hot.globals_raw = vm.globals_raw;
            vm.jit.hot.route_dirty = vm.jit_route_dirty;
            vm.derived_ctor_stack_raw =
                (&*vm.derived_ctor_stack as *const DerivedCtorStack) as u64;
        }
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        {
            vm.instanceof_pair_memo_raw = vm.instanceof_pair_memo.as_ptr() as u64;
        }
        #[cfg(all(
            jit_native,
            not(any(feature = "meter-only", feature = "safe-sandbox"))
        ))]
        {
            vm.ta_read_cache_raw = vm.ta_read_cache.as_ptr() as u64;
        }
        vm
    }

    /// Whether the fused array kernels and the off-frame method inliner may
    /// run.
    ///
    /// Both execute user code natively or in Rust with no interpreter loop and
    /// no VM pointer to charge against — the fused kernels take neither
    /// (`codegen::kernels`), and `try_method_inline` evaluates a callee body
    /// off-frame entirely outside `run_loop`. The compiled-code metering does
    /// not reach either of them, so a metered VM declines them rather than
    /// leaving a native path a script can spend unbounded work in. Both are
    /// throughput optimisations; correctness never depended on them.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn jit_fused_ok(&self) -> bool {
        #[cfg(feature = "instrument")]
        if self.jit.metered() {
            return false;
        }
        // A Python program's JavaScript runtime stays interpreted
        // (`Jit::set_python_program`), its callbacks included.
        self.jit_enabled && !self.jit.runtime_interpreted()
    }

    /// Slots of `globals` / `global_gens` to charge as resident. The native
    /// profile reserves a large eval pool as untouched address space and only
    /// the live length is ever written; the small-pool profiles (hardened,
    /// wasm linear memory) keep charging the whole reservation.
    fn global_pool_resident_slots(&self) -> usize {
        #[cfg(not(any(feature = "safe-sandbox", target_arch = "wasm32")))]
        {
            self.globals.len()
        }
        #[cfg(any(feature = "safe-sandbox", target_arch = "wasm32"))]
        {
            self.globals.capacity()
        }
    }

    fn vm_core_resident_bytes(&self) -> usize {
        self.regs
            .capacity()
            .saturating_mul(std::mem::size_of::<Value>())
            .saturating_add(
                self.frames
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Frame>()),
            )
            .saturating_add(
                self.global_pool_resident_slots()
                    .saturating_mul(std::mem::size_of::<Value>()),
            )
            .saturating_add(
                self.regexp_last
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Value>()),
            )
            .saturating_add(
                self.eval_funcs
                    .capacity()
                    .saturating_add(self.funcs.capacity())
                    .saturating_mul(std::mem::size_of::<&crate::bytecode::FuncProto>()),
            )
            .saturating_add(
                self.eval_classes
                    .capacity()
                    .saturating_mul(std::mem::size_of::<&crate::bytecode::ClassDef>()),
            )
            .saturating_add(
                self.class_values
                    .capacity()
                    .saturating_mul(std::mem::size_of::<ClassSlot>()),
            )
            .saturating_add(
                self.microtasks
                    .capacity()
                    .saturating_add(self.active_microtasks.capacity())
                    .saturating_mul(std::mem::size_of::<Microtask>()),
            )
            .saturating_add(Self::hash_set_resident_bytes(&self.weak_containers))
            .saturating_add(Self::hash_set_resident_bytes(&self.kept_alive))
            .saturating_add(
                self.pending_yield_handlers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Handler>()),
            )
            .saturating_add(
                self.async_activations
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(
                self.global_pool_resident_slots()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(
                self.array_stringify_active
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(
                self.module_func_ranges
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u32, u32, u32)>()),
            )
            .saturating_add(
                self.link_pending_deps
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Value>()),
            )
            .saturating_add(
                self.timer_queue
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(clock::Instant, Value)>()),
            )
            .saturating_add(self.idx_key_scratch.capacity())
            .saturating_add(
                self.regex_program_audit_scratch
                    .borrow()
                    .capacity()
                    .saturating_mul(std::mem::size_of::<RegexAuditEntry>()),
            )
            .saturating_add(self.sloppy_eval_memo.capacity())
            .saturating_add(
                self.in_probe_sites
                    .iter()
                    .map(|s| s.as_deref().map_or(0, |s| s.len() * 4))
                    .sum::<usize>()
                    .saturating_add(self.in_probe_sites.capacity() * std::mem::size_of::<Option<Box<[u32]>>>()),
            )
    }

    /// Conservative bytes reserved by a hash table's bucket allocation.
    ///
    /// `HashMap::capacity` intentionally hides its raw bucket/control layout.
    /// Two entry widths per reported slot is the same stable, conservative
    /// approximation used by `ObjMap`'s numeric index: it covers load-factor
    /// slack and control bytes without depending on libstd/hashbrown internals.
    #[inline]
    fn hash_map_resident_bytes<K, V, S>(map: &std::collections::HashMap<K, V, S>) -> usize {
        map.capacity()
            .saturating_mul(std::mem::size_of::<(K, V)>().saturating_mul(2))
    }

    #[inline]
    fn hash_set_resident_bytes<T, S>(set: &std::collections::HashSet<T, S>) -> usize {
        set.capacity()
            .saturating_mul(std::mem::size_of::<T>().saturating_mul(2))
    }

    /// Reserved allocations in the private-element side tables.  These are
    /// especially important for a sandbox: every instance clones every field
    /// name, so one long source identifier can otherwise amplify into an
    /// unmetered allocation per constructed object.
    fn private_side_table_resident_bytes(&self) -> usize {
        let mut n = self
            .private_fields
            .resident_bytes()
            .saturating_add(Self::hash_map_resident_bytes(&self.private_name_ids))
            .saturating_add(self.method_brand.resident_bytes())
            .saturating_add(self.ctor_owner.resident_bytes())
            .saturating_add(Self::hash_map_resident_bytes(&self.brand_private_names))
            .saturating_add(Self::hash_map_resident_bytes(&self.priv_keys))
            .saturating_add(Self::hash_map_resident_bytes(&self.brand_owner));

        for fields in self.private_fields.values() {
            n = n.saturating_add(
                fields
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u64, u32, Value)>()),
            );
        }
        n = self
            .private_name_ids
            .keys()
            .fold(n, |n, name| n.saturating_add(name.len()));
        // An `Rc<str>` holds its two counts beside the text.
        n = self
            .priv_keys
            .values()
            .fold(n, |n, key| n.saturating_add(key.len()).saturating_add(2 * std::mem::size_of::<usize>()));
        for brands in self.method_brand.values() {
            n = n.saturating_add(brands.capacity().saturating_mul(std::mem::size_of::<u64>()));
        }
        for names in self.brand_private_names.values() {
            n = n.saturating_add(
                names
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(String, u8)>()),
            );
            n = names
                .iter()
                .fold(n, |n, (name, _)| n.saturating_add(name.capacity()));
        }
        n
    }

    /// Reserved allocations in the lazy Map/Set SameValueZero indexes.  The
    /// backing keys/values remain charged on their heap objects; this covers
    /// only the VM-owned hash directory and each index's flat bucket Vec, and
    /// the entry numbers of the compacted ones.
    fn collection_index_resident_bytes(&self) -> usize {
        let index = self.collection_index.values().fold(
            self.collection_index.resident_bytes(),
            |n, index| n.saturating_add(index.resident_bytes()),
        );
        self.coll_numbers.values().fold(
            index.saturating_add(self.coll_numbers.resident_bytes()),
            |n, numbers| n.saturating_add(numbers.resident_bytes()),
        )
    }

    /// Bytes retained by unique compiled RegExp programs reachable from heap
    /// objects (including ASCII twins) or the compile cache. `Arc` identities
    /// are sorted and deduplicated so species clones and cache references are
    /// charged once, matching the allocator rather than the JS object count.
    fn regex_program_resident_bytes(&self) -> usize {
        let mut programs = self.regex_program_audit_scratch.borrow_mut();
        programs.clear();
        self.heap.visit_regexp_programs(|program| {
            programs.push(regex_audit_entry(
                std::sync::Arc::as_ptr(program) as usize,
                program.resident_bytes(),
            ));
        });
        for program in self.regex_compile_cache.values() {
            programs.push(regex_audit_entry(
                std::sync::Arc::as_ptr(program) as usize,
                program.resident_bytes(),
            ));
        }
        for core in self.regex_core_cache.iter().flatten() {
            programs.push(regex_audit_entry(
                std::sync::Arc::as_ptr(&core.regex) as usize,
                core.regex.resident_bytes(),
            ));
            if let Some(Some(twin)) = core.ascii_twin.get() {
                programs.push(regex_audit_entry(
                    std::sync::Arc::as_ptr(twin) as usize,
                    twin.resident_bytes(),
                ));
            }
        }
        // The standard sort, not `cold_sort`: the periodic heap audit runs
        // this over every compiled program into a reused scratch buffer, and
        // the shared sort's two allocations and indirect comparisons made
        // RegExp compilation 1.6-2.7x slower in the WebAssembly screen. One
        // `Arc` always reports the same size, so ordering by (identity, size)
        // groups each program's references together.
        programs.sort_unstable();
        programs.dedup_by_key(|entry| regex_audit_parts(*entry).0);
        programs.iter().fold(0usize, |bytes, &entry| {
            bytes.saturating_add(regex_audit_parts(entry).1)
        })
    }

    /// Reconcile capacity growth within existing heap objects and side tables.
    /// This is also the public resident-byte figure: reporting and enforcement
    /// must not disagree about allocations that only the periodic audit sees.
    pub(crate) fn audit_heap_bytes(&self) -> usize {
        let total = self.audit_heap_bytes_inner();
        // `audit_resident_bytes` reconciles the heap's O(1) figure before
        // returning, so the remainder is exactly the non-heap part.
        self.heap_audit_extra
            .set(total.saturating_sub(self.heap.resident_bytes()));
        total
    }

    fn audit_heap_bytes_inner(&self) -> usize {
        // Grow/reuse the RegExp audit scratch first so vm_core_resident_bytes
        // below includes its current capacity in this same audit.
        let regex_program_bytes = self.regex_program_resident_bytes();
        let mut n = self
            .heap
            .audit_resident_bytes()
            .saturating_add(self.vm_core_resident_bytes())
            .saturating_add(self.private_side_table_resident_bytes())
            .saturating_add(self.collection_index_resident_bytes())
            .saturating_add(regex_program_bytes);
        n = self.frames.iter().fold(n, |n, frame| {
            n.saturating_add(
                frame
                    .handlers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Handler>()),
            )
        });
        if let Some((_, _, handlers)) = &self.pending_await {
            n = n.saturating_add(
                handlers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Handler>()),
            );
        }
        for table in [&self.fn_props, &self.arr_props] {
            n = n.saturating_add(table.resident_bytes());
            n = table
                .values()
                .fold(n, |n, map| n.saturating_add(map.resident_bytes()));
        }
        n = n
            .saturating_add(self.proto_of.resident_bytes())
            .saturating_add(self.error_stacks.resident_bytes())
            .saturating_add(self.array_length_nonwritable.resident_bytes())
            .saturating_add(self.regexp_result_props.resident_bytes())
            .saturating_add(self.array_js_len.resident_bytes())
            .saturating_add(self.arguments_objs.resident_bytes());
        // The table accounts for inline frames. Longer stacks and cached
        // text own their payloads outside the table.
        n = self.error_stacks.values().fold(n, |n, stack| n.saturating_add(stack.payload_bytes()));
        // WebAssembly memories and tables, outside every heap object: what
        // their runtime's limiter granted.
        #[cfg(feature = "webassembly")]
        {
            n = n.saturating_add(self.wasm_resident);
        }
        n = self.regexp_exact_source.values().fold(
            n.saturating_add(Self::hash_map_resident_bytes(&self.regexp_exact_source)),
            |n, bytes| n.saturating_add(bytes.capacity()),
        );
        n = self.regex_compile_cache.keys().fold(
            n.saturating_add(Self::hash_map_resident_bytes(&self.regex_compile_cache)),
            |n, (source, flags, _)| {
                n.saturating_add(source.capacity())
                    .saturating_add(flags.capacity())
            },
        );
        n = n
            .saturating_add(
                self.regex_core_cache
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Option<std::sync::Arc<crate::heap::RegExpCore>>>()),
            )
            .saturating_add(
                self.gc_mark_stack
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(self.gc_ephemerons.resident_bytes())
            .saturating_add(
                self.weak_young_entries
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(u32, usize)>()),
            );
        n = self.eval_global_map.keys().fold(
            n.saturating_add(Self::hash_map_resident_bytes(&self.eval_global_map)),
            |n, key| n.saturating_add(key.capacity()),
        );
        n = self.eval_global_names.values().fold(
            n.saturating_add(Self::hash_map_resident_bytes(&self.eval_global_names)),
            |n, name| n.saturating_add(name.capacity()),
        );
        n = n.saturating_add(Self::hash_map_resident_bytes(&self.main_global_index));
        n = self.fn_ctor_cache.keys().fold(
            n.saturating_add(Self::hash_map_resident_bytes(&self.fn_ctor_cache)),
            |n, key| n.saturating_add(key.len()),
        );
        n = self.direct_eval_entries.iter().fold(
            n.saturating_add(Self::hash_map_resident_bytes(&self.direct_eval_cache))
                .saturating_add(
                    self.direct_eval_entries.capacity()
                        * std::mem::size_of::<crate::vm::DirectEvalEntry>(),
                ),
            |n, e| n.saturating_add(e.src.len()),
        );
        n = self.pool_slot_names.values().fold(
            n.saturating_add(Self::hash_map_resident_bytes(&self.pool_slot_names)),
            |n, name| match name {
                crate::vm::PoolSlotName::Module(s) | crate::vm::PoolSlotName::Realm(s) => {
                    n.saturating_add(s.len())
                }
            },
        );
        n = self.deleted_globals.iter().fold(
            n.saturating_add(Self::hash_set_resident_bytes(&self.deleted_globals)),
            |n, key| n.saturating_add(key.capacity()),
        );
        n = self.symbol_registry.keys().fold(
            n.saturating_add(Self::hash_map_resident_bytes(&self.symbol_registry)),
            |n, key| n.saturating_add(key.capacity()),
        );
        let n = self.symbol_keys.keys().fold(
            n.saturating_add(Self::hash_map_resident_bytes(&self.symbol_keys)),
            |n, key| n.saturating_add(key.capacity()),
        );
        #[cfg(feature = "instrument")]
        if let Some(rec) = self.instr_rec.as_ref() {
            // Preserve the non-Heap part of this exact total for O(1)
            // enforcement between audits. In particular, a JIT-enabled VM's
            // pinned register allocation is real resident memory but is not
            // part of `Heap::resident_bytes()`.
            rec.heap_audit_non_heap
                .set(n.saturating_sub(self.heap.resident_bytes()));
            // The slot table's doubling guard weighs the same figure.
            self.heap.non_heap_resident.set(rec.heap_audit_non_heap.get());
            // This total holds every program retained by now. One admitted
            // just before it, and retained just after, waits a walk longer.
            let [since, before] = &rec.external_bytes_admitted;
            before.set(since.replace(0));
        }
        n
    }

    /// Payload-aware resident VM estimate — see `embed::ScriptState::heap_bytes`:
    /// the audit with the heap's payload at its high-water mark, so the figure
    /// an embedder reads stays monotonic. A ceiling is enforced against the
    /// audit itself, which counts the payload alive now
    /// ([`crate::heap::Heap::resident_bytes`]).
    pub(crate) fn heap_bytes(&self) -> usize {
        let live = self.audit_heap_bytes();
        live.saturating_add(
            self.heap
                .resident_peak_bytes()
                .saturating_sub(self.heap.resident_bytes()),
        )
    }

    /// The O(1) resident figure for headroom checks that run per operation
    /// (the RegExp limits on every exec). It is the heap's own estimate plus
    /// nothing else: VM-owned side tables are only counted by the audit walk,
    /// which the strided preflight and host-boundary reads still perform.
    #[cfg(feature = "safe-sandbox")]
    #[inline]
    pub(crate) fn heap_bytes_estimate(&self) -> usize {
        self.heap
            .resident_bytes()
            .saturating_add(self.heap_audit_extra.get())
    }

    /// Force the JIT on/off (overrides the `ZIPP_NOJIT` default). Used by the
    /// test suite to run a program both ways and assert the outputs match.
    #[cfg(jit_native)]
    #[allow(dead_code)] // used by the differential test harness (run_nojit)
    pub(crate) fn set_jit_enabled(&mut self, on: bool) {
        self.jit_refused = !on || crate::env_var_os("ZIPP_NOJIT").is_some();
        self.jit_enabled = on && a64_jit_allowed();
    }

    #[cfg(all(test, jit_native, target_arch = "aarch64"))]
    pub(crate) fn arm_jit_compiled_count(&self) -> usize {
        crate::codegen::a64::bodies()
    }

    /// Attach a step budget / abort flag / trace recorder to this VM.
    ///
    /// The JIT stays ON. Compiled code charges the budget itself — once per
    /// basic block, by that block's exact instruction count, against
    /// `Vm::jit_steps` (see `codegen::meter`) — so a native loop is bounded by
    /// the same counter the interpreter uses. Code compiled BEFORE this call
    /// carries no charge, so `Jit::set_meter` throws it away.
    ///
    /// Tracing is the exception, and `enter_trace_mode` below is where the JIT
    /// actually goes off: a trace has to be a complete instruction-by-instruction
    /// record, and native code produces no rows at all.
    #[cfg(feature = "instrument")]
    pub(crate) fn set_instrumentation(&mut self, mut rec: super::super::instrument::Recorder) {
        // Whatever was set on the recorder before it was installed decides
        // whether the dispatch hook may take its short path.
        rec.refresh_slow();
        // A heap the replaced budget left at its ceiling is still there:
        // the next `set_heap_limit` collects it (f2i-com/zipp.org#73).
        if let Some(old) = self.instr_rec.as_ref() {
            rec.heap_ceiling_reached |= old.heap_ceiling_reached();
            rec.heap_ceiling_carried |= old.heap_ceiling_carried;
        }
        self.instr_rec = Some(Box::new(rec));
        // The new recorder's own countdown is the whole of it: the next step
        // takes the hook's slow path, which schedules the first countdown.
        #[cfg(all(feature = "instrument", not(feature = "meter-only")))]
        {
            self.step_hot = 0;
        }
        #[cfg(jit_native)]
        {
            // Safe to read now that `instr_rec` is set: the offset is relative to
            // the VM pointer, which every compiled body is handed afresh on each
            // native entry, so it survives this `Vm` being moved.
            if let Some(off) = self.meter_offset() {
                self.jit
                    .set_meter(crate::codegen::meter::Meter { steps_off: off });
            }
        }
        
    }

    /// Switch the JIT off for this VM's lifetime, because a trace is being
    /// recorded.
    ///
    /// `try_run_jit` runs a whole function activation natively and `try_run_osr`
    /// a whole loop region; neither iterates the interpreter loop the trace hook
    /// lives in. A JIT'd hot loop would therefore leave NO rows behind while the
    /// program still returned the right answer — a proof over that trace would
    /// attest to an execution that never happened. Metering can be made to work
    /// natively (it is a counter); a trace cannot.
    #[cfg(all(feature = "instrument", not(feature = "meter-only")))]
    pub(crate) fn enter_trace_mode(&mut self) {
        #[cfg(jit_native)]
        {
            self.jit_enabled = false;
            self.jit_refused = true;
        }
    }
}

#[cfg(all(
    test,
    jit_native
))]
mod module_jit_eligibility_tests {
    use super::module_func_range_contains;

    #[test]
    fn only_recorded_half_open_module_ranges_accept_runtime_function_ids() {
        // Model module A, two eval/new-Function gaps, module B, another gap,
        // and module C. Dynamic functions interleaved in those gaps must never
        // become eligible merely because a later module was installed.
        let ranges = [(10, 13, 101), (17, 19, 102), (25, 30, 103)];
        for id in [10, 11, 12, 17, 18, 25, 26, 27, 28, 29] {
            assert!(module_func_range_contains(&ranges, id), "module fn{id}");
        }
        for id in [9, 13, 14, 15, 16, 19, 20, 24, 30, 31] {
            assert!(
                !module_func_range_contains(&ranges, id),
                "eval/new-Function gap fn{id}"
            );
        }
    }
}
