//! A running loop's move from its memory region to the body Tier O makes for
//! it (`codegen::opt::osr`).

use super::*;
use crate::codegen::{control_targets, OsrEntry, OsrKind, OsrState};

/// Back-edges between a memory region's looks at whether its loop should have
/// a body of its own (`Vm::osr_poll`), and while one is being made.
const EDGES: i32 = 1_000;
const EDGES_PENDING: i32 = 100;

/// Looks at inner loops without the region's own coming round, after which
/// the inner one is asked for by itself.
const INNER_LOOKS: u32 = 16;

/// Win64 helper at a back-edge of a memory region whose count ran out: `at`
/// is the loop's head and `start` the region's. 1 to leave the region at `at`,
/// where `Vm::osr_after_region` takes the loop over. No user code.
///
/// # Safety
/// `vm` is the running VM.
pub(crate) extern "efiapi" fn jit_osr_poll(vm: *mut core::ffi::c_void, func_id: u32, start: u32, at: u32) -> u64 {
    // SAFETY: exclusive view; the region holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let leave = vm.osr_poll(func_id, start, at);
    vm.heap.osr_poll.left = leave;
    leave as u64
}

env_off_switch! {
    /// A loop around one that has a body of its own goes to Tier O with no
    /// region first (`Vm::osr_direct_loop`).
    fn osr_around_enabled() = "ZIPP_NO_OPT_OSR_AROUND"
}

env_off_switch! {
    /// A loop whose function's body deopted stays in the interpreter for the
    /// rest of the call (`Vm::osr_after_deopt`).
    fn osr_after_deopt_enabled() = "ZIPP_NO_OPT_OSR_AFTER_DEOPT"
}

/// Back-edges of a loop in the interpreter, over all calls since its
/// function's body deopted, after which it gets a body of its own; of a loop
/// around others; and how many loops of a function are watched.
const DEOPT_EDGES: u32 = 1_000;
const DEOPT_EDGES_OUTER: u32 = 100;
const DEOPT_LOOPS: usize = 8;

