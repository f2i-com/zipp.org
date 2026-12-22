// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;

impl<'p> Vm<'p> {
    /// What this VM has left under its retained-plan ceilings: the bound a
    /// compile of code it is about to install keeps its plans within
    /// (`PlanBudget`), so that [`Vm::admit_static_key_plans`] charges them.
    pub(crate) fn static_key_plan_budget(&self) -> crate::bytecode::PlanBudget {
        crate::bytecode::PlanBudget {
            sites: crate::bytecode::STATIC_KEY_PLAN_VM_MAX_SITES.saturating_sub(self.static_key_plan_sites),
            bytes: crate::bytecode::STATIC_KEY_PLAN_MAX_RETAINED_BYTES
                .saturating_sub(self.static_key_plan_retained_bytes),
        }
    }

    /// Bound plans retained across independently-created Compiler instances.
    /// This is optimization-only: when an incoming eval/module would exceed
    /// the VM-lifetime site or conservative-byte ceiling, rewrite every planned
    /// allocation to the exact legacy capacity hint and drop all plan Arcs.
    /// Charging is deliberately monotonic even if a later preparation phase
    /// fails, matching the dynamic-source attempt budget and remaining safe.
    ///
    /// A program compiled within [`Vm::static_key_plan_budget`] and admitted
    /// before anything else is installed always fits, which is how installed
    /// code comes to hold one-step `FinalizeObject` literals. One that holds
    /// them and does not fit (it was compiled against another budget) keeps
    /// those sites' plans, charged: a finalize site cannot be rewritten in
    /// place, and its plan gone is an InternalError at the literal.
    #[inline(never)]
    pub(crate) fn admit_static_key_plans(&mut self, program: &mut crate::bytecode::Program) {
        let incoming = crate::bytecode::static_key_plan_usage(&program.functions);
        let fits = incoming.is_some_and(|(sites, bytes)| {
            self.static_key_plan_sites
                .checked_add(sites)
                .is_some_and(|n| n <= crate::bytecode::STATIC_KEY_PLAN_VM_MAX_SITES)
                && self
                    .static_key_plan_retained_bytes
                    .checked_add(bytes)
                    .is_some_and(|n| n <= crate::bytecode::STATIC_KEY_PLAN_MAX_RETAINED_BYTES)
        });
        if fits {
            let (sites, bytes) = incoming.expect("checked above");
            self.static_key_plan_sites += sites;
            self.static_key_plan_retained_bytes += bytes;
            return;
        }

        for func in &mut program.functions {
            let hints: Vec<u16> = func
                .static_key_plans
                .iter()
                .map(|plan| plan.len().min(u16::MAX as usize) as u16)
                .collect();
            let mut finalized: Vec<u16> = Vec::new();
            for instr in &mut func.code {
                match *instr {
                    Instr::NewPlannedObject { dst, plan } => {
                        *instr = Instr::NewObject {
                            dst,
                            hint: hints.get(plan as usize).copied().unwrap_or(0),
                        };
                    }
                    Instr::FinalizeObject { plan, .. } => finalized.push(plan),
                    _ => {}
                }
            }
            if finalized.is_empty() {
                func.static_key_plans.clear();
                continue;
            }
            // The plans the one-step sites name stay where they are (a plan
            // is named by its index), the rest give way to an empty one.
            for (idx, plan) in func.static_key_plans.iter_mut().enumerate() {
                if !finalized.contains(&(idx as u16)) {
                    *plan = crate::bytecode::StaticKeyPlan::new(Vec::new());
                    continue;
                }
                self.static_key_plan_sites = self.static_key_plan_sites.saturating_add(1);
                if plan.runtime_valid() {
                    if let Some(bytes) = crate::bytecode::static_key_plan_retained_charge(plan.keys()) {
                        self.static_key_plan_retained_bytes =
                            self.static_key_plan_retained_bytes.saturating_add(bytes);
                    }
                }
            }
        }
    }

