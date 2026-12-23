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

    /// Run the body of the loop headed at `head`, if it has one, over the top
    /// frame: where the interpreter resumes, with any throw pending.
    #[inline(never)]
    pub(crate) fn try_run_opt_osr(&mut self, func_id: u32, head: u32, base: usize) -> Option<usize> {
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
        }
        Some(bail as usize)
    }
}