impl Vm<'_> {
    fn osr_poll(&mut self, func_id: u32, start: u32, at: u32) -> bool {
        self.jit.opt_poll();
        self.jit_code_coming();
        let inner = at != start;
        let state = self.jit.osr_state(func_id, at);
        let next = if state == OsrState::Pending { EDGES_PENDING } else { EDGES };
        let p = &mut self.heap.osr_poll;
        if inner {
            p.inner = next;
        } else {
            p.outer = next;
            p.looks = 0;
        }
        if self.frames.last().is_none_or(|f| f.func != func_id) {
            return false;
        }
        match state {
            OsrState::Ready | OsrState::Wanted => return true,
            OsrState::Pending | OsrState::Off => return false,
            OsrState::Idle => {}
        }
        if inner {
            // The outer loop's body holds this one: it looks when it next
            // comes round, if it does.
            let p = &mut self.heap.osr_poll;
            p.outer = 0;
            p.looks += 1;
            if p.looks < INNER_LOOKS && self.jit.osr_state(func_id, start) != OsrState::Off {
                return false;
            }
        }
        self.jit.osr_ask(func_id, at)
    }

    /// The loop `head..=end` of the top frame's `func_id` came round often
    /// enough for a body, and is one Tier O serves better than any region: one
    /// of plain ops over arrays whose elements the frame shows, or around such
    /// a loop, or around any that has its own body: a region would run that
    /// loop's code again in its own tier. `None` for any other; else where the
    /// interpreter goes on, if the body ran.
    pub(crate) fn osr_direct_loop(&mut self, func_id: u32, head: u32, end: usize, base: usize) -> Option<Option<usize>> {
        let ran = self.osr_direct_loop_in(func_id, head, end, base);
        if ran.is_none() {
            self.jit.osr_yield_short(func_id, head, end as u32);
        }
        ran
    }

    fn osr_direct_loop_in(&mut self, func_id: u32, head: u32, end: usize, base: usize) -> Option<Option<usize>> {
        self.jit.opt_poll();
        match self.jit.osr_state(func_id, head) {
            OsrState::Off => return None,
            OsrState::Idle | OsrState::Wanted => {
                let p = self.func(func_id as usize);
                if !crate::codegen::opt_ta_lane_enabled()
                    || !self.jit.opt_may_compile(func_id)
                    || !crate::codegen::opt_loop_ok(p, func_id, head as usize, end)
                {
                    return None;
                }
                let code = &p.code[head as usize..=end];
                // Registers hold what the plain ops of a region write to
                // globals; Tier O stores it each time round.
                let stores = code.iter().any(|i| {
                    matches!(
                        i,
                        Instr::StoreGlobal { .. } | Instr::StoreGlobalStrict { .. } | Instr::StoreGlobalResolved { .. }
                    )
                });
                let element = |i: &Instr| matches!(i, Instr::GetIndex { .. } | Instr::SetIndex { .. });
                let inner = |state| osr_around_enabled() && self.jit.osr_encloses(func_id, head, end as u32, state);
                if inner(OsrState::Pending) {
                    // Asked again when the inner loop's body is there or is
                    // not to be. No region takes a loop with one on its way,
                    // and would not be asked for a second time.
                    self.jit.region_defer(func_id, head);
                    return Some(None);
                }
                if inner(OsrState::Ready) {
                    // Its own inner loop has shown what this one's code meets.
                } else if stores || !code.iter().any(element) {
                    return None;
                } else if !self.jit.osr_encloses_direct(func_id, head, end as u32) {
                    if !code.iter().all(crate::codegen::plain_loop_op) {
                        return None;
                    }
                    self.note_ta_kinds(func_id, base, Some((head as usize, end)));
                    let p = self.func(func_id as usize);
                    let kinds = self.jit.ta_site_kinds(func_id, &p.code);
                    if (head as usize..=end).any(|ip| element(&p.code[ip]) && kinds.get(ip).is_none_or(|&k| k == 0)) {
                        return None;
                    }
                    // A region has these loops in vectors.
                    if crate::codegen::vector_loop_shape(&p.code, head as usize, end, &kinds) {
                        return None;
                    }
                    // A property of an Array's elements: a region finds their
                    // shapes first.
                    let any = crate::codegen::ELEM_ARRAY + 1;
                    let reads_prop = |i: &Instr| match *i {
                        Instr::GetProp { name, .. } => {
                            p.string_constants.get(name as usize).is_none_or(|k| k != "length")
                        }
                        _ => false,
                    };
                    if kinds[head as usize..=end].contains(&any) && p.code[head as usize..=end].iter().any(reads_prop) {
                        return None;
                    }
                }
                self.jit.osr_mark_direct(func_id, head);
                self.osr_plan(func_id, head, base);
            }
            OsrState::Pending | OsrState::Ready => {}
        }
        self.osr_direct_run(func_id, head, base)
    }

    /// The body of `func_id` deopted at `at`, a position in its code or none:
    /// the interpreter runs the loops that end after it, to their ends. Those
    /// that do for long are offered to `osr_after_deopt`.
    pub(crate) fn arm_deopt_loops(&mut self, func_id: u32, at: usize) {
        if !osr_after_deopt_enabled() {
            return;
        }
        let code = &self.func(func_id as usize).code;
        let at = if at < code.len() { at } else { 0 };
        let mut loops: Vec<(u32, u32)> = Vec::new();
        for (ip, i) in code.iter().enumerate().skip(at) {
            let Instr::Jump { target } = *i else {
                continue;
            };
            if target as usize >= ip {
                continue;
            }
            match loops.iter_mut().find(|l| l.0 == target) {
                Some(l) => l.1 = ip as u32,
                None => loops.push((target, ip as u32)),
            }
        }
        loops.truncate(DEOPT_LOOPS);
        for &(head, end) in &loops {
            let around = loops.iter().any(|&(h, e)| (h, e) != (head, end) && head <= h && e <= end);
            let edges = if around { DEOPT_EDGES_OUTER } else { DEOPT_EDGES };
            self.jit.arm_deopt_loop(func_id, head, edges);
        }
    }

    /// The loop `head..=end` of the top frame's `func_id` came round that
    /// often in the interpreter after the function's body deopted: the body is
    /// made again with what it learned, for the next call, and the loop gets
    /// one of its own for this. As `osr_direct_loop`.
    pub(crate) fn osr_after_deopt(&mut self, func_id: u32, head: u32, end: usize, base: usize) -> Option<Option<usize>> {
        self.jit.opt_poll();
        self.jit.opt_deopt_costly(func_id);
        if matches!(self.jit.osr_state(func_id, head), OsrState::Idle | OsrState::Wanted) {
            let p = self.func(func_id as usize);
            if self.jit.opt_may_compile(func_id) && crate::codegen::opt_loop_ok(p, func_id, head as usize, end) {
                self.jit.osr_mark_direct(func_id, head);
                self.osr_plan(func_id, head, base);
            } else {
                self.jit.osr_off(func_id, head);
            }
        }
        let ran = self.osr_direct_run(func_id, head, base);
        if ran.is_none() {
            self.jit.drop_deopt_loop(func_id, head);
        }
        ran
    }

    /// Run the loop's body, or wait for it: asked again at the next back-edge
    /// nothing serves. `None` when Tier O did not take the loop.
    pub(super) fn osr_direct_run(&mut self, func_id: u32, head: u32, base: usize) -> Option<Option<usize>> {
        self.jit.region_defer(func_id, head);
        match self.jit.osr_state(func_id, head) {
            OsrState::Off => None,
            OsrState::Ready => {
                self.jit.mark_has_region(func_id);
                Some(self.try_run_opt_osr(func_id, head, base))
            }
            _ => Some(None),
        }
    }

    /// The loop `bounds` of `func_id` ran to its end in a memory region or a
    /// body of its own. Two such runs of a substantial loop take a function
    /// seldom entered to Tier O on its next call.
    pub(super) fn note_loop_done(&mut self, func_id: u32, bounds: (u32, u32)) {
        if !self.jit.has_reg_region(func_id)
            && !self.jit.has_kernel_region(func_id)
            && self.jit.fn_state(func_id) == crate::codegen::FN_COLD
            && self.jit.opt_may_compile(func_id)
            && !self.jit.opt_compiles_now(func_id)
            && self.jit.note_mem_region_exit_for_opt(func_id, bounds, self.func(func_id as usize).code.len())
        {
            let const_strs = self.jit_build_const_strs(func_id);
            if crate::codegen::opt_admits(self.func(func_id as usize), &const_strs, None) {
                self.jit.opt_tier_up_osr(func_id);
            }
        }
    }

    /// The memory region left at the loop head `at` for its body: plan it, or
    /// run it. Where the interpreter goes on.
    #[cold]
    #[inline(never)]
    pub(crate) fn osr_after_region(&mut self, func_id: u32, at: u32, base: usize) -> usize {
        if self.jit.osr_state(func_id, at) == OsrState::Wanted {
            self.osr_plan(func_id, at, base);
        }
        self.try_run_opt_osr(func_id, at, base).unwrap_or(at as usize)
    }

    pub(super) fn osr_plan(&mut self, func_id: u32, head: u32, base: usize) {
        let proto = self.func(func_id as usize);
        let last = proto.code.iter().enumerate().skip(head as usize).filter(|(_, i)| {
            control_targets(i).into_iter().flatten().any(|t| t == head)
        });
        let Some(end) = last.map(|(ip, _)| ip as u32).last() else {
            self.jit.osr_off(func_id, head);
            return;
        };
        // A region keeps the globals such a loop writes in registers; Tier O
        // would load and store them each time round.
        let code = &proto.code[head as usize..=end as usize];
        if code.iter().any(|i| matches!(i, Instr::StoreGlobalResolved { .. })) {
            self.jit.osr_off(func_id, head);
            return;
        }
        self.note_ta_kinds(func_id, base, Some((head as usize, end as usize)));
        let proto = self.func(func_id as usize);
        let nregs = proto.reg_count as usize;
        let (entry_failed, rounds) = self.jit.osr_learned(func_id, head);
        let kinds = (0..nregs)
            .map(|r| {
                let v = self.regs[base + r];
                if rounds >= 2 {
                    OsrKind::Boxed
                } else if v.is_int() && !entry_failed {
                    OsrKind::Int
                } else if v.is_number() {
                    OsrKind::Double
                } else {
                    OsrKind::Boxed
                }
            })
            .collect();
        self.jit.osr_planning(Some(func_id));
        self.jit_plan_body(func_id, base, Vec::new(), Some(OsrEntry { head, end, kinds }));
        self.jit.osr_planning(None);
        self.jit_code_coming();
        // Planned from global slots compiled code may not touch.
        if self.jit.osr_state(func_id, head) == OsrState::Wanted {
            self.jit.osr_off(func_id, head);
        }
    }

    /// Note the typed-array kinds (`Jit::note_ta_kind`) of a function's
    /// element accesses by the values its frame at `base` holds now: those of
    /// the running loop `bounds`, or with none, at its entry, those of a
    /// parameter it never writes. A loop's array is one it does not write,
    /// or writes last before the access, or reads from a global. A plain
    /// Array counts in a loop.
    pub(crate) fn note_ta_kinds(&mut self, func_id: u32, base: usize, bounds: Option<(usize, usize)>) {
        if !crate::codegen::opt_ta_lane_enabled() {
            return;
        }
        let proto = self.func(func_id as usize);
        let code = &proto.code;
        let (head, end) = bounds.unwrap_or((0, code.len().wrapping_sub(1)));
        let mut seen = Vec::new();
        for (ip, ins) in code.iter().enumerate().take(end.wrapping_add(1)).skip(head) {
            let obj = match *ins {
                Instr::GetIndex { obj, .. } | Instr::SetIndex { obj, .. } => obj,
                Instr::IterNext { iter, .. } if bounds.is_some() => iter,
                _ => continue,
            };
            let writes = |k: &usize| crate::codegen::result_reg(&code[*k]) == Some(obj);
            let v = match bounds {
                Some(_) => self.loop_value(code, (head, end), base, ip, obj, 0),
                None => match (0..ip).rev().find(writes).map(|k| code[k]) {
                    Some(Instr::LoadGlobal { idx, .. }) => self.globals.get(idx as usize).copied(),
                    None if !(ip..=end).any(|k| writes(&k)) && (1..=proto.param_count).contains(&obj) => {
                        self.regs.get(base + obj as usize).copied()
                    }
                    _ => None,
                },
            };
            if let Some(v) = v.filter(|v| v.is_heap()) {
                match self.heap.get(v.heap_index()) {
                    HeapObj::TypedArray { kind: kind @ 0..=8, .. } if !matches!(ins, Instr::IterNext { .. }) => {
                        seen.push((ip, *kind));
                    }
                    HeapObj::Array(items) if bounds.is_some() => {
                        let key = match *ins {
                            Instr::SetIndex { key, .. } => self.loop_value(code, (head, end), base, ip, key, 0),
                            _ => None,
                        };
                        let at = key.map(|k| if k.is_int() { k.as_int() as usize } else { usize::MAX });
                        if at.is_some_and(|at| at == items.len() || items.get(at).is_some_and(|v| v.is_hole())) {
                            seen.push((ip, crate::codegen::ELEM_PUT));
                        } else if at.is_none_or(|at| at < items.len()) {
                            // A few elements, from its start to its end.
                            let kind = |v: &Value| match v {
                                v if v.is_int() => crate::codegen::ELEM_INTS,
                                v if v.is_number() => crate::codegen::ELEM_NUMS,
                                _ => crate::codegen::ELEM_ARRAY,
                            };
                            let sample = items.iter().step_by(items.len() / 16 + 1).chain(items.last());
                            seen.push((ip, sample.map(kind).max().unwrap_or(crate::codegen::ELEM_ARRAY)));
                        }
                    }
                    _ => {}
                }
            }
        }
        let len = code.len();
        for (ip, kind) in seen {
            self.jit.note_ta_kind(func_id, ip, len, kind);
        }
    }

    /// What register `r` holds at `at` in the loop `span`, going by the frame
    /// at `base` as it stands at the loop's head: a value the loop leaves
    /// alone, or puts there from a global or an element of such an Array, or
    /// that nothing overwrites by the end of a turn.
    fn loop_value(
        &self,
        code: &[Instr],
        span: (usize, usize),
        base: usize,
        at: usize,
        r: u16,
        depth: u8,
    ) -> Option<Value> {
        let writes = |k: &usize| crate::codegen::result_reg(&code[*k]) == Some(r);
        let writer = (span.0..at).rev().find(writes);
        match writer.map(|k| (k, code[k])) {
            Some((_, Instr::LoadGlobal { idx, .. })) => self.globals.get(idx as usize).copied(),
            Some((k, Instr::GetIndex { obj, key, .. })) if depth < 2 => {
                let array = self.loop_value(code, span, base, k, obj, depth + 1).filter(|v| v.is_heap())?;
                let HeapObj::Array(items) = self.heap.get(array.heap_index()) else {
                    return None;
                };
                let i = self.loop_value(code, span, base, k, key, depth + 1).filter(|v| v.is_int());
                items.get(i.map_or(0, |v| v.as_int() as usize)).or(items.first()).copied()
            }
            // The array a `for...of` goes over is its own iterator.
            Some((k, Instr::GetIterator { src, .. })) if depth < 4 => {
                self.loop_value(code, span, base, k, src, depth + 1).filter(|v| {
                    v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::Array(_))
                })
            }
            Some((k, Instr::IterNext { iter, .. })) if depth < 4 => {
                let array = self.loop_value(code, span, base, k, iter, depth + 1).filter(|v| v.is_heap())?;
                let HeapObj::Array(items) = self.heap.get(array.heap_index()) else {
                    return None;
                };
                items.first().copied()
            }
            _ if (at..=span.1).any(|k| writes(&k)) && (writer.is_some() || !self.steps(code, span, at, r)) => None,
            _ => self.regs.get(base + r as usize).copied(),
        }
    }

    /// Whether the loop `span` writes `r` from `at` on only to step it by an
    /// integer: at `at` it still holds what it does at the head.
    fn steps(&self, code: &[Instr], span: (usize, usize), at: usize, r: u16) -> bool {
        code[at..=span.1]
            .iter()
            .filter(|i| crate::codegen::result_reg(i) == Some(r))
            .all(|i| matches!(*i, Instr::AddInt { dst, a, .. } if dst == a))
    }

    /// Run the body of the loop headed at `head`, if it has one, over the top
    /// frame: where the interpreter resumes, with any throw pending.
    #[inline(never)]
    pub(crate) fn try_run_opt_osr(&mut self, func_id: u32, head: u32, base: usize) -> Option<usize> {
        if self.params_shared(func_id) {
            return None;
        }
        let epoch = self.global_route_epoch;
        if let Some((end, slow, inlined)) = self.jit.osr_routes_unknown(func_id, head, epoch) {
            let code = &self.func(func_id as usize).code[head as usize..=end as usize];
            let ok = self.code_globals_routable(code, Some(&slow))
                && inlined.iter().all(|&c| self.code_globals_routable(&self.func(c as usize).code, None));
            self.jit.osr_set_routes(func_id, head, epoch, ok);
        }
        let run = self.jit.osr_run(func_id, head)?;
        let top = self.frames.len().checked_sub(1)?;
        let f = &self.frames[top];
        if f.func != func_id || f.base != base {
            return None;
        }
        // The body runs with its lazy brackets' handlers off the frame, and
        // every way out of it puts them back.
        let kept = f.handlers.len().checked_sub(run.handlers.len())?;
        let same = |h: &Handler, &(packed, finally): &(u64, bool)| match *h {
            Handler::Finally { target, kind_reg, val_reg } => {
                finally && packed == (target as u64) << 32 | (kind_reg as u64) << 16 | val_reg as u64
            }
            Handler::Catch { target, reg } => !finally && packed == (target as u64) << 16 | reg as u64,
        };
        if !f.handlers[kept..].iter().zip(&run.handlers).all(|(h, p)| same(h, p)) {
            return None;
        }
        let closure = f.closure;
        let callee = if f.callee.is_heap() { f.callee.heap_index() } else { NO_CLOSURE };
        let upvals_raw = self.resolve_upvals_raw(closure);
        let activation = self.enter_tierc_activation(closure, callee, false, upvals_raw)?;
        self.frames[top].handlers.truncate(kept);
        // SAFETY: the window lies in the pinned register file.
        let regs = unsafe { self.regs.as_mut_ptr().add(base) } as *mut u64;
        let vm = self as *mut Vm as *mut core::ffi::c_void;
        let t0 = crate::codegen::cycle_stamp();
        let route = self.route_run_begin();
        // SAFETY: as `try_run_jit`'s run; the body is entered at its top, and
        // evicting it while it runs only parks it.
        let (_, bail) = unsafe { crate::codegen::run_entry_at(run.entry, regs, vm, crate::codegen::NO_BAIL) };
        self.route_run_end(route);
        let ticks = crate::codegen::cycle_stamp().wrapping_sub(t0);
        self.leave_tierc_activation(activation);
        // A `return` is outside every loop, so no body of one returns.
        assert_ne!(bail, crate::codegen::NO_BAIL, "a loop's body leaves at a position");
        if self.pending_throw.is_none() {
            self.jit.osr_note_exit(run.body_gen, bail, ticks);
            if !(head..=run.end).contains(&bail) {
                self.note_loop_done(func_id, (head, run.end));
            }
        }
        Some(bail as usize)
    }
}