    /// Install a compiled eval/module Program into the live realm (remap its global
    /// slots, function ids, and class ids onto the running tables; hoist `var`s and
    /// top-level functions) and run its top-level function to completion, returning
    /// the completion value.
    /// Phases 1-5: remap the program's global slots onto live slots (the `gmap`),
    /// install its functions + classes, and hoist vars/functions — WITHOUT running
    /// the top-level body. Returns the slot map, base function and candidate
    /// immutable module declarations (compile slots). The loader must exclude
    /// imports and wait for synchronous fulfillment before publishing constants.
    pub(crate) fn prepare_eval_program(
        &mut self,
        mut eval_prog: crate::bytecode::Program,
        module: bool,
        caller_home: Option<u32>,
        var_env_global: bool,
        eval_scope_idx: Option<u32>,
        import_aliases: Option<&rustc_hash::FxHashMap<u32, u32>>,
        self_aliases: Option<&rustc_hash::FxHashMap<u32, u32>>,
        prealloc: Option<&rustc_hash::FxHashMap<u32, u32>>,
        // The caller has charged the program's object-literal plans already
        // (`admit_static_key_plans`): a module does at its compile, ahead of
        // the dependencies its imports install before it is prepared.
        plans_admitted: bool,
    ) -> Result<(Vec<u32>, u32, Vec<u32>), Thrown> {
        use crate::bytecode::Instr;
        // Eval and confined modules share these stable-address tables. Bound
        // their concrete additions before global-map/GDI mutation and before
        // any FuncProto/ClassDef is leaked into the VM-lifetime tables.
        #[cfg(feature = "instrument")]
        self.instrument_dynamic_code_install(eval_prog.functions.len(), eval_prog.classes.len())
            .map_err(|message| Thrown(message.into()))?;
        if !plans_admitted {
            self.admit_static_key_plans(&mut eval_prog);
        }
        // A $262.evalScript: SCRIPT GlobalDeclarationInstantiation semantics
        // for THIS program only (lexical-collision SyntaxErrors, realm-
        // persistent lexicals, non-configurable brandNew var/fn bindings).
        let script_gdi = std::mem::take(&mut self.eval_script_gdi);
        // A direct eval in a module's code: the module scope its free names
        // resolve in. And whether this program holds a direct eval itself: a
        // module that does keeps its scope by name, and an eval program that
        // does passes the scope it was given on to its functions.
        let link_scope = std::mem::take(&mut self.eval_link_scope).filter(|_| !module);
        let cache_entry = self.eval_cache_entry.take().filter(|_| !module);
        let func_count = eval_prog.functions.len() as u32;
        let cjs_module = std::mem::take(&mut self.eval_cjs_module);
        #[cfg(feature = "node")]
        if (module || cjs_module) && !self.node_outer.is_empty() {
            self.node_outer_slots(&eval_prog.global_names, module)?;
        }
        // Runtime base ids: eval functions and classes are appended past the
        // compile-time tables (parallel to global slots).
        let base_func = (self.main_func_count + self.eval_funcs.len()) as u32;
        let base_class = (self.main_class_count + self.eval_classes.len()) as u32;
        // 3. Remap the eval program's own global-slot numbering onto live slots.
        //    For a MODULE, each slot it DECLARES (var/let/const/function/class +
        //    `*default*`) draws a FRESH per-module slot so two modules' same-named
        //    exports don't collide — the foundation for correct live bindings. A
        //    free reference (builtin or import) still resolves realm-shared by name.
        let decl: rustc_hash::FxHashSet<u32> = if module {
            eval_prog.module_decl_globals.iter().copied().collect()
        } else {
            Default::default()
        };
        let mut gmap: Vec<u32> = Vec::with_capacity(eval_prog.global_names.len());
        for (i, name) in eval_prog.global_names.iter().enumerate() {
            // A static-import LOCAL aliases the dependency's resolved live
            // export slot — sharing one flat slot IS the live binding.
            if let Some(&alias) = import_aliases.and_then(|m| m.get(&(i as u32))) {
                gmap.push(alias);
                continue;
            }
            if module && decl.contains(&(i as u32)) {
                // A slot the module loader PRE-ALLOCATED (for cyclic re-export
                // resolution) is reused — it is already UNINITIALIZED.
                if let Some(&pre) = prealloc.and_then(|m| m.get(&(i as u32))) {
                    gmap.push(pre);
                    continue;
                }
                let s = self.alloc_global_pool_slot(Value::UNINITIALIZED, "module bindings")?;
                self.pool_slot_names
                    .insert(s, crate::vm::PoolSlotName::Module(name.as_str().into()));
                gmap.push(s);
            } else if let Some(&slot) = link_scope
                .and_then(|s| self.module_scopes[s as usize].slots.get(name.as_str()))
            {
                // The module's own binding of that name, or its import: the
                // slot the module's code reads and writes. Resolved as a
                // global, the name was not defined at all, and a direct eval
                // in a module saw none of the module's `const`s, functions,
                // classes or imports.
                gmap.push(slot);
            } else {
                #[cfg(feature = "node")]
                if module || cjs_module {
                    if let Some(slot) = self.node_outer_slot(name) {
                        gmap.push(slot);
                        continue;
                    }
                }
                gmap.push(self.eval_global_slot(name)?);
            }
        }
        // Second pass: a SELF-import local aliases the module's own exported
        // local — both compile slots map to ONE live slot (live binding).
        if let Some(sa) = self_aliases {
            for (&import_local, &target) in sa {
                let live = gmap[target as usize];
                gmap[import_local as usize] = live;
            }
        }
        let module_scope = || {
            let is_import = |i: u32| import_aliases.is_some_and(|m| m.contains_key(&i));
            let consts: rustc_hash::FxHashSet<u32> = eval_prog.const_globals.iter().copied().collect();
            let mut slots: rustc_hash::FxHashMap<Box<str>, u32> = Default::default();
            let mut fixed: rustc_hash::FxHashSet<Box<str>> = Default::default();
            for (i, name) in eval_prog.global_names.iter().enumerate() {
                let i = i as u32;
                if decl.contains(&i)
                    || is_import(i)
                    || self_aliases.is_some_and(|m| m.contains_key(&i))
                {
                    slots.insert(name.as_str().into(), gmap[i as usize]);
                    if consts.contains(&i) || is_import(i) {
                        fixed.insert(name.as_str().into());
                    }
                }
            }
            crate::vm::ModuleScope {
                slots,
                consts: std::sync::Arc::new(fixed),
            }
        };
        // 4. Install eval classes: re-index their member func ids (which point into
        //    the eval functions installed below) by base_func, leak each ClassDef,
        //    and reserve a class_values slot per class (MakeClass writes it). A
        //    ClassDef holds no class-id references, so only func ids are offset.
        for mut cd in eval_prog.classes {
            if let Some(c) = cd.ctor.as_mut() {
                *c += base_func;
            }
            // The deferred instance-field thunk of a derived class with an
            // explicit ctor is a func id too — left unrebased it named a MAIN
            // program function, so `eval("class D extends B { x = 1; … }")`
            // re-entered whatever proto happened to sit at that index (typically
            // the eval body itself → stack overflow).
            if let Some(t) = cd.field_thunk.as_mut() {
                *t += base_func;
            }
            for lst in [
                &mut cd.methods,
                &mut cd.getters,
                &mut cd.setters,
                &mut cd.statics,
                &mut cd.static_getters,
                &mut cd.static_setters,
            ] {
                for (_, fid) in lst.iter_mut() {
                    // `u32::MAX` is a computed-key placeholder (no function of
                    // its own; see `MakeClass`): not a func id to rebase.
                    // Rebasing it wrapped to `base_func - 1` in a release build,
                    // naming an unrelated function.
                    if *fid != u32::MAX {
                        *fid += base_func;
                    }
                }
            }
            // A computed member's parked entry spells its function's id
            // ("\u{1}cm{fid}"), and `ClassAddMember` spells it again from
            // its own operand, which step 5 moves by `base_func`: the name
            // moves with it. Left as compiled, the entry was never found in
            // a module, an `eval` or a `Function` body: the member went to
            // the end of its class's keys and the parked name stayed among
            // them, for `Object.getOwnPropertyNames` to list and a read to
            // trip over.
            if base_func != 0 {
                let moved = |name: &mut String| {
                    if let Some(id) = name.strip_prefix("\u{1}cm").and_then(|d| d.parse::<u32>().ok()) {
                        *name = format!("\u{1}cm{}", id + base_func);
                    }
                };
                for lst in [
                    &mut cd.methods,
                    &mut cd.getters,
                    &mut cd.setters,
                    &mut cd.static_getters,
                    &mut cd.static_setters,
                ] {
                    for (name, _) in lst.iter_mut() {
                        moved(name);
                    }
                }
                for name in cd.proto_order.iter_mut().chain(cd.static_order.iter_mut()) {
                    moved(name);
                }
            }
            let node = self.eval_arena.classes.push(self.eval_class_tail, cd);
            self.eval_class_tail = Some(node);
            self.eval_classes.push(&node.value);
            self.class_values.push(ClassSlot::default());
        }
        // 5. Re-index function-id, global-slot, and class-id operands, leak each
        //    FuncProto (stable address — raw pointers live into it), append.
        // Gather the loader's store and eval facts while remapping. A direct
        // eval can have no scope-map entry, so track the opcode separately.
        let mut holds_eval = false;
        let mut candidates = if module && !eval_prog.functions.is_empty() {
            eval_prog.module_decl_globals
        } else {
            Vec::new()
        };
        let mut inner_stores = rustc_hash::FxHashSet::default();
        for (fid, mut f) in eval_prog.functions.into_iter().enumerate() {
            if !f.eval_sites.is_empty() {
                candidates.clear();
            }
            let mut record_store = |local: u32, live: u32| {
                // Top-level initialization is allowed. Nested stores disqualify
                // their original declaration, before slot aliases are applied.
                if fid != 0 && !candidates.is_empty() {
                    inner_stores.insert(local);
                }
                // Invalidate existing compiled guards for every store, including
                // repeated stores to the same live slot, in bytecode order.
                self.bytecode_stored_slots.insert(live);
                self.immutable_module_consts.remove(&live);
                self.bump_global_gen(live);
            };
            // A direct eval's home class is a class-id operand too, kept
            // beside the code (`FuncProto::eval_calls`).
            for call in f.eval_calls.iter_mut() {
                if call.home_class == u32::MAX {
                    if let Some(h) = caller_home {
                        call.home_class = h;
                    }
                } else {
                    call.home_class += base_class;
                }
            }
            for ins in f.code.iter_mut() {
                match ins {
                    Instr::MakeFunc { func_id, .. }
                    | Instr::MakeClosure { func_id, .. }
                    | Instr::MakeArrow { func_id, .. } => {
                        *func_id += base_func;
                    }
                    // A computed class member (`class C { [k](){} }`) carries its
                    // proto as a bare func id, NOT as a MakeFunc — it is installed
                    // by this op after the key is evaluated, so it needs the same
                    // offset as every other func-id operand.
                    Instr::ClassAddMember { func, .. } => *func += base_func,
                    Instr::LoadGlobal { idx, .. }
                    | Instr::LoadGlobalOrUndefined { idx, .. }
                    | Instr::LoadGlobalDyn { idx, .. }
                    | Instr::LoadGlobalOrUndefinedDyn { idx, .. }
                    | Instr::EvalScopeHas { idx, .. } => {
                        *idx = gmap[*idx as usize];
                    }
                    Instr::StoreGlobal { idx, .. }
                    | Instr::StoreGlobalStrict { idx, .. }
                    | Instr::StoreGlobalResolved { idx, .. }
                    | Instr::StoreGlobalDyn { idx, .. }
                    | Instr::EvalScopeSet { idx, .. } => {
                        let local = *idx;
                        *idx = gmap[local as usize];
                        record_store(local, *idx);
                    }
                    // Interpreter fusion uses an already mapped slot.
                    Instr::FuseIntBitwiseStoreGlobal { idx, .. } => record_store(*idx, *idx),
                    Instr::DirectEval { .. } => holds_eval = true,
                    // `delete <global>`: the slot operand maps like every other
                    // global reference (the runtime checks the MAIN program's
                    // decl lists against the mapped slot).
                    Instr::DeleteGlobal { slot, .. } => {
                        *slot = gmap[*slot as usize];
                    }
                    // A BARE MathOp carries the `Math` global slot in `this_v`
                    // (a u16 field): map it like every other global reference;
                    // a slot the field cannot hold degrades to the by-name form.
                    Instr::MathOp {
                        callee: crate::bytecode::NO_REG,
                        this_v,
                        ..
                    } => {
                        let mapped = gmap[*this_v as usize];
                        *this_v = u16::try_from(mapped)
                            .ok()
                            .filter(|&v| v < crate::bytecode::BARE_MATH_BY_NAME)
                            .unwrap_or(crate::bytecode::BARE_MATH_BY_NAME);
                    }
                    // The upvalue index is the eval closure's own; only the
                    // NAME handle is a global slot.
                    Instr::LoadUpvalDyn { name, .. } | Instr::StoreUpvalDyn { name, .. } => {
                        *name = gmap[*name as usize];
                    }
                    // Class-id operands: the class itself, the class inner-name
                    // read (`C` inside `class C`), and every `super` reference
                    // (which names its home class).
                    Instr::MakeClass { class_id, .. } => *class_id += base_class,
                    // A class-inner-name read carries the same SENTINEL as the
                    // `super` ops when it names the EVAL CALLER's class
                    // (`class C { m(){ return eval("C") } }`): that class lives
                    // in the caller's table, not this program's.
                    Instr::LoadClassValue { class_id, .. } => {
                        if *class_id == u32::MAX {
                            if let Some(h) = caller_home {
                                *class_id = h;
                            }
                        } else {
                            *class_id += base_class;
                        }
                    }
                    Instr::SuperCtorFetch { home_class_id, .. }
                    | Instr::SuperCtor { home_class_id, .. }
                    | Instr::SuperCtorSpread { home_class_id, .. }
                    | Instr::SuperBase { home_class_id, .. }
                    | Instr::SuperMethod { home_class_id, .. }
                    | Instr::SuperGet { home_class_id, .. }
                    | Instr::SuperGetComputed { home_class_id, .. }
                    | Instr::SuperMethodComputed { home_class_id, .. }
                    | Instr::SuperMethodSpread { home_class_id, .. }
                    | Instr::SuperMethodComputedSpread { home_class_id, .. }
                    | Instr::SuperSet { home_class_id, .. }
                    | Instr::SuperSetComputed { home_class_id, .. } => {
                        // The SENTINEL marks "the eval caller's home class": swap
                        // in its RUNTIME class id (already absolute); real ids
                        // shift past the main program's class table.
                        if *home_class_id == u32::MAX {
                            if let Some(h) = caller_home {
                                *home_class_id = h;
                            }
                        } else {
                            *home_class_id += base_class;
                        }
                    }

                    Instr::FieldInit { class_id, .. } => {
                        if *class_id != u32::MAX {
                            *class_id += base_class;
                        }
                    }
                    // The decorator ops address their class the same way: by
                    // compile-time class id, which shifts past the main
                    // program's class table exactly like MakeClass's.
                    Instr::DecKey { class_id, .. }
                    | Instr::DecElem { class_id, .. }
                    | Instr::DecInits { class_id, .. }
                    | Instr::DecField { class_id, .. } => *class_id += base_class,
                    _ => {}
                }
            }
            if let Some(s) = f.name_global {
                f.name_global = Some(gmap[s as usize]);
            }
            let node = self.eval_arena.funcs.push(self.eval_func_tail, f);
            self.eval_func_tail = Some(node);
            let r = &node.value;
            // `eval` / `new Function` / CJS runtime code (not an ES module):
            // when it and its loops compile (`Jit::note_runtime_code`). Keeping
            // `RUNTIME_WAIT_IP` avoids eagerly compiling giant cold CJS bodies
            // (e.g. >1000-op helpers) while `module_func_ranges` below still
            // gives CJS modules first-class IC, const-cache, and Tier O inlining.
            #[cfg(jit_native)]
            if !module {
                self.jit.note_runtime_code(self.funcs.len() as u32, &r.code);
            }
            self.install_func(r);
        }
        if !inner_stores.is_empty() {
            candidates.retain(|slot| !inner_stores.contains(slot));
        }
        if cjs_module {
            let end = self.funcs.len() as u32;
            self.push_module_func_range(base_func, end, u32::MAX);
        }
        let live = |slots: &[u32]| slots.iter().map(|&s| gmap[s as usize]).collect::<Vec<u32>>();
        let decls = crate::vm::EvalDecls {
            vars: live(&eval_prog.hoisted_globals),
            lexicals: live(&eval_prog.lexical_globals),
            consts: live(&eval_prog.const_globals),
            names: eval_prog.eval_dynamic_names.clone(),
            start: base_func as usize - self.main_func_count,
            count: self.eval_funcs.len(),
        };
        self.declare_eval(&decls, var_env_global, script_gdi, eval_scope_idx)?;
        if module && holds_eval {
            let id = self.module_scopes.len() as u32;
            self.module_scopes.push(module_scope());
            self.module_scope_ranges.push((base_func, base_func + func_count, id));
        } else if let (Some(id), true) = (link_scope, holds_eval) {
            self.module_scope_ranges.push((base_func, base_func + func_count, id));
        }
        if let Some(mut entry) = cache_entry {
            entry.base_func = base_func;
            entry.decls = (!decls.is_empty(&self.eval_funcs)).then(|| std::sync::Arc::new(decls));
            self.push_direct_eval_entry(*entry);
        }
        Ok((gmap, base_func, candidates))
    }

    /// Remember an installed eval program (`direct_eval_cache`).
    fn push_direct_eval_entry(&mut self, mut entry: crate::vm::DirectEvalEntry) {
        let hash = entry.key().hash();
        let idx = self.direct_eval_entries.len() as u32;
        entry.next = self.direct_eval_cache.insert(hash, idx).unwrap_or(u32::MAX);
        self.indirect_eval_entries += entry.key().is_indirect() as usize;
        self.direct_eval_entries.push(entry);
    }

    /// The program an earlier eval with `key` installed: its base function and
    /// what it declares. With none, the `do_eval` that follows remembers its
    /// own, if `cacheable_eval_program` allows it.
    pub(crate) fn cached_direct_eval(
        &mut self,
        key: &crate::vm::DirectEvalKey,
    ) -> Option<(u32, Option<std::sync::Arc<crate::vm::EvalDecls>>)> {
        let mut cur = self.direct_eval_cache.get(&key.hash()).copied().unwrap_or(u32::MAX);
        while let Some(e) = self.direct_eval_entries.get(cur as usize) {
            if e.key() == *key {
                return Some((e.base_func, e.decls.clone()));
            }
            cur = e.next;
        }
        let indirect = self.indirect_eval_entries;
        let room = if key.is_indirect() {
            indirect < crate::vm::INDIRECT_EVAL_CACHE_MAX_ENTRIES
        } else {
            self.direct_eval_entries.len() - indirect < crate::vm::DIRECT_EVAL_CACHE_MAX_ENTRIES
        };
        self.direct_eval_want = room.then(|| Box::new(crate::vm::DirectEvalEntry::new(key)));
        None
    }

    /// EvalDeclarationInstantiation (or a script's, GlobalDeclaration-
    /// Instantiation) for an installed program: once when it is installed,
    /// and again for every later run of the same installation.
    pub(crate) fn declare_eval(
        &mut self,
        decls: &crate::vm::EvalDecls,
        var_env_global: bool,
        script_gdi: bool,
        eval_scope_idx: Option<u32>,
    ) -> Result<(), Thrown> {
        let (start, count) = (decls.start, decls.count);
        // EvalDeclarationInstantiation step 5.a: a sloppy eval may not
        // var/function-declare a name that is a GLOBAL lexical (let/const) —
        // SyntaxError BEFORE any binding is created.
        if var_env_global {
            // SCRIPT GDI steps 3-4: every lexically-declared name of THIS
            // script must collide with NEITHER an existing var/function
            // declaration NOR an existing lexical NOR a non-configurable
            // global-object property — SyntaxError BEFORE any binding
            // (including this script's own vars) is created.
            if script_gdi {
                for &rs in &decls.lexicals {
                    let name = self.global_slot_name(rs).unwrap_or_default();
                    let has_var = self.program.hoisted_globals.contains(&rs)
                        || self.program.decl_globals.contains(&rs)
                        || self.eval_var_globals.contains(&rs);
                    let has_lex = self.program.lexical_globals.contains(&rs)
                        || self.eval_lexical_globals.contains(&rs);
                    let restricted = self.global_this != 0
                        && matches!(
                            self.heap.get(self.global_this),
                            HeapObj::Object(m)
                                if m.pos(&name).map_or(false, |i| !m.attr_at(i).configurable)
                        );
                    if has_var || has_lex || restricted {
                        return Err(Thrown::join3("SyntaxError: Identifier '", &*name, "' has already been declared"));
                    }
                }
            }
            let mut lex_clash: Option<String> = None;
            for &rs in &decls.vars {
                if self.program.lexical_globals.contains(&rs)
                    || self.eval_lexical_globals.contains(&rs)
                {
                    lex_clash = self.global_slot_name(rs);
                    break;
                }
            }
            if lex_clash.is_none() {
                for local in start..count {
                    if let Some(slot) = self.eval_funcs[local].name_global {
                        if self.program.lexical_globals.contains(&(slot as u32))
                            || self.eval_lexical_globals.contains(&(slot as u32))
                        {
                            lex_clash = self.global_slot_name(slot as u32);
                            break;
                        }
                    }
                }
            }
            if let Some(name) = lex_clash {
                return Err(Thrown::join3("SyntaxError: Identifier '", &*name, "' has already been declared"));
            }
            // CanDeclareGlobalVar: an ABSENT binding can only be created while
            // the global object is extensible — else TypeError (before any
            // binding is created).
            let global_extensible = self.global_this == 0
                || matches!(self.heap.get(self.global_this), HeapObj::Object(m) if m.extensible);
            if !global_extensible {
                for &rs in &decls.vars {
                    if self.globals[rs as usize].bits() != Value::UNINITIALIZED.bits() {
                        continue;
                    }
                    if let Some(name) = self.global_slot_name(rs) {
                        let has_own = matches!(
                            self.heap.get(self.global_this),
                            HeapObj::Object(m) if m.pos(&name).is_some()
                        );
                        if !has_own && self.global_by_name(&name).is_none() {
                            return Err(Thrown::join2("TypeError: cannot declare global variable ", &*name));
                        }
                    }
                }
            }
        }
        // Validation pass: CanDeclareGlobalFunction for EVERY function
        // name before ANY binding (var or function) is created — a later
        // non-definable function must leave earlier vars/functions undeclared.
        if var_env_global {
            for local in start..count {
                if let Some(slot) = self.eval_funcs[local].name_global {
                    if (slot as usize) >= self.globals.len() {
                        continue;
                    }
                    // A live slot-backed binding is a writable, enumerable data
                    // property (or a configurable builtin): always definable —
                    // unless a REAL own property now carries its attributes (a
                    // frozen global object, a defineProperty), checked below.
                    if self.globals[slot as usize].bits() != Value::UNINITIALIZED.bits() {
                        let shadowed = self.global_this != 0
                            && self.global_slot_name_ref(slot as u32).is_some_and(|n| {
                                matches!(
                                    self.heap.get(self.global_this),
                                    HeapObj::Object(m) if m.pos(n).is_some()
                                )
                            });
                        if !shadowed {
                            continue;
                        }
                    }
                    if let Some(name) = self.global_slot_name(slot as u32) {
                        if matches!(name.as_str(), "NaN" | "Infinity" | "undefined") {
                            return Err(Thrown::join2("TypeError: cannot declare global function ", &*name));
                        }
                        if self.global_this != 0 {
                            let pos_attrs = match self.heap.get(self.global_this) {
                                HeapObj::Object(m) => m.pos(&name).map(|i| m.attr_at(i)),
                                _ => None,
                            };
                            if let Some(a) = pos_attrs {
                                if !a.configurable && (a.accessor || !a.writable || !a.enumerable) {
                                    return Err(Thrown::join2("TypeError: cannot declare global function ", &*name));
                                }
                            } else if self.global_by_name(&name).is_none()
                                && !matches!(
                                    self.heap.get(self.global_this),
                                    HeapObj::Object(m) if m.extensible
                                )
                            {
                                // CanDeclareGlobalFunction step 5: an ABSENT name
                                // is only definable while the global object is
                                // extensible.
                                return Err(Thrown::join2("TypeError: cannot declare global function ", &*name));
                            }
                        }
                    }
                }
            }
        }
        // SCRIPT GDI bookkeeping: record this script's bindings in the realm
        // registries — later scripts' collision checks, const enforcement
        // (StoreGlobal* throw on a write to an INITIALIZED const slot), and
        // lexical invisibility to global-object property reflection.
        if script_gdi && var_env_global {
            let mut route_changed = false;
            for &rs in &decls.lexicals {
                // A configurable global-object PROPERTY may live in this slot
                // (an eval `var` or function, an implicit or published global):
                // the collision checks above let a script declare a lexical of
                // its name, which shadows it for bare references while the
                // property stays on the global object with its value
                // (language/global-code/script-decl-lex-var-declared-via-eval).
                // Give the property a real own entry and hand the slot to the
                // lexical, which initializes it from UNINITIALIZED. A builtin
                // keeps its table entry, as before.
                if !self.program.lexical_globals.contains(&rs)
                    && !self.eval_lexical_globals.contains(&rs)
                    && self.globals.get(rs as usize).is_some_and(|v| !v.is_uninitialized())
                {
                    if let Some(name) = self.global_slot_name(rs) {
                        if !self.builtin_globals.contains_key(name.as_str()) {
                            let gi = self.global_this;
                            let absent = gi != 0
                                && matches!(self.heap.get(gi), HeapObj::Object(m) if m.pos(&name).is_none());
                            if absent {
                                if let Some((v, a)) = self.global_slot_binding_descriptor(&name) {
                                    if let HeapObj::Object(m) = self.heap.get_mut(gi) {
                                        m.define(&name, v, a);
                                    }
                                    self.heap.write_barrier_val(gi, v);
                                    self.heap.bump_version(gi);
                                }
                            }
                            self.globals[rs as usize] = Value::UNINITIALIZED;
                            self.bump_global_gen(rs);
                            route_changed = true;
                        }
                    }
                }
                route_changed |= self.eval_lexical_globals.insert(rs);
            }
            for &rs in &decls.consts {
                route_changed |= self.eval_const_globals.insert(rs);
            }
            for &rs in &decls.vars {
                self.eval_var_globals.insert(rs);
            }
            for local in start..count {
                if let Some(slot) = self.eval_funcs[local].name_global {
                    self.eval_var_globals.insert(slot as u32);
                }
            }
            if route_changed {
                // A persistent script lexical changes global-object routing;
                // a const additionally makes raw stores illegal. Invalidate
                // every baked direct-global route before the script body can
                // initialize (or throw while initializing) the new binding.
                self.note_global_route_change();
            }
        }
        // 5. CreateGlobalVarBinding for eval `var` names: an ABSENT binding
        // becomes an own {writable, enumerable, CONFIGURABLE} property of the
        // global object (eval-created bindings are deletable and reflectable;
        // a $262.evalScript's are NON-configurable — script
        // GlobalDeclarationInstantiation passes deletable=false).
        //
        // An ordinary eval's binding lives in its SLOT, as an implicit
        // global's does (`global_slot_binding_descriptor` presents both as
        // {w, e, c}, the key listings include them, and `delete` returns the
        // slot to the sentinel). It used to be an own property with the slot
        // left UNINITIALIZED, so every read and write of it — from any later
        // script, and every script an embedder runs through
        // `eval_in_context` declares its globals this way — took the
        // global-object fallback (40-60 ns), and no JIT tier could compile a
        // loop that touched it. A $262.evalScript's (whose non-configurable
        // own properties the reflection tests check) and a realm's keep the
        // own property. Existing bindings untouched.
        let slot_backed_decls = !script_gdi && self.active_realm.is_none();
        // FUNCTION-context dynamic names: CreateMutableBinding(undefined) in
        // the caller's EvalScope (functions get their values in step 6).
        if let Some(sc) = eval_scope_idx {
            if let HeapObj::EvalScope(m) = self.heap.get_mut(sc) {
                for n in &decls.names {
                    m.entry(n.clone()).or_insert(Value::UNDEFINED);
                }
            }
        }
        for &rs in &decls.vars {
            let rs = rs as usize;
            if self.globals[rs].bits() == Value::UNINITIALIZED.bits() {
                let mut own_backed = false;
                // A prelude keeps its bindings in SLOTS (see `eval_prelude_mode`):
                // own-backed bindings are invisible to every JIT tier's direct
                // slot read, which makes the tiers disagree.
                if var_env_global && !self.eval_prelude_mode {
                    if let Some(name) = self.global_slot_name(rs as u32) {
                        // A builtin binding of this name already exists — leave it.
                        if self.global_by_name(&name).is_some() {
                            continue;
                        }
                        if self.global_this != 0 {
                            let gi = self.global_this;
                            let has_own = matches!(
                                self.heap.get(gi),
                                HeapObj::Object(m) if m.pos(&name).is_some()
                            );
                            if has_own {
                                own_backed = true;
                            } else if slot_backed_decls {
                                // Re-creating a deleted binding lifts the
                                // deletion record, as StoreGlobal does.
                                if !self.deleted_globals.is_empty() {
                                    self.deleted_globals.remove(&name);
                                }
                            } else if let HeapObj::Object(m) = self.heap.get_mut(gi) {
                                m.define(
                                    &name,
                                    Value::UNDEFINED,
                                    crate::heap::PropAttr {
                                        writable: true,
                                        enumerable: true,
                                        configurable: !script_gdi,
                                        accessor: false,
                                        setter: Value::UNDEFINED,
                                    },
                                );
                                own_backed = true;
                            }
                        }
                    }
                }
                if !own_backed {
                    self.globals[rs] = Value::UNDEFINED;
                    self.bump_global_gen(rs as u32);
                }
            }
        }
        // 6. CreateGlobalFunctionBinding for eval top-level function decls.
        // A REAL own property of the global object carries the binding's
        // attributes, so it is updated there — existing configurable: redefine
        // to {w, e, c} with the new value; existing non-configurable: write the
        // value, keep the attributes — and a live slot behind it follows. An
        // ABSENT binding is a slot, like a var's (step 5), except for a
        // $262.evalScript or a realm, whose declarations become own properties.
        // A slot-backed binding (a main-program one, an earlier eval's) is
        // written directly.
        for local in start..count {
            let global_id = (self.main_func_count + local) as u32;
            if let Some(slot) = self.eval_funcs[local].name_global {
                let v = Value::heap(self.heap.alloc(HeapObj::Func(global_id)));
                // Hoisted here rather than by MakeFunc, so this is the only place a
                // `other.eval("function f(){}")` declaration can pick up the CHILD's
                // realm tag — without it `other.f()` binds the MAIN global as `this`.
                self.realm_tag_new(v.heap_index());
                if (slot as usize) >= self.globals.len() {
                    continue;
                }
                // A dynamic (EvalScope) function: bind in the caller's scope,
                // stamp the scope on the value so its body resolves siblings.
                if let Some(sc) = eval_scope_idx {
                    if let Some(name) = self.global_slot_name(slot as u32) {
                        if decls.names.contains(&name) {
                            self.heap.clear_leaf(v.heap_index());
                            self.closure_eval_scope.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_EVAL_SCOPE, v.heap_index(), sc);
                            // Nursery barrier: a fresh (young) function bound
                            // into a possibly-old EvalScope.
                            self.heap.write_barrier_val(sc, v);
                            if let HeapObj::EvalScope(m) = self.heap.get_mut(sc) {
                                m.insert(name, v);
                            }
                            continue;
                        }
                    }
                }
                if var_env_global && !self.eval_prelude_mode {
                    if let Some(name) = self.global_slot_name(slot as u32) {
                        let gi = self.global_this;
                        let has_own = gi != 0
                            && matches!(self.heap.get(gi), HeapObj::Object(m) if m.pos(&name).is_some());
                        let uninit =
                            self.globals[slot as usize].bits() == Value::UNINITIALIZED.bits();
                        if uninit && !has_own && slot_backed_decls && !self.deleted_globals.is_empty() {
                            self.deleted_globals.remove(&name);
                        }
                        if gi != 0 && (has_own || (uninit && !slot_backed_decls)) {
                            let attr = crate::heap::PropAttr {
                                writable: true,
                                enumerable: true,
                                configurable: !script_gdi,
                                accessor: false,
                                setter: Value::UNDEFINED,
                            };
                            if let HeapObj::Object(m) = self.heap.get_mut(gi) {
                                if let Some(i) = m.pos(&name) {
                                    if m.attr_at(i).configurable {
                                        // Through `set_attr_at`, not a raw
                                        // `attrs[i] = attr`: changing descriptor
                                        // bits in place is a SHAPE change, and
                                        // `set_attr_at` is the only place that
                                        // drops the object to DICT for it. The
                                        // raw write left `globalThis` claiming a
                                        // shape whose attr bits no longer matched
                                        // — harmless only because `ic_obj_ok`
                                        // bans `global_this` from every cache,
                                        // which is an accident of exclusion
                                        // rather than an invariant.
                                        m.set_attr_at(i, attr);
                                    }
                                    m.set_val_at(i, v);
                                } else {
                                    m.define(&name, v, attr);
                                }
                                // A key add or a descriptor change on the global
                                // object invalidates any cached slot for it.
                                self.heap.bump_version(gi);
                                // Nursery barrier: the fresh (young) function
                                // now sits in the (old) global object.
                                self.heap.write_barrier_val(gi, v);
                                if !uninit {
                                    self.globals[slot as usize] = v;
                                    self.bump_global_gen(slot);
                                }
                                continue;
                            }
                        }
                    }
                }
                self.globals[slot as usize] = v;
                self.bump_global_gen(slot);
            }
        }
        Ok(())
    }

    /// Phase 6: run a prepared eval/module top-level function (`base_func`) to
    /// completion, returning its completion value. `this_override` is the caller's
    /// `this` for a DIRECT eval; otherwise the top level runs with `this` = globalThis.
    pub(crate) fn execute_eval_program(
        &mut self,
        base_func: u32,
        this_override: Option<Value>,
        caller_chain: Option<Vec<u64>>,
        caller_new_target: Value,
        caller_home_obj: Option<Value>,
        caller_cells: Option<Vec<Value>>,
        eval_scope_idx: Option<u32>,
    ) -> Result<Value, Thrown> {
        // With caller bindings, the eval script is a CLOSURE over their cells
        // (UpvalGet/UpvalSet in the eval code address them directly).
        let script = match caller_cells {
            Some(cells) => {
                let ups: Vec<u32> = cells.iter().map(|v| v.heap_index()).collect();
                Value::heap(self.heap.alloc(HeapObj::Closure {
                    func: base_func,
                    upvalues: crate::heap::Upvals::from_vec(ups),
                    this_val: Value::UNDEFINED,
                }))
            }
            None => Value::heap(self.heap.alloc(HeapObj::Func(base_func))),
        };
        // This synthesized callable is the eval program's execution context,
        // so it belongs to the realm in which PerformEval compiled it just as
        // a source-level function created by MakeFunc/MakeClosure does.  The
        // plain-call realm boundary derives `active_realm` from the callee; an
        // untagged child-realm eval root therefore ran as main-realm code and
        // made functions it created main-realm too.  In particular, their
        // syntactic `eval(...)` calls treated the child's %eval% as foreign
        // indirect eval and lost the live caller-cell environment.
        self.realm_tag_new(script.heap_index());
        // A direct eval's code resolves the CALLER's private brand chain
        // (frame.callee = this script value).
        if let Some(ch) = caller_chain {
            self.method_brand.insert(script.heap_index(), ch);
        }
        // Object-method direct eval: super.x resolves via the caller's
        // [[HomeObject]] (same stamp pattern as the brand chain above).
        if let Some(home) = caller_home_obj {
            self.record_closure_home(script.heap_index(), home);
        }
        // The eval frame resolves the caller's dynamic EvalScope through
        // the same stamp the Dyn ops use for closures.
        if let Some(sc) = eval_scope_idx {
            self.heap.clear_leaf(script.heap_index());
            self.closure_eval_scope.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_EVAL_SCOPE, script.heap_index(), sc);
        }
        // The eval frame's new.target is the CALLER's (consumed at frame setup).
        self.pending_new_target = caller_new_target;
        // Mark the frame about to be pushed as an EVAL frame — the legacy
        // `f.caller` walk steps past it so an eval is transparent to the caller
        // chain (function-caller-skips-eval-frames.js).
        self.pending_eval_frame = true;
        let this = this_override.unwrap_or_else(|| {
            if self.global_this != 0 {
                Value::heap(self.global_this)
            } else {
                Value::UNDEFINED
            }
        });
        // A cached program runs the same appends again, on whatever the
        // globals hold by now.
        self.forget_global_buffers();
        let r = self.call_value(script, this, &[]);
        self.forget_global_buffers();
        r
    }

    /// Install a compiled eval/module program and run its top-level body, returning
    /// `(completion, gmap)`. (prepare + execute; modules that need namespace
    /// pre-registration call the two halves directly — see `import_module`.)
    /// `$262.evalScript`: parse + compile `code` as a SCRIPT and run it in
    /// the current realm. Every top-level declaration — var, function, AND
    /// `let`/`const`/`class` — binds a persistent realm global (the eval
    /// pipeline's name-mapped slots), matching script
    /// GlobalDeclarationInstantiation rather than eval semantics. Returns the
    /// script's completion value, as ScriptEvaluation does.
    pub(crate) fn eval_script(&mut self, code: &str) -> Result<Value, Thrown> {
        self.eval_script_with(code, true)
    }

    /// Evaluate a Node CommonJS module or builtin layer script: identical script
    /// semantics to [`Vm::eval_script`], but registers its installed functions in
    /// `module_func_ranges` so Tier O/C inlining, constant caches, and leaf/method
    /// guards treat CommonJS modules as first-class immutable module code.
    /// `origin` says where a file's text is in `code`, its wrapper function.
    #[cfg(feature = "node")]
    pub(crate) fn eval_cjs_module(
        &mut self,
        code: &str,
        origin: Option<crate::compile::SourceOrigin>,
    ) -> Result<Value, Thrown> {
        self.eval_cjs_module = true;
        let res = self.eval_script_from(code, true, origin);
        self.eval_cjs_module = false;
        res
    }

    /// [`Vm::eval_script`], with `completion` choosing whether the script
    /// tracks its completion value (a harness prelude has no use for one) or
    /// completes with `undefined`.
    pub(crate) fn eval_script_with(&mut self, code: &str, completion: bool) -> Result<Value, Thrown> {
        self.eval_script_from(code, completion, None)
    }

    fn eval_script_from(
        &mut self,
        code: &str,
        completion: bool,
        origin: Option<crate::compile::SourceOrigin>,
    ) -> Result<Value, Thrown> {
        self.require_external_code_enabled()?;
        // SCRIPT goal: module mode would make the whole program strict and
        // silently disable Annex B.3.3 hoisting, sloppy semantics, and HTML
        // comments.
        let ast = crate::front::parse_script(code).map_err(Thrown)?;
        // Within what this VM has left for object-literal plans, so the
        // script's literals are made in one step (`PlanBudget`).
        let prog = crate::compile::compile_installed_script(&ast, code, completion, origin, self.static_key_plan_budget())
            .map_err(Thrown::from_compile_error)?;
        drop(ast);
        // Dev aid (same flag as the main-program dump in lib.rs).
        // Browser WASM has no process environment or stderr bytecode dump.
        // Asked once: this runs for every script an embedder or the Node
        // layer evaluates, and an environment read is a system call.
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if eval_dump_wanted() {
            eprintln!(
                "── evalScript program (hoisted={:?}) ──",
                prog.hoisted_globals
            );
            for (fid, f) in prog.functions.iter().enumerate() {
                eprintln!(
                    "── eval fn {fid} (regs={}, params={}) ──",
                    f.reg_count, f.param_count
                );
                for (ip, instr) in f.code.iter().enumerate() {
                    eprintln!("  {ip:4}  {instr:?}");
                }
            }
        }
        // Script GlobalDeclarationInstantiation (not eval semantics) for this
        // program: prepare_eval_program consumes the flag.
        self.eval_script_gdi = true;
        let (completion, _gmap) = self.run_eval_program(
            prog,
            None,
            false,
            None,
            None,
            Value::UNDEFINED,
            None,
            true,
            None,
            None,
        )?;
        Ok(completion)
    }

    pub(crate) fn run_eval_program(
        &mut self,
        eval_prog: crate::bytecode::Program,
        this_override: Option<Value>,
        module: bool,
        caller_home: Option<u32>,
        caller_chain: Option<Vec<u64>>,
        caller_new_target: Value,
        caller_home_obj: Option<Value>,
        var_env_global: bool,
        caller_cells: Option<Vec<Value>>,
        eval_scope_idx: Option<u32>,
    ) -> Result<(Value, Vec<u32>), Thrown> {
        let (gmap, base_func, _) = self.prepare_eval_program(
            eval_prog,
            module,
            caller_home,
            var_env_global,
            eval_scope_idx,
            None,
            None,
            None,
            false,
        )?;
        let completion = self.execute_eval_program(
            base_func,
            this_override,
            caller_chain,
            caller_new_target,
            caller_home_obj,
            caller_cells,
            eval_scope_idx,
        )?;
        Ok((completion, gmap))
    }
}

env_on_switch! {
    /// `ZIPP_VM_DUMP=1`: print each evaluated script's bytecode to stderr.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn eval_dump_wanted() = "ZIPP_VM_DUMP"
}

#[cfg(test)]
mod static_key_plan_budget_tests {
    use super::*;

    fn program(source: &str) -> crate::bytecode::Program {
        let ast = crate::front::parse_script(source).expect("source parses");
        crate::compile::compile_program(&ast, source).expect("source compiles")
    }

    #[test]
    fn vm_lifetime_cap_rewrites_incoming_plans_to_exact_legacy_hints() {
        let main = Box::leak(Box::new(program("var ready=true;")));
        let mut vm = Vm::new(main);
        let mut incoming = program("function build(v){return {a:v,b:2}} build(1);");
        assert!(crate::bytecode::static_key_plan_usage(&incoming.functions)
            .is_some_and(|(sites, _)| sites > 0));

        vm.static_key_plan_sites = crate::bytecode::STATIC_KEY_PLAN_VM_MAX_SITES;
        vm.admit_static_key_plans(&mut incoming);
        assert_eq!(
            crate::bytecode::static_key_plan_usage(&incoming.functions),
            Some((0, 0))
        );
        assert!(incoming.functions.iter().all(|func| !func
            .code
            .iter()
            .any(|instr| matches!(instr, Instr::NewPlannedObject { .. }))));
        assert!(incoming.functions.iter().any(|func| func
            .code
            .iter()
            .any(|instr| matches!(instr, Instr::NewObject { hint: 2, .. }))));

        let mut incoming = program("function build(v){return {a:v,b:2}} build(1);");
        vm.static_key_plan_sites = 0;
        vm.static_key_plan_retained_bytes = crate::bytecode::STATIC_KEY_PLAN_MAX_RETAINED_BYTES;
        vm.admit_static_key_plans(&mut incoming);
        assert_eq!(
            crate::bytecode::static_key_plan_usage(&incoming.functions),
            Some((0, 0)),
            "the retained-byte ceiling must independently decline metadata"
        );
        assert!(incoming.functions.iter().all(|func| !func
            .code
            .iter()
            .any(|instr| matches!(instr, Instr::NewPlannedObject { .. }))));
    }

    /// `source` as a script a VM with `budget` left would install.
    fn installed(source: &str, budget: crate::bytecode::PlanBudget) -> crate::bytecode::Program {
        let ast = crate::front::parse_script(source).expect("source parses");
        crate::compile::compile_installed_script(&ast, source, false, None, budget).expect("source compiles")
    }

    /// The one-step literals of `program`, as (plan length, key count) pairs.
    fn one_step(program: &crate::bytecode::Program) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for func in &program.functions {
            for instr in &func.code {
                if let Instr::FinalizeObject { plan, count, .. } = *instr {
                    let plan = func.static_key_plans.get(plan as usize);
                    out.push((plan.map_or(0, |p| p.len()), count as usize));
                }
            }
        }
        out
    }

    const TWO_LITERALS: &str =
        "function a(v){return {a:v,b:2}} function b(v){return {c:v,d:2,e:3}} a(1); b(2);";

    #[test]
    fn installed_code_is_compiled_within_what_its_vm_has_left() {
        let main = Box::leak(Box::new(program("var ready=true;")));
        let mut vm = Vm::new(main);

        // Room for both: each literal is one step, and the install charges
        // exactly what the compile used.
        let before = vm.static_key_plan_budget();
        let mut whole = installed(TWO_LITERALS, before);
        assert_eq!(one_step(&whole), [(2, 2), (3, 3)]);
        let used = crate::bytecode::static_key_plan_usage(&whole.functions).expect("valid plans");
        vm.admit_static_key_plans(&mut whole);
        assert_eq!(one_step(&whole), [(2, 2), (3, 3)], "a program that fits keeps its plans");
        let after = vm.static_key_plan_budget();
        assert_eq!((before.sites - after.sites, before.bytes - after.bytes), used);

        // Room for one plan: the other literal is built key by key, and the
        // program still fits.
        vm.static_key_plan_sites = crate::bytecode::STATIC_KEY_PLAN_VM_MAX_SITES - 1;
        let mut one = installed(TWO_LITERALS, vm.static_key_plan_budget());
        assert_eq!(one_step(&one), [(2, 2)]);
        assert_eq!(
            crate::bytecode::static_key_plan_usage(&one.functions).map(|(sites, _)| sites),
            Some(1)
        );
        vm.admit_static_key_plans(&mut one);
        assert_eq!(one_step(&one), [(2, 2)]);
        assert_eq!(vm.static_key_plan_budget().sites, 0);

        // None left, by either ceiling: no plan at all.
        let none = installed(TWO_LITERALS, vm.static_key_plan_budget());
        assert_eq!(crate::bytecode::static_key_plan_usage(&none.functions), Some((0, 0)));
        assert!(one_step(&none).is_empty());
        vm.static_key_plan_sites = 0;
        vm.static_key_plan_retained_bytes = crate::bytecode::STATIC_KEY_PLAN_MAX_RETAINED_BYTES;
        let none = installed(TWO_LITERALS, vm.static_key_plan_budget());
        assert_eq!(crate::bytecode::static_key_plan_usage(&none.functions), Some((0, 0)));

        // And a program compiled with no VM in hand takes no one-step form.
        assert!(one_step(&program(TWO_LITERALS)).is_empty());
    }

    #[test]
    fn a_program_over_the_ceiling_keeps_the_plans_its_one_step_literals_name() {
        let main = Box::leak(Box::new(program("var ready=true;")));
        let mut vm = Vm::new(main);
        // Eighteen keys are past the one-step form, so that literal is a
        // planned allocation: the kind an over-ceiling install rewrites.
        const SRC: &str = "function a(v){return {a:v,b:2}} \
            function w(v){return {k0:v,k1:1,k2:2,k3:3,k4:4,k5:5,k6:6,k7:7,k8:8,k9:9,k10:10,k11:11,k12:12,k13:13,k14:14,k15:15,k16:16,k17:17}} \
            function b(v){return {c:v,d:2,e:3}} a(1); w(1); b(2);";
        let mut incoming = installed(SRC, vm.static_key_plan_budget());
        assert_eq!(one_step(&incoming), [(2, 2), (3, 3)]);
        assert!(incoming.functions.iter().any(|func| func
            .code
            .iter()
            .any(|instr| matches!(instr, Instr::NewPlannedObject { .. }))));

        // Compiled against another VM's budget: this one has nothing left.
        vm.static_key_plan_sites = crate::bytecode::STATIC_KEY_PLAN_VM_MAX_SITES;
        let bytes = vm.static_key_plan_retained_bytes;
        vm.admit_static_key_plans(&mut incoming);
        assert_eq!(one_step(&incoming), [(2, 2), (3, 3)], "a one-step site keeps its plan");
        assert!(incoming.functions.iter().all(|func| !func
            .code
            .iter()
            .any(|instr| matches!(instr, Instr::NewPlannedObject { .. }))));
        assert!(incoming.functions.iter().any(|func| func
            .code
            .iter()
            .any(|instr| matches!(instr, Instr::NewObject { hint: 18, .. }))));
        assert!(vm.static_key_plan_retained_bytes > bytes, "the kept plans are charged");
    }

    #[test]
    fn a_script_installed_at_every_budget_answers_the_same() {
        const SRC: &str = "function a(v){return {a:v,b:2}} function b(v){return {c:v,d:{e:[v]},f:3}} \
            var s=''; for (var i=0;i<400;i++){ var o=a(i), p=b(i); s=JSON.stringify([o,p,Object.keys(p)]); } console.log(s);";
        const WANT: &str = "[{\"a\":399,\"b\":2},{\"c\":399,\"d\":{\"e\":[399]},\"f\":3},[\"c\",\"d\",\"f\"]]";
        for sites_left in [crate::bytecode::STATIC_KEY_PLAN_VM_MAX_SITES, 2, 1, 0] {
            let main = Box::leak(Box::new(program("var ready=true;")));
            let mut vm = Vm::new(main);
            vm.run().expect("host runs");
            vm.static_key_plan_sites = crate::bytecode::STATIC_KEY_PLAN_VM_MAX_SITES - sites_left;
            vm.eval_script_with(SRC, false).expect("script runs");
            assert_eq!(vm.output, [WANT], "with {sites_left} plan sites left");
        }
    }
}

#[cfg(test)]
mod eval_cache_tests {
    use super::*;

    /// Thousands of indirect evals, each a different source, leave a direct
    /// eval's repeats their room: they are installed once, not at every run.
    #[test]
    fn indirect_evals_leave_room_for_direct_ones() {
        const INDIRECT: usize = crate::vm::DIRECT_EVAL_CACHE_MAX_ENTRIES + 100;
        let source = format!(
            "for (let i = 0; i < {INDIRECT}; i++) (0, eval)('1 + ' + i); \
             function f(a) {{ return eval('a + 1'); }} \
             let s = 0; for (let i = 0; i < 500; i++) s += f(i); console.log(s);"
        );
        let ast = crate::front::parse_script(&source).expect("source parses");
        let main = Box::leak(Box::new(crate::compile::compile_program(&ast, &source).expect("source compiles")));
        let mut vm = Vm::new(main);
        vm.run().expect("runs");
        assert_eq!(vm.output, ["125250"]);
        assert_eq!(vm.indirect_eval_entries, crate::vm::INDIRECT_EVAL_CACHE_MAX_ENTRIES);
        assert_eq!(vm.direct_eval_entries.len(), crate::vm::INDIRECT_EVAL_CACHE_MAX_ENTRIES + 1);
        assert_eq!(vm.eval_funcs.len(), INDIRECT + 1, "the direct eval was installed once");
    }
}
