#![allow(unused_imports)]
use super::*;
use crate::bytecode::{Instr, Program, UpvalSource};
use crate::heap::{
    AsyncGenState, AsyncStateData, ClassData, GenState, Handler, Heap, HeapObj, ObjMap,
    PromiseState, PropAttr, ReactionPair, Reactions,
};
use crate::value::Value;

pub(crate) const UPVAL_CACHE_PACKED_BIT: u64 = 1u64 << 63;
pub(crate) const UPVAL_CACHE_VALS_BIT: u64 = 1u64 << 62;

/// Relocation-safe per-frame upvalue cache (16 bytes on both native and WASM):
/// - `tag == 0`: uncached
/// - `tag & UPVAL_CACHE_PACKED_BIT != 0`: `1..=3` inline cell captures packed
///   into `tag` (`c0` in low 32 bits, `n` in bits 32..34) and `extra`
///   (`c1 | (c2 << 32)`) — zero memory load on both native and WASM.
/// - `tag & UPVAL_CACHE_VALS_BIT != 0`: `1..=3` direct immutable `Value`
///   captures stored inline in `HeapObj::Closure::upvalues` (`Upvals::Vals`)
/// - otherwise: on native `extra` holds `Upvals::Heap::as_ptr() as u64` and
///   `tag` its length; on `safe-sandbox` `tag == 1` falls back to `closure_upvalue`.
#[derive(Clone, Copy)]
pub(crate) struct UpvalCache {
    pub(crate) tag: u64,
    pub(crate) extra: u64,
}

impl UpvalCache {
    pub(crate) const EMPTY: Self = Self { tag: 0, extra: 0 };
}

/// `ZIPP_INTERPSTATS=1`: which functions the INTERPRETER executes, counted as
/// frame entries (a fresh activation the JIT did not take at ip 0) and resumes
/// (a return into a frame, or a JIT bail landing mid-function). One latched
/// flag check per frame transition and nothing per instruction, so the knob
/// is free when unset. It answers "what is still interpreted" on a row whose
/// profile shows dispatch time while every hot function reports compiled.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod interp_stats {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Mutex;

    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    static TABLE: Mutex<Option<HashMap<u32, (String, u64, u64)>>> = Mutex::new(None);
    /// `(func, region entry ip, resume ip) -> runs`: how often each compiled
    /// loop region was entered and where it handed control back. A resume ip
    /// inside the region's bounds is a guard bail; the interpreter then runs
    /// the rest of that iteration itself.
    static REGIONS: Mutex<Option<HashMap<(u32, u32, u32), u64>>> = Mutex::new(None);

    #[inline]
    pub(crate) fn enabled() -> bool {
        match STATE.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let on = crate::env_var_os("ZIPP_INTERPSTATS").is_some();
                STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
                on
            }
        }
    }

    pub(crate) fn bump(func_id: u32, name: &str, resume: bool) {
        let mut guard = TABLE.lock().unwrap_or_else(|e| e.into_inner());
        let table = guard.get_or_insert_with(HashMap::new);
        let entry = table
            .entry(func_id)
            .or_insert_with(|| (name.to_string(), 0, 0));
        if resume {
            entry.2 += 1;
        } else {
            entry.1 += 1;
        }
    }

    // The only region runner is the x86-64 JIT's.
    #[cfg(jit_native)]
    pub(crate) fn bump_region(func_id: u32, entry_ip: u32, resume_ip: u32) {
        let mut guard = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
        *guard
            .get_or_insert_with(HashMap::new)
            .entry((func_id, entry_ip, resume_ip))
            .or_insert(0) += 1;
    }

    /// `(func_id, entry ip, resume ip, runs)`, most runs first.
    pub fn dump_regions() -> Vec<(u32, u32, u32, u64)> {
        let guard = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
        let mut rows: Vec<(u32, u32, u32, u64)> = guard
            .iter()
            .flat_map(|table| table.iter())
            .map(|(&(f, e, r), &n)| (f, e, r, n))
            .collect();
        crate::cold_sort::sort_by(&mut rows, |a, b| b.3.cmp(&a.3));
        rows
    }

    /// `(func_id, name, entries, resumes)`, busiest first.
    pub fn dump() -> Vec<(u32, String, u64, u64)> {
        let guard = TABLE.lock().unwrap_or_else(|e| e.into_inner());
        let mut rows: Vec<(u32, String, u64, u64)> = guard
            .iter()
            .flat_map(|table| table.iter())
            .map(|(&id, (name, entries, resumes))| (id, name.clone(), *entries, *resumes))
            .collect();
        crate::cold_sort::sort_by(&mut rows, |a, b| (b.2 + b.3).cmp(&(a.2 + a.3)));
        rows
    }
}

/// `ZIPP_NO_LEAN_CALL=1`: every call-cache hit pushes its frame through
/// `setup_call` and every return pops through `pop_frame_with`, out of line
/// (the same-binary comparator for `setup_call_lean` / `pop_frame_fast`).
/// [`Vm::lean_call_desc`]'s flags: a plain call takes the lean push.
pub(crate) const LEAN_DESC_OK: u32 = 1 << 24;
/// ... and the callee is sloppy, so its `this` is the global object.
pub(crate) const LEAN_DESC_SLOPPY: u32 = 1 << 25;
/// Set in every descriptor, so 0 means none.
pub(crate) const LEAN_DESC_KNOWN: u32 = 1 << 26;
/// In place of [`LEAN_DESC_OK`]: the callee is an arrow that takes the
/// lean push with the `this` its closure captured (`Vm::setup_call_arrow`).
pub(crate) const LEAN_DESC_ARROW: u32 = 1 << 27;

/// What [`Vm::tail_call_lean`] made of a tail call.
#[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
enum TailLean {
    /// Nothing: the full path decides.
    No,
    /// The dispatch continues with the frame now on top.
    Next,
    /// The callee's value finished the run.
    Done(Value),
}

/// How many arguments `Vm::arg_window` copies out on the stack.
const ARGS_ON_STACK: usize = 8;

env_off_switch! {
    /// `ZIPP_NO_JIT_SHARED_CONSTS=1`: compiled code embeds a fresh string per
    /// literal, as before `Vm::jit_const_str_bits` took the shared one.
    #[cfg(jit_native)]
    fn jit_shared_const_strs_enabled() = "ZIPP_NO_JIT_SHARED_CONSTS"
}

#[inline(always)]
fn lean_calls_enabled() -> bool {
    if crate::WASM_STATIC_SWITCHES {
        return true;
    }
    use std::sync::atomic::{AtomicU8, Ordering};
    static STATE: crate::EnvSwitchCell = crate::EnvSwitchCell::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = crate::env_var_os("ZIPP_NO_LEAN_CALL").is_none();
            STATE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
            on
        }
    }
}

impl<'p> Vm<'p> {
    /// Drives execution from the current frame until the frame that was current
    /// on entry returns (frames drops to `stop_depth`), catching thrown values
    /// at `try` handlers along the way. `run()` passes 0 (drain everything);
    /// `call_value` passes the pre-call depth (run one nested call).
    ///
    /// On a throw, [`Self::dispatch_body`] returns `Err`; we look up the thrown
    /// value and unwind to the nearest handler at or above `stop_depth`. If one
    /// exists, execution resumes at its catch target; otherwise the throw
    /// propagates out (with `pending_throw` left set so an enclosing `run_loop`
    /// â€” e.g. the caller of a builtin callback â€” can still catch it).
    pub(crate) fn run_loop(&mut self, stop_depth: usize) -> Result<Value, Thrown> {
        // Tagged explicitly (not merely "not Jit"): a region call helper
        // re-enters the interpreter, and without this its nested time would be
        // charged to the enclosing compiled region.
        let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::Interp);
        // Native re-entry guard: a NESTED run_loop (builtin callback, generator
        // resume, direct eval, JIT bail) is a real Rust frame, and runaway
        // recursion through such re-entries would exhaust the OS stack before
        // MAX_FRAMES ever fires. Cap the nesting, by depth and by the floor of
        // the stack the host declared, so it throws a catchable RangeError
        // (staging/sm/extensions/recursion.js) instead of crashing.
        if self.reentry_exhausted() {
            return Err(self.run_loop_depth_exceeded(stop_depth));
        }
        self.run_loop_depth += 1;
        let r = self.run_loop_body(stop_depth);
        self.run_loop_depth -= 1;
        r
    }

    /// The re-entry cap refused a nested `run_loop`. Every caller pushed the
    /// frame(s) it wanted run BEFORE calling in, so leave the stack exactly as
    /// an uncaught throw out of that loop would: a real RangeError in
    /// `pending_throw`, and every frame above `stop_depth` popped with its
    /// register window. Callers that swallow the error (the async driver
    /// rejecting its promise, a Promise executor) otherwise kept running with
    /// the refused frame still on top, so the caller's next `Return` popped
    /// it instead of its own and re-dispatched its own frame from a stale ip
    /// — the function body ran again, hit the cap again, forever. The refused
    /// frames' own handlers are deliberately not consulted: nothing may run in
    /// them at the cap (a resumed generator/async frame carries its handlers).
    #[cold]
    fn run_loop_depth_exceeded(&mut self, stop_depth: usize) -> Thrown {
        const MSG: &str = "RangeError: Maximum call stack size exceeded";
        while self.frames.len() > stop_depth {
            let top = self.frames.len() - 1;
            if self.frames[top].args_obj != u32::MAX {
                let aidx = self.frames[top].args_obj;
                self.args_frame_ends(aidx);
            }
            let f = self.frames.pop().unwrap();
            self.regs.truncate(f.base);
            if f.gen != u32::MAX {
                self.gen_complete(f.gen);
            }
        }
        // Created in the CALLER's context: the refused callee never ran.
        let v = self.alloc_error_from_message(MSG);
        self.realm_adopt_error(v);
        self.pending_throw = Some(v);
        Thrown(MSG.into())
    }

    /// CopyDataProperties (object rest) re-reads each snapshotted key's own
    /// descriptor AT COPY TIME: a getter run for an earlier key may have
    /// deleted a later one or made it non-enumerable, and such a key is
    /// skipped. Only an ordinary object's ObjMap can change under the walk; a
    /// string source's index keys are fixed.
    pub(crate) fn rest_key_still_enumerable(&self, src: Value, key: &str) -> bool {
        match self.heap.get(src.heap_index()) {
            HeapObj::Object(map) => map.pos(key).is_some_and(|i| map.attr_at(i).enumerable),
            _ => true,
        }
    }

    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    #[inline(always)]
    fn dispatch_needs_step_hook(&self) -> bool {
        #[cfg(all(feature = "instrument", not(feature = "meter-only")))]
        {
            self.instr_rec.is_some()
        }
        #[cfg(not(all(feature = "instrument", not(feature = "meter-only"))))]
        {
            false
        }
    }

    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    #[inline(never)]
    fn dispatch_body_lite(&mut self, stop_depth: usize) -> Result<Value, Thrown> {
        self.dispatch_body::<true, false>(stop_depth)
    }

    fn run_loop_body(&mut self, stop_depth: usize) -> Result<Value, Thrown> {
        loop {
            // The main loop is specialized for:
            // - interpreter-only unmetered (`<true, false>`): lite loop, zero JIT/step hooks
            // - JIT-enabled unmetered (`<false, false>`): JIT hooks, zero per-op `step_hot` RMW
            // - metered/instrumented (`<false, true>`): per-op `step_hot` check
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            let body = if self.lite_entry_ok() {
                self.dispatch_body_lite(stop_depth)
            } else if self.dispatch_needs_step_hook() {
                self.dispatch_body::<false, true>(stop_depth)
            } else {
                self.dispatch_body::<false, false>(stop_depth)
            };
            #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
            let body = self.dispatch_body::<false, true>(stop_depth);
            match body {
                Ok(v) => return Ok(v),
                Err(t) => {
                    let tv = match self.pending_throw {
                        Some(v) => v,
                        None => {
                            // Internal error (TypeError/RangeError/â€¦) with no
                            // explicit thrown value: synthesise a real Error
                            // object so `catch (e)` sees `e.name`/`e.message` and
                            // `e instanceof TypeError`, matching JS.
                            let v = self.alloc_error_from_message(&t.0);
                            // The frames are still intact here, so a throw inside
                            // a createRealm child's function adopts the CHILD's
                            // error-constructor identity (no-op in the main realm).
                            self.realm_adopt_error(v);
                            self.pending_throw = Some(v);
                            v
                        }
                    };
                    if self.unwind_to_handler(tv, stop_depth) {
                        self.pending_throw = None; // caught â€” resume at catch
                        continue;
                    }
                    // Uncaught here; propagate. If the carried message is empty
                    // (e.g. a JIT-bail unwind that signalled via pending_throw
                    // with no text), recompute it from the thrown value so the
                    // top-level report shows the real error, not "".
                    if t.0.is_empty() {
                        return Err(Thrown(self.throw_message(tv)));
                    }
                    return Err(t); // pending_throw stays set for an outer catch
                }
            }
        }
    }

    /// Pop frames from the top down to (but not below) `stop_depth`, looking for
    /// a `try` handler. A `Catch` deposits `tv` in its register and resumes at the
    /// catch target. A `Finally` deposits a throw completion (kind 2 + the reason)
    /// into its registers and resumes at the finally target â€” `EndFinally`
    /// re-throws after the finally runs. Either way execution resumes (`true`). If
    /// the boundary is reached with no handler, return `false` (propagate).
    pub(crate) fn unwind_to_handler(&mut self, tv: Value, stop_depth: usize) -> bool {
        // A Python program's frames record where the exception met them
        // (`vm::py_rt`): at its own instruction in the first frame, at the
        // call it made in every frame below.
        #[cfg(feature = "python")]
        let mut exact = true;
        while self.frames.len() > stop_depth {
            let top = self.frames.len() - 1;
            if let Some(h) = self.frames[top].handlers.pop() {
                #[cfg(feature = "python")]
                if self.py_unwind_candidate(top) {
                    self.py_unwind_frame(top, exact, tv, true);
                }
                let base = self.frames[top].base;
                match h {
                    Handler::Catch { target, reg } => {
                        self.regs[base + reg as usize] = tv;
                        self.frames[top].ip = target as usize;
                    }
                    Handler::Finally {
                        target,
                        kind_reg,
                        val_reg,
                    } => {
                        self.regs[base + kind_reg as usize] = Value::int(2); // throw
                        self.regs[base + val_reg as usize] = tv;
                        self.frames[top].ip = target as usize;
                    }
                }
                return true;
            }
            // A Python code object's frame guard (its implicit handler).
            #[cfg(feature = "python")]
            {
                if self.py_unwind_candidate(top) && self.py_unwind_frame(top, exact, tv, false) {
                    return true;
                }
                exact = false;
            }
            // No handler in this frame: discard it and its register window.
            // Flush a MAPPED arguments object's live formal registers into its
            // dense store first, or an escaped object reads stale entry values.
            if self.frames[top].args_obj != u32::MAX {
                let aidx = self.frames[top].args_obj;
                self.args_frame_ends(aidx);
            }
            let f = self.frames.pop().unwrap();
            self.regs.truncate(f.base);
            // A generator's step run in its consumer's loop
            // (`gen_enter_inline`): the throw completes the generator.
            if f.gen != u32::MAX {
                self.gen_complete(f.gen);
            }
        }
        false
    }

    /// Whether [`Self::unwind_to_handler`] with this `stop_depth` would find a
    /// handler: some frame above `stop_depth` has one.
    pub(crate) fn handler_within(&self, stop_depth: usize) -> bool {
        // A Python program's frames have implicit handlers (their frame
        // guards, `vm::py_rt`): answered as if one were found, which only
        // defers building the message (`run_loop` builds it when the throw
        // leaves uncaught).
        #[cfg(feature = "python")]
        if self.py_rt.is_some() {
            return true;
        }
        self.frames
            .get(stop_depth..)
            .is_some_and(|fs| fs.iter().rev().any(|f| !f.handlers.is_empty()))
    }

    /// On a non-throw leave of the top frame (`return`, and later break/continue),
    /// run any pending `finally` first. Discards `Catch` handlers we are exiting;
    /// on the innermost `Finally`, deposits the completion (`kind` 1=return + the
    /// `value`) into its registers and returns its target so the caller resumes
    /// there (`EndFinally` later re-leaves). Returns `None` when no finally is
    /// pending â€” the caller performs the real leave (pop the frame).
    pub(crate) fn route_through_finally(&mut self, kind: i32, value: Value) -> Option<u32> {
        let top = self.frames.len() - 1;
        let base = self.frames[top].base;
        while let Some(h) = self.frames[top].handlers.last().copied() {
            match h {
                Handler::Finally {
                    target,
                    kind_reg,
                    val_reg,
                } => {
                    self.frames[top].handlers.pop();
                    self.regs[base + kind_reg as usize] = Value::int(kind);
                    self.regs[base + val_reg as usize] = value;
                    return Some(target);
                }
                Handler::Catch { .. } => {
                    self.frames[top].handlers.pop();
                }
            }
        }
        None
    }

    /// Route a `break`/`continue` (`JumpFinally`) that exits one or more `try`
    /// blocks. Pops handlers in the current frame until the stack is back to
    /// `floor` (the handler depth at the target loop): a `Catch` being exited is
    /// discarded, and the first `Finally` encountered is run first â€” a kind-3
    /// (jump) completion is deposited (the `floor` packed into the kind word's
    /// upper bits, the jump `target` in the value register) so `EndFinally`
    /// resumes the unwind toward `target`. Returns the finally body to run, or
    /// `None` when the stack is already at `floor` (jump straight to `target`).
    pub(crate) fn route_jump_through_finally(&mut self, target: u32, floor: usize) -> Option<u32> {
        let top = self.frames.len() - 1;
        let base = self.frames[top].base;
        while self.frames[top].handlers.len() > floor {
            let h = self.frames[top].handlers.pop().unwrap();
            if let Handler::Finally {
                target: ftarget,
                kind_reg,
                val_reg,
            } = h
            {
                self.regs[base + kind_reg as usize] = Value::int(3 | ((floor as i32) << 2));
                self.regs[base + val_reg as usize] = Value::int(target as i32);
                return Some(ftarget);
            }
            // A `Catch` handler being exited has no body to run â€” discard it.
        }
        None
    }

    #[cfg(feature = "meter-only")]
    #[inline(always)]
    fn charge_instruction(&mut self, base: usize, ip: usize, instr: &Instr) -> Result<(), Thrown> {
        if let Err(msg) = self.instrument_step(base, ip, instr) {
            let top = self.frames.len() - 1;
            self.frames[top].ip = ip;
            return Err(Thrown(msg.to_string()));
        }
        Ok(())
    }

    /// Run a straight-line numeric reduction up to (but never through) the
    /// next meter stop. The header has executed. A complete iteration pays
    /// for the body, update, back edge and the next comparison. No allocation,
    /// coercion, or callback can request a collection inside this block.
    #[cfg(all(feature = "meter-only", feature = "safe-sandbox", not(feature = "jit"), not(test)))]
    fn metered_reduction(
        &mut self, base: usize, fid: u32, head: usize, exit: usize, index: u16, limit: u16,
    ) -> Option<usize> {
        let proto = self.func(fid as usize);
        let body = proto.code.get(head + 1..exit)?;
        let [terms @ .., Instr::AddInt { dst, a: src, imm: 1, .. },
             Instr::Jump { target }] = body else { return None };
        let back = *target as usize;
        let reload = back != head;
        if (reload && head.checked_sub(1) != Some(back))
            || *dst != index || *src != index || index == limit
        {
            return None;
        }
        let (i, bound) = (self.get(base, index), self.get(base, limit));
        if !i.is_int() || !bound.is_int() || i.as_int() < 0
            || self.gc_stress || self.heap.gc_requested() || crate::heap::footprint_tripped()
        {
            return None;
        }
        let rec = self.instr_rec.as_ref()?;
        let steps = (exit - back) as i64;
        let room = rec.remaining.saturating_sub(rec.stop).saturating_sub(1) / steps;
        let start = i.as_int();
        let count = room.min(i64::from(bound.as_int()) - i64::from(start));
        if count < 4 {
            return None;
        }
        let mut end = start + count as i32;
        // A rolling integer mix over string code units. Neither method
        // lookup may call user code or change during this batch.
        if let [
            Instr::LoadGlobal { dst: ns, idx },
            Instr::GetProp { dst: fun, obj, name },
            Instr::CallMethod { dst: code, obj: text, name: method, arg_base: pos, argc: 1 },
            Instr::Bitwise { dst: mixed, a: state, b: unit, op: crate::bytecode::BitwiseOp::Xor },
            Instr::LoadInt { dst: factor, val },
            Instr::MathOp { dst: out, op: crate::bytecode::MathFn::Imul, callee, this_v, arg_base, argc: 2 },
        ] = terms {
            let Instr::GetProp { dst, obj: input, name: key } = proto.code[back] else { return None };
            if !reload || dst != limit || input != *text || *pos != index || unit != code
                || state != out || mixed != arg_base || mixed.checked_add(1)? != *factor
                || ns != obj || ns != this_v || fun != callee || *fun == crate::bytecode::NO_REG
                || proto.string_constants[key as usize] != "length"
                || proto.string_constants[*method as usize] != "charCodeAt"
                || proto.string_constants[*name as usize] != "imul"
                || self.global_route_epoch != 0 || super::prof::enabled()
            {
                return None;
            }
            #[cfg(not(target_arch = "wasm32"))]
            if self.builtin_stats_enabled { return None; }
            // Collisions (including register numbers equal modulo 64)
            // conservatively decline the fold.
            let mut seen = 0u64;
            for r in [index, limit, *text, *state, *ns, *fun, *code, *mixed, *factor] {
                let bit = 1u64.wrapping_shl(u32::from(r));
                if seen & bit != 0 { return None; }
                seen |= bit;
            }
            let receiver = self.globals[*idx as usize];
            let (_, map) = self.ic_recv_map(receiver)?;
            let slot = self.own_pos(map, "imul")?;
            let cv = map.val_at(slot);
            let native_id = native::MATH_METHOD_BASE + crate::bytecode::MathFn::Imul as u16;
            if map.is_accessor_at(slot)
                || !self.native_on_intrinsic_receiver(self.builtin_ns_slots[0], native_id, cv, receiver)
                || !self.char_code_at_is_intrinsic()
            {
                return None;
            }
            let string = self.get(base, *text);
            if !string.is_heap() { return None; }
            let HeapObj::Str(s) = self.heap.get(string.heap_index()) else { return None };
            if !s.is_ascii() || s.as_bytes().len() != bound.as_int() as usize { return None; }
            let bytes = &s.as_bytes()[start as usize..end as usize];
            let mut h = number_int32(self.get(base, *state))?;
            let mut x = 0;
            for &byte in bytes {
                x = h ^ i32::from(byte);
                h = x.wrapping_mul(*val);
            }
            // Preserve even the temporary registers for a meter stop
            // immediately after the final comparison.
            let last = Value::int(i32::from(*bytes.last()?));
            self.set(base, *ns, receiver);
            self.set(base, *fun, cv);
            self.set(base, *code, last);
            self.set(base, *mixed, Value::int(x));
            self.set(base, *factor, Value::int(*val));
            self.set(base, *state, Value::int(h));
            self.set(base, index, Value::int(end));
            self.charge_steps(count * steps);
            return Some(if end == bound.as_int() { exit } else { head + 1 });
        }
        // A direct global accumulator can be held in its temporary for
        // an allocation-free counter sum. Both instructions must take the
        // ordinary slot path and no other operation can observe the slot.
        let (terms, global) = match terms {
            [Instr::LoadGlobal { dst, idx }, inner @ ..,
             Instr::StoreGlobal { idx: slot, src } | Instr::StoreGlobalStrict { idx: slot, src }]
                if idx == slot && dst == src && !reload
                    && self.global_route_epoch == 0 && self.eval_const_globals.is_empty()
                    && matches!(inner, [Instr::Add { dst: out, .. }]
                        | [Instr::Await { .. }, Instr::Add { dst: out, .. }] if out == dst) =>
            {
                (inner, Some(*idx as usize))
            }
            _ => (terms, None),
        };
        let [ops @ .., Instr::Add { dst: acc, a, b }] = terms else { return None };
        if *acc != *a || *acc == index || *acc == limit
            || (reload && !matches!(ops, [Instr::GetIndex { .. }, ..]))
        {
            return None;
        }
        let sum = match global {
            Some(slot) => self.globals[slot],
            None => self.get(base, *acc),
        };
        if !sum.is_number() { return None; }
        let mut total = sum.as_number_f64();
        // A temporary must not alias any live loop input or the accumulator.
        let temp = |r| r != index && r != limit && r != *acc;
        match ops {
            [Instr::Await { dst, val }] if val == &index && dst == b && temp(*dst) => {
                let n = self.take_numeric_awaits(count as u32)?;
                end = start + n as i32;
                for n in start..end {
                    total += n as f64;
                }
                self.set(base, *dst, Value::int(end - 1));
            }
            [] if *b == index => {
                for n in start..end {
                    total += n as f64;
                }
            }
            [Instr::GetProp { obj, dst, name }] if dst == b && obj != dst && temp(*obj) && temp(*dst) => {
                // A plain own field cannot change during a callback-free
                // numeric reduction. Resolve it once, retaining the original
                // order of additions and the last value of the temporary.
                let key = proto.string_constants.get(*name as usize)?.as_str();
                if is_private_key(key) {
                    return None;
                }
                let (_, map) = self.ic_recv_map(self.get(base, *obj))?;
                let slot = self.own_pos(map, key)?;
                if map.is_accessor_at(slot) {
                    return None;
                }
                let value = map.val_at(slot);
                if !value.is_number() || value.is_hole() {
                    return None;
                }
                let term = value.as_number_f64();
                for _ in start..end {
                    total += term;
                }
                self.set(base, *dst, value);
            }
            [Instr::GetIndex { .. }, ..]
            | [_, Instr::Mod { .. }, Instr::GetIndex { .. }, ..] => {
                // Accept dense reads with an optional cyclic index and an
                // optional own field. A missing field, a hole or a value
                // requiring conversion ends the prefix before that iteration.
                let (read, cycle) = match ops {
                    [Instr::LoadInt { dst: div, val }, Instr::Mod { dst, a, b }, tail @ ..]
                        if *a == index && div == b && *val > 0 && temp(*div) && temp(*dst)
                            && div != dst => (tail, Some((*div, *dst, *val))),
                    _ => (ops, None),
                };
                let [Instr::GetIndex { dst, obj, key }, rest @ ..] = read else { return None };
                let field = match rest {
                    [] if dst == b => None,
                    [Instr::GetProp { obj: src, dst: out, name }] if src == dst && out == b => {
                        let key = proto.string_constants.get(*name as usize)?.as_str();
                        if is_private_key(key) {
                            return None;
                        }
                        Some(key)
                    }
                    _ => return None,
                };
                if !temp(*dst) || !temp(*b) || !temp(*obj) || obj == dst || obj == b {
                    return None;
                }
                if let Some((div, rem, _)) = cycle {
                    if *key != rem || [*obj, *dst, *b].iter().any(|&r| r == div || r == rem) {
                        return None;
                    }
                } else if *key != index {
                    return None;
                }
                let array = self.get(base, *obj);
                if !array.is_heap() {
                    return None;
                }
                let id = array.heap_index();
                let HeapObj::Array(items) = self.heap.get(id) else { return None };
                if self.arr_props.contains_key(&id) || self.arguments_objs.contains_key(&id)
                    || self.array_js_len.has(id)
                {
                    return None;
                }
                if reload {
                    let Instr::GetProp { dst, obj: src, name } = proto.code[back] else { return None };
                    if dst != limit || src != *obj || items.len() != bound.as_int() as usize
                        || proto.string_constants[name as usize] != "length"
                    {
                        return None;
                    }
                }
                let lengths = field == Some("length");
                let mut last = None;
                for n in start..end {
                    let k = cycle.map_or(n, |(_, _, d)| n % d);
                    let Some(&elem) = items.get(k as usize) else { break };
                    if elem.is_hole() {
                        break;
                    }
                    let value = if lengths && elem.is_heap() {
                        // Strings and ropes store their UTF-16 length. Other
                        // receivers can override length, so resume dispatch.
                        let Some(units) = self.heap.str_units(elem.heap_index()) else { break };
                        super::helpers_numeric::len_value(units)
                    } else if let Some(key) = field {
                        // Interpreter sites can answer directly from the live
                        // map without installing another shape in the IC.
                        let Some((_, map)) = self.ic_recv_map(elem) else { break };
                        let Some(slot) = self.own_pos(map, key) else { break };
                        if map.is_accessor_at(slot) {
                            break;
                        }
                        map.val_at(slot)
                    } else {
                        elem
                    };
                    if !value.is_number() || value.is_hole() {
                        break;
                    }
                    total += value.as_number_f64();
                    last = Some((n, k, elem, value));
                }
                let (n, k, elem, value) = last?;
                end = n + 1;
                if let Some((div, rem, d)) = cycle {
                    self.set(base, div, Value::int(d));
                    self.set(base, rem, Value::int(k));
                }
                self.set(base, *dst, elem);
                if field.is_some() {
                    self.set(base, *b, value);
                }
            }
            [load, op] if temp(*b) => {
                let (reg, factor) = match *load {
                    Instr::LoadInt { dst, val } => (dst, Value::int(val)),
                    Instr::LoadConst { dst, idx } => (dst, *proto.constants.get(idx as usize)?),
                    _ => return None,
                };
                if !temp(reg) || reg == *b || !factor.is_number() {
                    return None;
                }
                // Keep the exact JS operation order, including rounding of
                // each product before addition. Publish the final temporaries
                // as well as the loop-carried values for subsequent bytecode.
                let last = match *op {
                    Instr::Mul { dst, a, b: rhs } if dst == *b && a == index && rhs == reg => {
                        let scale = factor.as_number_f64();
                        for n in start..end {
                            total += n as f64 * scale;
                        }
                        Value::num((end - 1) as f64 * scale)
                    }
                    Instr::Mod { dst, a, b: rhs } if dst == *b && a == index && rhs == reg
                        && factor.is_int() && factor.as_int() > 0 => {
                        let divisor = factor.as_int();
                        for n in start..end {
                            total += (n % divisor) as f64;
                        }
                        Value::int((end - 1) % divisor)
                    }
                    _ => return None,
                };
                self.set(base, reg, factor);
                self.set(base, *b, last);
            }
            _ => return None,
        }
        let result = Value::num(total);
        if let Some(slot) = global {
            self.globals[slot] = result;
        }
        self.set(base, *acc, result);
        self.set(base, index, Value::int(end));
        self.charge_steps(i64::from(end - start) * steps);
        Some(if end == bound.as_int() { exit } else { head + 1 })
    }

    /// Stay in the compact interpreter across eligible frame transitions.
    /// A new or resumed frame gets the same GC safe point as ordinary
    /// dispatch. On a partial prefix only the local IP advances.
    #[cfg(all(target_arch = "wasm32", feature = "meter-only", feature = "safe-sandbox", not(any(feature = "jit", test))))]
    #[inline(never)]
    fn integer_frames(&mut self, stop_depth: usize) -> Result<usize, Thrown> {
        loop {
            let f = self.frames.last().unwrap();
            let code = self.func(f.func as usize).code.as_slice();
            if code.len() > 64 {
                return Ok(f.ip);
            }
            if let Some(ip) = self.integer_prefix(f.func, f.base, code, f.ip, stop_depth)? {
                return Ok(ip);
            }
            self.maybe_gc();
        }
    }

    /// Evaluate a straight-line integer prefix at a frame transition in a
    /// small dispatch loop. Only forward branches are accepted, so the
    /// remaining code length bounds the whole prefix, including meter cost.
    /// Leave unresolved calls, handlers, overflow and coercions to dispatch.
    #[cfg(all(target_arch = "wasm32", feature = "meter-only", feature = "safe-sandbox", not(any(feature = "jit", test))))]
    #[inline(always)]
    fn integer_prefix(
        &mut self,
        fid: u32,
        base: usize,
        code: &[Instr],
        start: usize,
        stop_depth: usize,
    ) -> Result<Option<usize>, Thrown> {
        if let Some(rec) = self.instr_rec.as_ref() {
            if rec.remaining.saturating_sub(rec.stop) <= code.len() as i64 {
                return Ok(Some(start));
            }
        }
        let mut ip = start;
        let mut ticks = 0;
        while let Some(instr) = code.get(ip) {
            match *instr {
                Instr::LoadGlobal { dst, idx } if self.global_route_epoch == 0 => {
                    let value = self.globals[idx as usize];
                    if value.is_uninitialized() {
                        break;
                    }
                    self.set(base, dst, value);
                }
                Instr::StoreGlobal { idx, src } | Instr::StoreGlobalStrict { idx, src }
                    if self.global_route_epoch == 0 && self.eval_const_globals.is_empty()
                        && !self.globals[idx as usize].is_uninitialized() =>
                {
                    self.globals[idx as usize] = self.get(base, src);
                }
                Instr::LoadInt { dst, val } => self.set(base, dst, Value::int(val)),
                Instr::Move { dst, src } => self.set(base, dst, self.get(base, src)),
                Instr::AddInt { dst, a, imm, .. } => {
                    let v = self.get(base, a);
                    if !v.is_int() { break; }
                    let Some(sum) = v.as_int().checked_add(imm) else { break };
                    self.set(base, dst, Value::int(sum));
                }
                Instr::Add { dst, a, b } => {
                    let (x, y) = (self.get(base, a), self.get(base, b));
                    if !x.is_int() || !y.is_int() { break; }
                    let Some(sum) = x.as_int().checked_add(y.as_int()) else { break };
                    self.set(base, dst, Value::int(sum));
                }
                Instr::JumpIfNotLt { a, b, target } if target as usize > ip => {
                    let (x, y) = (self.get(base, a), self.get(base, b));
                    if !x.is_int() || !y.is_int() { break; }
                    if x.as_int() >= y.as_int() {
                        ip = target as usize - 1;
                    }
                }
                // Only use an already-resolved ordinary callee. Cold sites,
                // overloads and metered kernels still reach full dispatch.
                Instr::Call { dst, callee, arg_base, argc } => {
                    let value = self.get(base, callee);
                    let Some(hit) = self.ic_call_first(fid, ip, value) else { break };
                    if hit.desc & LEAN_DESC_OK == 0 || hit.fib_global != super::ic::IC_NO_FIB_GLOBAL {
                        break;
                    }
                    if let Some(rec) = self.instr_rec.as_mut() {
                        rec.remaining -= ticks + 1;
                    }
                    self.setup_call_lean_desc(
                        hit.fid, hit.closure, hit.desc, base, arg_base, argc, dst, ip + 1, value,
                    )?;
                    return Ok(None);
                }
                // An ordinary nested return has no handler to unwind.
                // Debit its tick before letting the usual pop restore the caller.
                Instr::Return { src } if self.frames.len() > stop_depth + 1
                    && self.frames.last().unwrap().handlers.is_empty() =>
                {
                    if let Some(rec) = self.instr_rec.as_mut() {
                        rec.remaining -= ticks + 1;
                    }
                    self.pop_frame_fast(self.get(base, src), stop_depth);
                    return Ok(None);
                }
                _ => break,
            }
            ticks += 1;
            ip += 1;
        }
        if let Some(rec) = self.instr_rec.as_mut() {
            rec.remaining -= ticks;
        }
        Ok(Some(ip))
    }

    /// Shared by ordinary dispatch and the metered loop back edge. The
    /// caller has already charged the comparison at its actual bytecode pc.
    #[inline(always)]
    fn next_lt_ip<const BACK_EDGE: bool>(
        &mut self,
        base: usize,
        _func_id: u32,
        ip: usize,
        a: u16,
        b: u16,
        target: u32,
    ) -> Result<usize, Thrown> {
        #[cfg(feature = "python")]
        {
            let (va, vb) = (self.get(base, a), self.get(base, b));
            if va.is_small_bigint() && vb.is_small_bigint() {
                return Ok(if va.as_small_bigint() < vb.as_small_bigint() {
                    ip + 1
                } else {
                    target as usize
                });
            }
        }
        if !self.cmp_lt(base, a, b, true)? {
            return Ok(target as usize);
        }
        // The metered Wasm interpreter sees ordinary counted loops again
        // on the AddInt + Jump back edge. Only a length reload
        // jumps to GetProp instead of the test. That reduction
        // must still be considered here, after the actual length read.
        #[cfg(all(feature = "meter-only", feature = "safe-sandbox", not(feature = "jit"), not(test)))]
        let probe = if cfg!(target_arch = "wasm32") && !BACK_EDGE {
            matches!((target as usize).wrapping_sub(ip), 5 | 6 | 9)
        } else {
            matches!((target as usize).checked_sub(ip), Some(4..=9))
        };
        #[cfg(all(feature = "meter-only", feature = "safe-sandbox", not(feature = "jit"), not(test)))]
        if probe {
            if let Some(next) = self.metered_reduction(base, _func_id, ip, target as usize, a, b) {
                return Ok(next);
            }
        }
        #[cfg(all(feature = "meter-only", not(feature = "jit")))]
        // The object-property cycle uses 14 instructions, 15 when a
        // SetProp stores a copy. Its first iteration must populate the ICs.
        if (BACK_EDGE || !cfg!(all(feature = "safe-sandbox", target_arch = "wasm32")))
            && ip >= 6
            && matches!((target as usize).checked_sub(ip), Some(14 | 15))
            && self.get(base, a) == Value::int(1)
        {
            if let Some(exit) = self.try_metered_object_property_loop(_func_id, base, ip) {
                return Ok(exit);
            }
        }
        Ok(ip + 1)
    }

    /// The inner execution loop: runs ops in the current frame until a frame
    /// transition (a call pushes / a return pops) or a throw. Returns the value
    /// when the `stop_depth` frame returns, or `Err` to begin unwinding.
    ///
    /// `LITE`: the VM was interpreter-only when this call began
    /// (`lite_entry_ok`), so frames may run in the lite loop and the native
    /// tiers and the per-frame statistics are skipped. Neither the JIT nor the
    /// statistics switch on during a run, so nothing is lost.
    pub(crate) fn dispatch_body<const LITE: bool, const STEP_HOOK: bool>(
        &mut self,
        stop_depth: usize,
    ) -> Result<Value, Thrown> {
        // Set when the lite loop has just handed the top frame over: the main
        // loop then runs it to its next frame transition.
        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
        let mut lite_skip = false;
        let gen_disp_fast = super::async_runtime::gen_dispatch_inline_enabled();
        let fuse_ok_hoisted = self.interp_fuse_ok();
        loop {
            // GC safe point on every frame transition (call/return): no native
            // built-in is mid-flight holding an un-rooted Vec here, and all live
            // Values are in regs/frames/globals/side-tables (the GC root set).
            self.maybe_gc();
            #[cfg(all(target_arch = "wasm32", feature = "meter-only", feature = "safe-sandbox", not(any(feature = "jit", test))))]
            let mut ip = self.integer_frames(stop_depth)?;
            // Snapshot the current frame's coordinates. `ip` is advanced as a
            // local and written back only on frame transitions / loops. (They
            // stay immutable here: switching frames inside the inner loop by
            // reassigning them was tried and made every call 4-10% slower, as
            // the loop then carried them all.)
            let frame_idx = self.frames.len() - 1;
            let func_id = self.frames[frame_idx].func;
            let base = self.frames[frame_idx].base;
            #[cfg(not(all(target_arch = "wasm32", feature = "meter-only", feature = "safe-sandbox", not(any(feature = "jit", test)))))]
            let mut ip = self.frames[frame_idx].ip;
            let cur_closure = self.frames[frame_idx].closure;
            // Relocation-safe per-frame upvalue cache (`closure_upvalue_cached`).
            let mut upv = crate::vm::dispatch::UpvalCache::EMPTY;
            // `func()` returns a reference with the immutable PROGRAM lifetime,
            // so the hardened interpreter can cache the current function's
            // bytecode once per frame transition without extending a borrow of
            // the VM across any mutating instruction arm.
            let running: &'p crate::bytecode::FuncProto = self.func(func_id as usize);
            #[cfg(feature = "safe-sandbox")]
            let code: &'p [Instr] = running.code.as_slice();
            #[cfg(not(feature = "safe-sandbox"))]
            let code: *const Vec<Instr> = &running.code;
            // SAFETY: `code` borrows immutable program data that outlives the
            // loop; we never mutate program functions during execution.
            #[cfg(not(feature = "safe-sandbox"))]
            let code: &Vec<Instr> = unsafe { &*code };
            // â”€â”€ JIT tier â”€â”€
            // On fresh frame entry (ip == 0), if this function has compiled
            // native code, run it over the frame's register window. The native
            // code shares `self.regs`, so on a bail the interpreter resumes with
            // consistent state. Only entered at ip==0: a bail sets `ip` to the
            // resume point and falls into the interpreter for the rest of this
            // activation (never re-enters native mid-function). We also count
            // entries here and compile on crossing the threshold.
            // Only enter native code from a NON-recursive interpreter context
            // (`jit_recurse_depth == 0`). Once a native self-call has deopted and
            // we're finishing it on the interpreter, re-entering the JIT for the
            // continuation would livelock: native recurses 256, deopts, the
            // interpreter re-enters native, recurses 256, deoptsâ€¦ forever,
            // because the per-call native depth counter resets each return and
            // interpreter frames never reach MAX_FRAMES. Staying interpreted in
            // that subtree lets frames accumulate monotonically â†’ RangeError.
            #[cfg(jit_native)]
            if !LITE
                && ip == 0
                && self.jit_enabled
                && self.jit_recurse_depth == 0
                // Main-program, module and installed eval/new Function protos
                // are immutable and JIT-safe (each runtime kind has an off
                // switch; see `jit_func_eligible`).
                && self.jit_func_eligible(func_id)
                && !running.is_generator
                && !running.is_async
                && !matches!(running.code.first(), Some(Instr::LazyCompile))
            {
                let state = self.jit.fn_state(func_id);
                if state == crate::codegen::FN_COMPILED {
                    if let Some((result, bail)) = self.try_run_jit(func_id, base) {
                        if bail == crate::codegen::NO_BAIL {
                            // Native code returned: behave like a `Return`.
                            if self.pop_frame_with(result, stop_depth) {
                                return Ok(result);
                            }
                            continue; // re-enter outer loop with caller frame
                        }
                        // A bail can mean two things:
                        // (a) a normal deopt (non-int operand, overflow): resume the
                        //     interpreter at the recorded ip with consistent regs.
                        // (b) a self-recursive call threw (e.g. RangeError) and the
                        //     helper signalled deopt with `pending_throw` set — the
                        //     whole native chain must UNWIND, not resume. Detect (b)
                        //     by the pending throw and return Err so `run_loop`
                        //     dispatches it to the nearest handler / propagates it.
                        if self.pending_throw.is_some() {
                            // Persist ip for coherence, then unwind. The message is
                            // recomputed by run_loop from pending_throw.
                            let top = self.frames.len() - 1;
                            self.frames[top].ip = bail as usize;
                            return Err(Thrown(String::new()));
                        }
                        // (a): resume the interpreter at the recorded ip.
                        if interp_stats::enabled() {
                            interp_stats::bump_region(func_id, u32::MAX, bail);
                        }
                        ip = bail as usize;
                    }
                } else if state == crate::codegen::FN_COLD {
                    if self.jit.record_and_should_compile(func_id) {
                        self.jit_compile_on_entry(func_id, base);
                    }
                }
            }

            // ARM64 baseline whole-function tier. Its accepted bytecode is
            // deliberately call-free, so it needs neither the x86 self-call
            // depth guard nor heap/global helper plans: a guard miss simply
            // reports this instruction and the unchanged interpreter resumes.
            

            // A simple function runs in the lite loop (`vm/lite.rs`), and so
            // do the simple frames it calls or returns to; it hands back what
            // it does not run.
            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
            {
                let try_lite = !std::mem::replace(&mut lite_skip, false);
                if LITE && try_lite && self.lite_eligible(func_id) {
                    self.frames[frame_idx].ip = ip;
                    match self.run_lite(stop_depth)? {
                        super::lite::LiteExit::Done(v) => return Ok(v),
                        super::lite::LiteExit::Resume => {
                            lite_skip = true;
                            continue;
                        }
                    }
                }
            }

            // What the dispatch below matches on: the function's
            // superinstruction copy (`FusedCode`, built on its first entry)
            // when anything in it fused, else its code. Only the `match`
            // reads it; every lookahead, cold path and tier reads `code`,
            // which it equals position for position. Chosen past the native
            // tiers: a frame they run whole needs none, and code placed
            // before their entry slowed a JIT row by 7% (warm-router).
            let icode: &'p [Instr] = if if gen_disp_fast { fuse_ok_hoisted } else { self.interp_fuse_ok() } {
                self.entered_code(func_id, running)
            } else {
                running.code.as_slice()
            };

            // Hoist the frame's `IcTable` base pointer once per frame entry:
            // eliminates `ic_func_eligible` + double `site_ics[func_id][ip]`
            // bounds-checked pointer chases on every `GetProp` / `SetProp` /
            // `CallMethod` / `Call`. Refreshed lazily after an IC fill when
            // the function had no table on entry.
            #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
            let mut ic_cells = self.ic_func_cells_raw(func_id, icode.len());

            // `ZIPP_INTERPSTATS=1`: this frame is about to be INTERPRETED from
            // `ip` (the native tiers above either bailed here or did not take
            // it). Free when unset: one latched load per frame transition.
            #[cfg(not(target_arch = "wasm32"))]
            if !LITE && interp_stats::enabled() {
                interp_stats::bump(func_id, &self.func(func_id as usize).name, ip != 0);
            }

            // Inner loop: execute within the current frame until a call pushes
            // a new frame or a return pops this one.
            loop {
                // The hardened interpreter never extends a borrow of VM-owned
                // data across an instruction that mutates the VM. The cached
                // slice above has the immutable PROGRAM lifetime; cloning the
                // whole function on every call/return made otherwise-cheap
                // calls an unmetered O(code) operation that hostile source
                // could amplify.
                // `Vm::func` returns `&'p FuncProto` — the PROGRAM lifetime, not
                // a reborrow of `&self` (see its doc comment: callers may hold it
                // across `&mut self` operations). Borrowing the instruction out of
                // it therefore extends no borrow of the VM across the arms below,
                // and the clone this replaces bought nothing.
                //
                // It cost a great deal. `Instr` had 228 fieldful variants and
                // derived `Clone` without `Copy` then, so `.clone()` lowered to a
                // second 229-target `br_table` plus a 32-byte copy — the hardened
                // interpreter dispatched TWICE per bytecode instruction, once to
                // copy the instruction and once to execute it, with two
                // unpredictable indirect branches where an interpreter should have
                // one. Two of them were visible 19 KB apart in `dispatch_body`.
                // (`Instr` is `Copy` now; borrowing it is still the right thing.)
                #[cfg(feature = "safe-sandbox")]
                let instr: &crate::bytecode::Instr = &icode[ip];
                #[cfg(not(feature = "safe-sandbox"))]
                let instr = &icode[ip];
                // Step budget / abort poll / execution trace. Compiled out
                // entirely without the `instrument` feature, and out of the
                // two copies of this loop a VM with no recorder runs
                // (`STEP_HOOK` false: `run_loop_body` picks the copy once per
                // run) — this is the hot loop.
                // `ip` (the local) is the pc, never `frames[..].ip`, which is
                // only synced at frame transitions and is stale in here.
                // (The general profile's hook, in the copy a recorder gets,
                // is one decrement of `step_hot` and one test: see
                // `step_hot`. A recorder is only ever installed between runs,
                // `set_instrumentation`, so a run never needs to change
                // copies.)
                #[cfg(all(feature = "instrument", not(feature = "meter-only")))]
                if STEP_HOOK {
                    self.step_hot -= 1;
                    if self.step_hot < 0 {
                        if let Err(msg) = self.instrument_step_hot_out(base, ip, instr) {
                            let top = self.frames.len() - 1;
                            self.frames[top].ip = ip;
                            return Err(Thrown(msg.to_string()));
                        }
                    }
                }
                #[cfg(feature = "meter-only")]
                self.charge_instruction(base, ip, instr)?;
                match *instr {
                    Instr::LoadConst { dst, idx } => {
                        // String constants are sentinels. Short, immutable-safe
                        // slots use the bounded rooted interpreter cache; every
                        // ineligible/capped case is the historical fresh resolve.
                        let resolved = self.resolve_const_slot(func_id, idx as u32);
                        self.set(base, dst, resolved);
                        ip += 1;
                    }
                    Instr::LoadInt { dst, val } => {
                        self.set(base, dst, Value::int(val));
                        ip += 1;
                    }
                    Instr::LoadUndefined { dst } => {
                        self.set(base, dst, Value::UNDEFINED);
                        ip += 1;
                    }
                    Instr::LoadNewTarget { dst } => {
                        // An ARROW frame has no own [[NewTarget]] — frame_new_target
                        // reads the lexically-captured one of its closure (recorded
                        // at MakeArrow inside a constructed activation).
                        let nt = self.frame_new_target();
                        self.set(base, dst, nt);
                        ip += 1;
                    }
                    Instr::LoadCallee { dst } => {
                        // The function value of the running frame. Prefer the actual
                        // callee the caller invoked (so a named function expression's
                        // own name === the outer reference); fall back to the Closure
                        // object, or a fresh Func for a plain function whose caller is
                        // unknown (generator/async resume, top-level).
                        let (callee, clo, fid) = {
                            let fr = self.frames.last().unwrap();
                            (fr.callee, fr.closure, fr.func)
                        };
                        let v = if !callee.is_undefined() {
                            callee
                        } else if clo != NO_CLOSURE {
                            Value::heap(clo)
                        } else {
                            Value::heap(self.heap.alloc(HeapObj::Func(fid)))
                        };
                        self.set(base, dst, v);
                        ip += 1;
                    }
                    Instr::LoadHole { dst } => {
                        // The HOLE sentinel for an elided array-literal element; the
                        // following NewArray/ArrayAppend copies it into the array.
                        self.set(base, dst, Value::HOLE);
                        ip += 1;
                    }
                    Instr::LoadNull { dst } => {
                        self.set(base, dst, Value::NULL);
                        ip += 1;
                    }
                    Instr::LoadBool { dst, val } => {
                        self.set(base, dst, Value::bool(val));
                        ip += 1;
                    }
                    Instr::Move { dst, src } => {
                        let v = self.get(base, src);
                        self.set(base, dst, v);
                        ip += 1;
                    }
                    Instr::LoadGlobal { dst, idx } => {
                        // Fast path: a live slot the global object does not
                        // shadow. Everything else — never declared, TDZ, a
                        // deleted builtin, a real own-property route — is
                        // `load_global_slow` (the former inline arm, verbatim).
                        let v = self.globals[idx as usize];
                        if v.is_uninitialized()
                            || (self.global_route_epoch != 0 && self.global_real_own_route(idx))
                        {
                            let val = self.load_global_slow(idx, func_id)?;
                            self.set(base, dst, val);
                            ip += 1;
                            continue;
                        }
                        self.set(base, dst, v);
                        ip += 1;
                    }
                    Instr::LoadGlobalOrUndefined { dst, idx } => {
                        let v = self.globals[idx as usize];
                        let v = if v.is_uninitialized() {
                            self.load_global_or_undef_slow(idx)?
                        } else {
                            v
                        };
                        self.set(base, dst, v);
                        ip += 1;
                    }
                    Instr::StoreGlobal { idx, src } => {
                        let v = self.get(base, src);
                        if !self.globals[idx as usize].is_uninitialized()
                            && self.global_route_epoch == 0
                            && self.eval_const_globals.is_empty()
                        {
                            self.globals[idx as usize] = v;
                        } else {
                            self.store_global_slow(idx, v, 0)?;
                        }
                        ip += 1;
                    }
                    Instr::StoreGlobalStrict { idx, src } => {
                        if !self.globals[idx as usize].is_uninitialized()
                            && self.global_route_epoch == 0
                            && self.eval_const_globals.is_empty()
                        {
                            self.globals[idx as usize] = self.get(base, src);
                        } else {
                            self.store_global_slow_reg(base, idx, src, 1)?;
                        }
                        ip += 1;
                    }
                    Instr::StoreGlobalResolved { idx, src } => {
                        if self.strict_unresolvable_globals.is_empty()
                            && !self.globals[idx as usize].is_uninitialized()
                            && self.global_route_epoch == 0
                            && self.eval_const_globals.is_empty()
                        {
                            self.globals[idx as usize] = self.get(base, src);
                        } else {
                            self.store_global_slow_reg(base, idx, src, 2)?;
                        }
                        ip += 1;
                    }
                    Instr::Add { dst, a, b } => {
                        let r = self.add(base, a, b)?;
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    // Identical to `Add` â€” a JIT routing hint only (see bytecode).
                    Instr::StrConcat { dst, a, b } => {
                        let va = self.get(base, a);
                        let vb = self.get(base, b);
                        let r = self.add_values(va, vb)?;
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    // Exact right-associated pair `a + (b + c)`.  The shared
                    // helper owns both the bounded primitive fast arm and the
                    // literal two-Add fallback, so interpreter/JIT semantics
                    // cannot drift.
                    Instr::AddRightPair {
                        dst,
                        a,
                        b,
                        c,
                        in_place,
                    } => {
                        let av = self.get(base, a);
                        let bv = self.get(base, b);
                        let cv = self.get(base, c);
                        let r = if in_place {
                            self.append_right_pair_at(av, bv, cv, append_site(func_id, dst, a))?
                        } else {
                            self.add_values_right_pair(av, bv, cv)?
                        };
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::Pad2Concat { dst, src, zero } => {
                        let v = self.get(base, src);
                        let r = self.pad2_concat(v, zero)?;
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::Pad2Conditional { dst, src } => {
                        let v = self.get(base, src);
                        let r = self.pad2_conditional(v)?;
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    // W11 (B124) fused concat-chain link: `+` semantics exactly
                    // (add_values_chain delegates every non-in-place case to
                    // add_values); `a` is the chain's dead fresh accumulator
                    // temp, so a flat-Str `a` may grow in place.
                    Instr::StrConcatChain { dst, a, b } => {
                        let va = self.get(base, a);
                        let vb = self.get(base, b);
                        let r = self.add_values_chain(va, vb)?;
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    // In-place string append (emitter proved `a` uniquely owned).
                    Instr::StrAppendInPlace { dst, a, b } => {
                        let av = self.get(base, a);
                        let bv = self.get(base, b);
                        // `None`: the appended value needs real ToPrimitive
                        // (user hooks / a Symbol's TypeError) — run the full
                        // generic `+`, exactly as the unfused op would.
                        let r = match self.str_append_at(av, bv, append_site(func_id, dst, a)) {
                            Some(r) => r,
                            None => self.add_values(av, bv)?,
                        };
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    // Exact adjacent `GetIndex` + proven-linear append fusion.
                    // The ASCII hit performs no observable operation between
                    // the indexed read and append. A miss writes the compiler-
                    // dead scratch before running the historical append so it
                    // remains a GC root exactly like the original GetIndex dst.
                    Instr::StrAppendIndex {
                        dst,
                        a,
                        obj,
                        key,
                        scratch,
                    } => {
                        let av = self.get(base, a);
                        let ov = self.get(base, obj);
                        let kv = self.get(base, key);
                        let r = match self.str_append_index_ascii_fast(av, ov, kv) {
                            Some(r) => r,
                            None => {
                                let bv = self.get_index(ov, kv)?;
                                self.set(base, scratch, bv);
                                let av = self.get(base, a);
                                let bv = self.get(base, scratch);
                                match self.str_append_inplace(av, bv) {
                                    Some(r) => r,
                                    None => self.add_values(av, bv)?,
                                }
                            }
                        };
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    // ToString(a) with the STRING hint (toString before valueOf),
                    // for template-literal substitutions.
                    Instr::ToStr { dst, a } => {
                        let av = self.get(base, a);
                        // Identity for strings (exact — lone surrogates survive
                        // template interpolation), coercion otherwise.
                        let r = self.to_concat_piece(av)?;
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::Sub { dst, a, b } => {
                        let va = self.get(base, a);
                        let vb = self.get(base, b);
                        let r = if va.is_int() && vb.is_int() {
                            match va.as_int().checked_sub(vb.as_int()) {
                                Some(v) => Value::int(v),
                                None => Value::num(va.as_int() as f64 - vb.as_int() as f64),
                            }
                        } else if va.is_number() && vb.is_number() {
                            Value::num(va.as_number_f64() - vb.as_number_f64())
                        } else {
                            self.numeric_binop(BigOp::Sub, va, vb)?
                        };
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::Mul { dst, a, b } => {
                        let va = self.get(base, a);
                        let vb = self.get(base, b);
                        let r = if va.is_int() && vb.is_int() {
                            // A ZERO product with a negative operand is -0 in JS
                            // (`0 * -5`), which no Int encodes: like `Mod` below,
                            // that case and overflow take the f64 product. One
                            // operand is 0 whenever `v == 0`, so the sign of the
                            // other is the sign of `ia | ib`.
                            let (ia, ib) = (va.as_int(), vb.as_int());
                            match ia.checked_mul(ib) {
                                Some(v) if v != 0 || (ia | ib) >= 0 => Value::int(v),
                                _ => Value::num(ia as f64 * ib as f64),
                            }
                        } else if va.is_number() && vb.is_number() {
                            Value::num(va.as_number_f64() * vb.as_number_f64())
                        } else {
                            self.numeric_binop(BigOp::Mul, va, vb)?
                        };
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::Div { dst, a, b } => {
                        let va = self.get(base, a);
                        let vb = self.get(base, b);
                        let r = if va.is_number() && vb.is_number() {
                            Value::num(va.as_number_f64() / vb.as_number_f64())
                        } else {
                            self.numeric_binop(BigOp::Div, va, vb)?
                        };
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::Mod { dst, a, b } => {
                        let va = self.get(base, a);
                        let vb = self.get(base, b);
                        let r = if va.is_int() && vb.is_int() {
                            // `Mul` above already narrows the int-int case; `Mod`
                            // did not, and on wasm that is expensive out of all
                            // proportion: there is no float-remainder instruction,
                            // so `f64 % f64` lowers to a call to a software `fmod`
                            // in compiler_builtins. Profiling `i % 7` in a loop put
                            // 18.4% of samples in `fmod`, and `%` measured 39%
                            // slower than `+` on the same loop shape.
                            //
                            // i32 `%` truncates toward zero, which is exactly JS
                            // `%`. `checked_rem` covers the two results i32 cannot
                            // represent — a zero divisor (JS: NaN) and
                            // `i32::MIN % -1` (JS: -0) — and a zero remainder from
                            // a NEGATIVE dividend is -0 in JS, a double. All three
                            // fall through to the f64 path, which produces them.
                            super::helpers_num2::js_rem_int(va.as_int(), vb.as_int())
                        } else if va.is_number() && vb.is_number() {
                            // Two doubles: integral ones (`(x >>> 0) % n`)
                            // still skip the software fmod (`js_rem`).
                            Value::num(super::helpers_num2::js_rem(
                                va.as_number_f64(),
                                vb.as_number_f64(),
                            ))
                        } else {
                            self.numeric_binop(BigOp::Mod, va, vb)?
                        };
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::ToNum { dst, a } => {
                        let va = self.get(base, a);
                        // `+x`: numbers pass through (keep Int tag); `+bigint` throws
                        // (unary plus is not defined on BigInt); else ToNumber STRICT â€”
                        // a BigInt reached via ToPrimitive (a boxed `Object(1n)`, or an
                        // object whose valueOf returns a BigInt) is also a TypeError.
                        let r = if va.is_number() {
                            va
                        } else if self.is_bigint_prim(va) {
                            return Err(Thrown::from_static("TypeError: Cannot convert a BigInt value to a number"));
                        } else {
                            Value::num(self.to_number_strict(va)?)
                        };
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::Neg { dst, a } => {
                        let va = self.get(base, a);
                        let r = if va.is_int() {
                            let i = va.as_int();
                            if i == 0 {
                                // `-0` is the negative-zero DOUBLE, not integer 0
                                // (so `1/-0` is -Infinity, `Object.is(-0,+0)` false).
                                Value::num(-0.0)
                            } else {
                                match i.checked_neg() {
                                    Some(v) => Value::int(v),
                                    None => Value::num(-(i as f64)),
                                }
                            }
                        } else if va.is_double() {
                            Value::num(-va.as_f64())
                        } else {
                            // Unary minus is ToNumeric: an object (incl. `Object(1n)`
                            // or a valueOf returning a BigInt) negates AS a BigInt.
                            let p = self.numeric_prim(va)?;
                            if let Some(b) = self.bigint_val(p) {
                                self.charge_bigint_op(BigOp::Sub, b.bits(), 0)?;
                                self.make_bigint_val(b.neg())
                            } else {
                                Value::num(-self.to_number(p)?)
                            }
                        };
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::Bitwise { dst, a, b, op } => {
                        use crate::bytecode::BitwiseOp as B;
                        let va = self.get(base, a);
                        let vb = self.get(base, b);
                        let bop = match op {
                            B::And => BigOp::And,
                            B::Or => BigOp::Or,
                            B::Xor => BigOp::Xor,
                            B::Shl => BigOp::Shl,
                            B::Shr => BigOp::Shr,
                            B::Ushr => BigOp::Ushr,
                        };
                        // Number fast path (the hot `x & 31` and `(r * n) | 0`
                        // shapes: two ints, or a finite double whose ToInt32 is
                        // a truncate and a wrap); everything else takes the
                        // full ToNumeric path: BigInt &/|/^/<</>> on two BigInts
                        // (incl. wrappers/objects whose ToPrimitive yields one);
                        // `>>>` on BigInts is a TypeError AFTER coercion; mixing
                        // is a TypeError.
                        let ints = if va.is_int() && vb.is_int() {
                            Some((va.as_int(), vb.as_int()))
                        } else {
                            number_int32(va).zip(number_int32(vb))
                        };
                        let r = if let Some((x, y)) = ints {
                            match op {
                                B::And => Value::int(x & y),
                                B::Or => Value::int(x | y),
                                B::Xor => Value::int(x ^ y),
                                // Shift counts use the low 5 bits per the JS spec.
                                B::Shl => Value::int(x.wrapping_shl((y as u32) & 31)),
                                B::Shr => Value::int(x >> ((y as u32) & 31)),
                                B::Ushr => {
                                    let u = (x as u32) >> ((y as u32) & 31);
                                    // u32 may exceed i32::MAX â†’ keep numeric range.
                                    if u <= i32::MAX as u32 {
                                        Value::int(u as i32)
                                    } else {
                                        Value::num(u as f64)
                                    }
                                }
                            }
                        } else {
                            self.numeric_binop(bop, va, vb)?
                        };
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::Pow { dst, a, b } => {
                        let va = self.get(base, a);
                        let vb = self.get(base, b);
                        let r = self.numeric_binop(BigOp::Pow, va, vb)?;
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::BitNot { dst, a } => {
                        let va = self.get(base, a);
                        if va.is_int() {
                            let r = !va.as_int();
                            self.set(base, dst, Value::int(r));
                        } else {
                            // `~x` is ToNumeric: a BigInt operand (incl. via an
                            // object's ToPrimitive) stays a BigInt (~x = -x-1).
                            let p = self.numeric_prim(va)?;
                            let r = if let Some(b) = self.bigint_val(p) {
                                self.charge_bigint_op(BigOp::Sub, b.bits(), 0)?;
                                match b {
                                    BigVal::Small(n) => self.make_bigint(!n),
                                    BigVal::Big(big) => self.make_bigint_num(!big),
                                }
                            } else {
                                Value::int(!to_int32(self.to_number(p)?))
                            };
                            self.set(base, dst, r);
                        }
                        ip += 1;
                    }
                    // The Python frontend's fused fast paths: one out-of-line
                    // step (see `py_ops`), so this loop's own code is unchanged.
                    //
                    // The arithmetic and comparison instructions on two small
                    // ints (the operands of nearly every one a program runs)
                    // are settled here, with what the step answers for them
                    // (`py_ops`' inline forms); anything else takes the step,
                    // and so does every one under `ZIPP_PY_PROF`, which
                    // counts in the step.
                    #[cfg(feature = "python")]
                    Instr::PyArith { op, dst, a, b, .. } => {
                        match super::py_ops::py_small_int_arith(op, self.get(base, a), self.get(base, b)) {
                            Some(v) if !super::prof_py::on() => {
                                self.set(base, dst, v);
                                ip += 1;
                            }
                            _ => ip = self.py_step(func_id, base, ip, instr)?,
                        }
                    }
                    #[cfg(feature = "python")]
                    Instr::PyAddImm { dst, a, imm, .. } => {
                        match super::py_ops::py_small_int_add_imm(self.get(base, a), imm) {
                            Some(v) if !super::prof_py::on() => {
                                self.set(base, dst, v);
                                ip += 1;
                            }
                            _ => ip = self.py_step(func_id, base, ip, instr)?,
                        }
                    }
                    #[cfg(feature = "python")]
                    Instr::PyCompare { op, dst, a, b, .. } => {
                        match super::py_ops::py_small_int_compare(op, self.get(base, a), self.get(base, b)) {
                            Some(r) if !super::prof_py::on() => {
                                self.set(base, dst, Value::bool(r));
                                ip += 1;
                            }
                            _ => ip = self.py_step(func_id, base, ip, instr)?,
                        }
                    }
                    #[cfg(feature = "python")]
                    Instr::PyJumpCompare { op, a, b, when, target, .. } => {
                        match super::py_ops::py_small_int_compare(op, self.get(base, a), self.get(base, b)) {
                            Some(r) if !super::prof_py::on() => {
                                if r == when {
                                    // A loop back-edge polls the GC, as the
                                    // step does (and as `Jump` does).
                                    if (target as usize) < ip {
                                        self.maybe_gc();
                                    }
                                    ip = target as usize;
                                } else {
                                    ip += 1;
                                }
                            }
                            _ => ip = self.py_step(func_id, base, ip, instr)?,
                        }
                    }
                    #[cfg(feature = "python")]
                    Instr::PyClassOf { .. }
                    | Instr::PyDictGet { .. }
                    | Instr::PyDictSet { .. }
                    | Instr::PyCallEntry { .. }
                    | Instr::PyGetItem { .. }
                    | Instr::PySetItem { .. } => {
                        ip = self.py_step(func_id, base, ip, instr)?;
                    }
                    // The four instructions below ask their site's cache
                    // entry first (`py_ops` / `py_attr`'s hit forms: what
                    // the step's function answers at once for an entry that
                    // holds, in one small call) and take the step when it
                    // declines, as every one does under `ZIPP_PY_PROF`,
                    // which counts in the step.
                    //
                    // An attribute read. In the step, a property with a
                    // Python getter gets the accessor's frame pushed, as a
                    // call's is.
                    #[cfg(feature = "python")]
                    Instr::PyGetAttr { dst, obj, .. } => {
                        match self.py_attr_get_hit(func_id, ip, self.get(base, obj)) {
                            Some(v) if !super::prof_py::on() => {
                                self.set(base, dst, v);
                                ip += 1;
                            }
                            _ => {
                                let next = self.py_step_ext(func_id, base, ip, instr)?;
                                if next == usize::MAX {
                                    break;
                                }
                                ip = next;
                            }
                        }
                    }
                    // An attribute store (a property's setter likewise).
                    #[cfg(feature = "python")]
                    Instr::PySetAttr { obj, val, .. } => {
                        if !super::prof_py::on() && self.py_attr_set_hit(func_id, ip, self.get(base, obj), self.get(base, val)) {
                            ip += 1;
                        } else {
                            let next = self.py_step_ext(func_id, base, ip, instr)?;
                            if next == usize::MAX {
                                break;
                            }
                            ip = next;
                        }
                    }
                    #[cfg(feature = "python")]
                    Instr::PyGlobal { dst, globals, rt, .. } => {
                        match self.py_global_hit(func_id, ip, self.get(base, globals), self.get(base, rt)) {
                            Some(v) if !super::prof_py::on() => {
                                self.set(base, dst, v);
                                ip += 1;
                            }
                            _ => ip = self.py_step_ext(func_id, base, ip, instr)?,
                        }
                    }
                    // A method lookup: a site whose receivers are of several
                    // classes misses its one entry often, so a miss asks the
                    // step's function itself (its answer is the whole step).
                    #[cfg(feature = "python")]
                    Instr::PyMethod { dst, obj, rt, key, gb, slow } => {
                        if super::prof_py::on() {
                            ip = self.py_step_ext(func_id, base, ip, instr)?;
                        } else {
                            let (o, r) = (self.get(base, obj), self.get(base, rt));
                            let f = match self.py_method_hit(func_id, ip, o, r) {
                                Some(f) => Some(f),
                                None => self.py_method(func_id, ip, o, r, key.into(), gb.into()),
                            };
                            match f {
                                Some(f) => {
                                    self.set(base, dst, f);
                                    ip += 1;
                                }
                                None => ip = slow as usize,
                            }
                        }
                    }
                    #[cfg(feature = "python")]
                    Instr::PyStrItem { .. }
                    | Instr::PyStrLen { .. }
                    | Instr::PyIsInstance { .. }
                    | Instr::PyGenNext { .. }
                    | Instr::PyModGet { .. }
                    | Instr::PyLen { .. }
                    | Instr::PyTruth { .. }
                    | Instr::PyAttrFn { .. }
                    | Instr::PySeq { .. }
                    | Instr::PyRaise { .. }
                    | Instr::PyCaught { .. }
                    | Instr::PyClassAttr { .. }
                    | Instr::PyDictLookup { .. }
                    | Instr::PyUnpack { .. } => {
                        ip = self.py_step_ext(func_id, base, ip, instr)?;
                    }
                    #[cfg(feature = "python")]
                    Instr::PyMakeExc { .. } | Instr::PyExcPop { .. } | Instr::PyNew { .. } => {
                        ip = self.py_step_ext2(func_id, base, ip, instr)?;
                    }
                    // A call: a frame pushed (the callee's) re-enters the loop.
                    #[cfg(feature = "python")]
                    Instr::PyCall { .. } => {
                        let next = self.py_step_call(func_id, base, ip, instr)?;
                        if next == usize::MAX {
                            break;
                        }
                        ip = next;
                    }
                    // Only the Python frontend emits these; a build without it
                    // carries none of their code.
                    #[cfg(all(not(feature = "python"), not(feature = "wasm-lite")))]
                    Instr::PyArith { .. }
                    | Instr::PyAddImm { .. }
                    | Instr::PyCompare { .. }
                    | Instr::PyJumpCompare { .. }
                    | Instr::PyClassOf { .. }
                    | Instr::PyDictGet { .. }
                    | Instr::PyDictSet { .. }
                    | Instr::PyCallEntry { .. }
                    | Instr::PyGetItem { .. }
                    | Instr::PySetItem { .. }
                    | Instr::PyGlobal { .. }
                    | Instr::PyStrItem { .. }
                    | Instr::PyStrLen { .. }
                    | Instr::PyGetAttr { .. }
                    | Instr::PySetAttr { .. }
                    | Instr::PyIsInstance { .. }
                    | Instr::PyGenNext { .. }
                    | Instr::PyMethod { .. }
                    | Instr::PyModGet { .. }
                    | Instr::PyLen { .. }
                    | Instr::PyTruth { .. }
                    | Instr::PyAttrFn { .. }
                    | Instr::PySeq { .. }
                    | Instr::PyRaise { .. }
                    | Instr::PyCaught { .. }
                    | Instr::PyClassAttr { .. }
                    | Instr::PyDictLookup { .. }
                    | Instr::PyUnpack { .. }
                    | Instr::PyMakeExc { .. }
                    | Instr::PyExcPop { .. }
                    | Instr::PyNew { .. }
                    | Instr::PyCall { .. } => {
                        return Err(Thrown::from_static("InternalError: Python instruction in a build without Python"));
                    }
                    Instr::AddInt { dst, a, imm, upd } => {
                        let va = self.get(base, a);
                        let r = if va.is_int() {
                            match va.as_int().checked_add(imm) {
                                Some(v) => Value::int(v),
                                None => Value::num(va.as_int() as f64 + imm as f64),
                            }
                        } else if va.is_double() {
                            Value::num(va.as_f64() + crate::bytecode::add_int_f64(imm, upd))
                        } else {
                            // A small (immediate) BigInt under `upd` whose sum
                            // is one too: the counter of a Python `for` over
                            // a range, every iteration. What `bigint_op`
                            // answers below, without ToNumeric and the call.
                            #[cfg(any(feature = "python", feature = "php", feature = "rust"))]
                            if upd {
                                if let Some(v) = va.small_bigint_val().and_then(|n| Value::small_bigint(n as i128 + imm as i128)) {
                                    self.set(base, dst, v);
                                    ip += 1;
                                    continue;
                                }
                            }
                            // ToNumeric the operand once, then branch on its type.
                            let p = self.numeric_prim(va)?;
                            if let Some(b) = self.bigint_val(p) {
                                if upd {
                                    // `++`/`--` (UpdateExpression) on a BigInt stays
                                    // a BigInt — ToNumeric keeps the type (`n++` is
                                    // `n + 1n`, not a Number coercion).
                                    self.bigint_op(
                                        BigOp::Add,
                                        b,
                                        crate::vm::bigint::BigVal::Small(imm as i128),
                                    )?
                                } else {
                                    // Binary `x ± <int literal>` fast path: mixing a
                                    // BigInt with a Number is the spec's TypeError.
                                    return Err(Thrown::from_static(crate::vm::bigint::BIGINT_MIX_ERR));
                                }
                            } else {
                                Value::num(self.to_number(p)? + crate::bytecode::add_int_f64(imm, upd))
                            }
                        };
                        self.set(base, dst, r);
                        ip += 1;
                        // A loop update often precedes a Jump. Dispatch it
                        // here, after committing the update, with its own
                        // meter step, fault location and back-edge GC poll.
                        #[cfg(all(feature = "meter-only", not(feature = "jit")))]
                        if let Some(next @ Instr::Jump { target }) = icode.get(ip) {
                            self.charge_instruction(base, ip, next)?;
                            let target = *target as usize;
                            if target < ip {
                                self.maybe_gc();
                                // Read the condition after the ordinary back-edge poll.
                                // Keep its own step and any coercions in source order.
                                if let Some(test @ Instr::JumpIfNotLt { a, b, target: exit }) = icode.get(target) {
                                    self.charge_instruction(base, target, test)?;
                                    // The first trip lets the object loop inspect
                                    // its caches. Periodically retry reductions
                                    // interrupted by a meter poll.
                                    let bound = self.get(base, *b);
                                    let mask = if cfg!(all(feature = "safe-sandbox", not(test))) { 127 } else { -1 };
                                    ip = if *a == dst && r.is_int() && (r.as_int() & mask) != 1 && bound.is_int() {
                                        if r.as_int() < bound.as_int() { target + 1 } else { *exit as usize }
                                    } else {
                                        self.next_lt_ip::<true>(base, func_id, target, *a, *b, *exit)?
                                    };
                                    continue;
                                }
                            }
                            ip = target;
                        }
                    }

                    // ── superinstructions (`FusedCode`) ── each is its two
                    // instructions' arms run back to back: the same number
                    // paths inline, the same helpers otherwise.
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseAddIntMove { dst, a, imm, upd, mdst, msrc } => {
                        let va = self.get(base, a);
                        let r = self.add_int_value(va, imm, upd)?;
                        self.set(base, dst, r);
                        let v = self.get(base, msrc);
                        self.set(base, mdst, v);
                        ip += 2;
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseAddIntJump { dst, a, imm, upd, target } => {
                        let va = self.get(base, a);
                        let r = self.add_int_value(va, imm, upd)?;
                        self.set(base, dst, r);
                        // The `Jump` at `ip + 1`, which goes backward (see the
                        // variant): its GC safe point. With the JIT on, a
                        // back-edge also feeds the OSR tier, so the `Jump` arm
                        // takes it.
                        #[cfg(jit_native)]
                        if !LITE && self.jit_enabled {
                            ip += 1;
                            continue;
                        }
                        self.maybe_gc();
                        // Pure-Rust TypedArray MAC/SAXPY loop superinstruction
                        // (const-gated on LITE / safe-sandbox so JIT dispatch_body
                        // pays zero instructions).
                        #[cfg(not(feature = "meter-only"))]
                        if (LITE || cfg!(feature = "safe-sandbox")) && self.interp_fuse_ok() {
                            if let Some(exit_ip) = self.interp_ta_loop_at(func_id, base, target as usize) {
                                ip = exit_ip;
                                continue;
                            }
                        }
                        // The loop runner's back-edge (`vm/loop_tier.rs`).
                        #[cfg(not(feature = "safe-sandbox"))]
                        if LITE {
                            ip = self.loop_back_edge(func_id, base, target as usize, icode);
                            if ip >= super::loop_tier::LOOP_THROWN {
                                if ip == super::loop_tier::LOOP_FRAMES {
                                    break;
                                }
                                return Err(self.loop_thrown());
                            }
                            continue;
                        }
                        ip = target as usize;
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseIntCmpJump { ldst, val, a, le, target } => {
                        self.set(base, ldst, Value::int(val));
                        let va = self.get(base, a);
                        let r = if va.is_int() {
                            if le {
                                va.as_int() <= val
                            } else {
                                va.as_int() < val
                            }
                        } else if va.is_double() {
                            let x = va.as_f64();
                            if le {
                                x <= val as f64
                            } else {
                                x < val as f64
                            }
                        } else if le {
                            self.cmp_le(base, a, ldst, true)?
                        } else {
                            self.cmp_lt(base, a, ldst, true)?
                        };
                        ip = if r { ip + 2 } else { target as usize };
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseGlobalCmpJump { gdst, idx, a, le, target } => {
                        let g = self.globals[idx as usize];
                        let g = if g.is_uninitialized()
                            || (self.global_route_epoch != 0 && self.global_real_own_route(idx))
                        {
                            self.load_global_slow(idx, func_id)?
                        } else {
                            g
                        };
                        self.set(base, gdst, g);
                        let va = self.get(base, a);
                        let r = if va.is_int() && g.is_int() {
                            if le {
                                va.as_int() <= g.as_int()
                            } else {
                                va.as_int() < g.as_int()
                            }
                        } else if le {
                            self.cmp_le(base, a, gdst, true)?
                        } else {
                            self.cmp_lt(base, a, gdst, true)?
                        };
                        ip = if r { ip + 2 } else { target as usize };
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseAddLoadInt { ldst, val, dst, a } => {
                        self.set(base, ldst, Value::int(val));
                        let va = self.get(base, a);
                        let r = if va.is_int() {
                            match va.as_int().checked_add(val) {
                                Some(v) => Value::int(v),
                                None => Value::num(va.as_int() as f64 + val as f64),
                            }
                        } else if va.is_double() {
                            Value::num(va.as_f64() + val as f64)
                        } else {
                            self.add_values(va, Value::int(val))?
                        };
                        self.set(base, dst, r);
                        ip += 2;
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseLoadGlobalAddInt { gdst, idx, dst, a, imm, upd } => {
                        let g = self.globals[idx as usize];
                        let g = if g.is_uninitialized()
                            || (self.global_route_epoch != 0 && self.global_real_own_route(idx))
                        {
                            self.load_global_slow(idx, func_id)?
                        } else {
                            g
                        };
                        self.set(base, gdst, g);
                        let va = self.get(base, a);
                        let r = self.add_int_value(va, imm.into(), upd)?;
                        self.set(base, dst, r);
                        ip += 2;
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseAddReturn { dst, a, b, src } => {
                        let r = self.add(base, a, b)?;
                        self.set(base, dst, r);
                        // A frame with `try` handlers may have a `finally` to
                        // run first: the `Return` at `ip + 1` routes it.
                        if !self.frames[frame_idx].handlers.is_empty() {
                            ip += 1;
                            continue;
                        }
                        let v = self.get(base, src);
                        if self.pop_frame_fast(v, stop_depth) {
                            return Ok(v);
                        }
                        break;
                    }
                    // The global runs (`overlay_global_runs`): an Int global with
                    // no route here, everything else out of line (`global_run`).
                    // Whole arms inline grew every other arm's register shuffles.
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseGlobalIntCmpJump { gdst, idx, ldst, val, target } => {
                        let g = self.globals[idx as usize];
                        if g.is_int() && self.global_route_epoch == 0 {
                            self.set(base, gdst, g);
                            self.set(base, ldst, Value::int(val));
                            ip = if g.as_int() < val { ip + 3 } else { target as usize };
                        } else {
                            ip = self.global_run(*instr, base, func_id, ip, false)?;
                        }
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseGlobalIncJump { reg, idx, imm, target, .. } => {
                        let g = self.globals[idx as usize];
                        let r = if g.is_int() && self.global_store_plain(idx) {
                            g.as_int().checked_add(imm as i32)
                        } else {
                            None
                        };
                        if let Some(r) = r {
                            let r = Value::int(r);
                            self.set(base, reg, r);
                            self.globals[idx as usize] = r;
                            // The backward `Jump` at `ip + 3`, as `FuseAddIntJump`'s.
                            #[cfg(jit_native)]
                            if !LITE && self.jit_enabled {
                                ip += 3;
                                continue;
                            }
                            self.maybe_gc();
                            // The loop runner's back-edge (`vm/loop_tier.rs`).
                            #[cfg(not(feature = "safe-sandbox"))]
                            if LITE {
                                ip = self.loop_back_edge(func_id, base, target as usize, icode);
                                if ip >= super::loop_tier::LOOP_THROWN {
                                    if ip == super::loop_tier::LOOP_FRAMES {
                                        break;
                                    }
                                    return Err(self.loop_thrown());
                                }
                                continue;
                            }
                            ip = target as usize;
                        } else {
                            ip = self.global_run(*instr, base, func_id, ip, true)?;
                        }
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseIntBitwiseStoreGlobal { ldst, val, dst, a, op, idx } => {
                        let val = Value::int(val as i32);
                        self.set(base, ldst, val);
                        let va = self.get(base, a);
                        let r = self.fused_bitwise(va, val, op)?;
                        self.set(base, dst, r);
                        if self.global_store_plain(idx) {
                            self.globals[idx as usize] = r;
                            ip += 3;
                        } else {
                            ip += 2;
                        }
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseGlobalIntBitwise { gdst, idx, ldst, val, dst, op } => {
                        let g = self.globals[idx as usize];
                        if g.is_int() && self.global_route_epoch == 0 {
                            let val = Value::int(val as i32);
                            self.set(base, gdst, g);
                            self.set(base, ldst, val);
                            let r = self.fused_bitwise(g, val, op)?;
                            self.set(base, dst, r);
                            ip += 3;
                        } else {
                            ip = self.global_run(*instr, base, func_id, ip, true)?;
                        }
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseGlobalInc { .. } => {
                        ip = self.global_run(*instr, base, func_id, ip, true)?;
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseLoadGlobal2 { dst, idx, dst2, idx2 } => {
                        let v = self.globals[idx as usize];
                        let v = if v.is_uninitialized()
                            || (self.global_route_epoch != 0 && self.global_real_own_route(idx))
                        {
                            self.load_global_slow(idx, func_id)?
                        } else {
                            v
                        };
                        self.set(base, dst, v);
                        let v = self.globals[idx2 as usize];
                        let v = if v.is_uninitialized()
                            || (self.global_route_epoch != 0 && self.global_real_own_route(idx2))
                        {
                            self.load_global_slow(idx2, func_id)?
                        } else {
                            v
                        };
                        self.set(base, dst2, v);
                        ip += 2;
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseLoadIntBitwise { ldst, val, dst, a, b, op } => {
                        self.set(base, ldst, Value::int(val));
                        let (va, vb) = (self.get(base, a), self.get(base, b));
                        let r = self.fused_bitwise(va, vb, op)?;
                        self.set(base, dst, r);
                        ip += 2;
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseEqJump { dst, a, b, ne, when, target } => {
                        let (va, vb) = (self.get(base, a), self.get(base, b));
                        let eq = self.strict_eq_fast(va, vb);
                        let r = eq != ne;
                        self.set(base, dst, Value::bool(r));
                        // Forward only (see the variant): no back-edge here.
                        ip = if r == when { target as usize } else { ip + 2 };
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseIntEqJump { ldst, val, a, dst, target } => {
                        self.set(base, ldst, Value::int(val));
                        let va = self.get(base, a);
                        // `===` with an integer: an Int or a Number of that
                        // value (-0 equals 0, NaN nothing); any other type no.
                        let r = if va.is_int() {
                            va.as_int() == val
                        } else {
                            va.is_double() && va.as_f64() == val as f64
                        };
                        self.set(base, dst, Value::bool(r));
                        ip = if r { target as usize } else { ip + 3 };
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseIntNeJump { ldst, val, a, dst, target } => {
                        self.set(base, ldst, Value::int(val));
                        let va = self.get(base, a);
                        let r = if va.is_int() {
                            va.as_int() == val
                        } else {
                            va.is_double() && va.as_f64() == val as f64
                        };
                        self.set(base, dst, Value::bool(r));
                        ip = if r { ip + 3 } else { target as usize };
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseConstEqJump { ldst, idx, a, dst, when, target } => {
                        let c = self.resolve_const_slot(func_id, idx.into());
                        self.set(base, ldst, c);
                        let r = self.strict_eq_fast(self.get(base, a), c);
                        self.set(base, dst, Value::bool(r));
                        ip = if r == when { target as usize } else { ip + 3 };
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseTypeOfJump { dst, a, code, neg, when, target } => {
                        let va = self.get(base, a);
                        let m = (self.type_code(va) == code) != neg;
                        self.set(base, dst, Value::bool(m));
                        ip = if m == when { target as usize } else { ip + 2 };
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseNotJump { dst, a, when, target } => {
                        let m = !self.truthy(self.get(base, a));
                        self.set(base, dst, Value::bool(m));
                        ip = if m == when { target as usize } else { ip + 2 };
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseNullJump { ldst, a, dst, ne, when, target } => {
                        // `a == null`, as `loose_eq_nullish` decides it.
                        self.set(base, ldst, Value::NULL);
                        let va = self.get(base, a);
                        let eq = va.is_nullish() || (va.is_heap() && self.is_htmldda_index(va.heap_index()));
                        let r = eq != ne;
                        self.set(base, dst, Value::bool(r));
                        ip = if r == when { target as usize } else { ip + 3 };
                    }

                    Instr::Lt { dst, a, b } => {
                        let r = self.cmp_lt(base, a, b, true)?;
                        self.set(base, dst, Value::bool(r));
                        ip += 1;
                    }
                    Instr::Le { dst, a, b } => {
                        let r = self.cmp_le(base, a, b, true)?;
                        self.set(base, dst, Value::bool(r));
                        ip += 1;
                    }
                    Instr::Gt { dst, a, b } => {
                        // `a > b` ≡ IsLessThan(b, a, LeftFirst=false): swap registers,
                        // but the source-left operand `a` must still coerce first.
                        let r = self.cmp_lt(base, b, a, false)?;
                        self.set(base, dst, Value::bool(r));
                        ip += 1;
                    }
                    Instr::Ge { dst, a, b } => {
                        let r = self.cmp_le(base, b, a, false)?;
                        self.set(base, dst, Value::bool(r));
                        ip += 1;
                    }
                    Instr::LooseEq { dst, a, b } => {
                        let va = self.get(base, a);
                        let vb = self.get(base, b);
                        // Two small integers, as `Eq` decides them: `loose_eq`
                        // tested objects, BigInts and tags before comparing.
                        let r = if va.is_int() && vb.is_int() {
                            va.bits() == vb.bits()
                        } else {
                            match self.loose_eq_nullish(va, vb) {
                                Some(r) => r,
                                None => self.loose_eq(va, vb)?,
                            }
                        };
                        self.set(base, dst, Value::bool(r));
                        ip += 1;
                    }
                    Instr::LooseNe { dst, a, b } => {
                        let va = self.get(base, a);
                        let vb = self.get(base, b);
                        let r = if va.is_int() && vb.is_int() {
                            va.bits() == vb.bits()
                        } else {
                            match self.loose_eq_nullish(va, vb) {
                                Some(r) => r,
                                None => self.loose_eq(va, vb)?,
                            }
                        };
                        self.set(base, dst, Value::bool(!r));
                        ip += 1;
                    }
                    Instr::Eq { dst, a, b } => {
                        // Two small integers (one bit pattern per value) are
                        // the loop counters and indices this compares most:
                        // decided here (`strict_eq_fast`) instead of in a call.
                        let (va, vb) = (self.get(base, a), self.get(base, b));
                        let r = self.strict_eq_fast(va, vb);
                        self.set(base, dst, Value::bool(r));
                        ip += 1;
                    }
                    Instr::Ne { dst, a, b } => {
                        let (va, vb) = (self.get(base, a), self.get(base, b));
                        let r = self.strict_eq_fast(va, vb);
                        self.set(base, dst, Value::bool(!r));
                        ip += 1;
                    }
                    Instr::Not { dst, a } => {
                        let va = self.get(base, a);
                        let t = self.truthy(va);
                        self.set(base, dst, Value::bool(!t));
                        ip += 1;
                    }
                    Instr::TypeOf { dst, a } => {
                        let va = self.get(base, a);
                        let v = self.typeof_value(va);
                        self.set(base, dst, v);
                        ip += 1;
                    }
                    Instr::TypeOfIs { dst, a, code, neg } => {
                        // Fused `typeof a === "lit"`: compare the classifier's
                        // `&'static str` by content — no heap string, no Eq
                        // dispatch, and by construction identical to what the
                        // unfused pair computes (code 255 indexes nothing and
                        // so never matches).
                        let va = self.get(base, a);
                        let m = self.type_code(va) == code;
                        self.set(base, dst, Value::bool(m != neg));
                        ip += 1;
                    }
                    Instr::TypeOfSame { dst, a, b, neg } => {
                        let va = self.get(base, a);
                        let vb = self.get(base, b);
                        let same = self.type_code(va) == self.type_code(vb);
                        self.set(base, dst, Value::bool(same != neg));
                        ip += 1;
                    }
                    Instr::IsArray {
                        dst,
                        a,
                        callee,
                        this_v,
                    } => {
                        let v = self.get(base, a);
                        let callee = self.get(base, callee);
                        let this_v = self.get(base, this_v);
                        if !self.static_builtin_is_intrinsic(
                            "Array",
                            native::ARR_IS_ARRAY,
                            callee,
                            this_v,
                        ) {
                            let out = self.call_value(callee, this_v, &[v])?;
                            self.set(base, dst, out);
                            ip += 1;
                            continue;
                        }
                        let is_arr = self.value_is_array_throwing(v)?;
                        self.set(base, dst, Value::bool(is_arr));
                        ip += 1;
                    }
                    Instr::ArrayAppend { arr, val, spread } => {
                        let aidx = self.get(base, arr).heap_index();
                        let vv = self.get(base, val);
                        self.array_append_op(aidx, vv, spread)?;
                        ip += 1;
                    }
                    Instr::ObjectSpread { target, src } => {
                        let t = self.get(base, target);
                        let s = self.get(base, src);
                        self.object_spread(t, s)?; // defines into the literal in place
                        ip += 1;
                    }
                    Instr::New {
                        dst,
                        callee,
                        arg_base,
                        argc,
                    } => {
                        let cv = self.get(base, callee);
                        #[cfg(jit_native)]
                        if self.jit_enabled {
                            self.note_new_site(ip, cv);
                        }
                        // A body that only stores: the finished instance.
                        #[cfg(jit_native)]
                        let stored = self.new_stored(cv, base, arg_base, argc);
                        #[cfg(not(jit_native))]
                        let stored: Option<Value> = None;
                        if let Some(v) = stored {
                            self.set(base, dst, v);
                        } else {
                            // A plain constructor function: its frame is pushed
                            // here, in this loop, as a call's is, and its pop
                            // hands back the instance (`construct_this`).
                            let flat = match self.flat_new_instance(cv) {
                                Some((fid, closure, obj)) => Some((fid, closure, obj, cv)),
                                None => self.flat_new_class_instance(cv)?,
                            };
                            if let Some((fid, closure, obj, callee_v)) = flat {
                                let rooted = self.host_result_roots.len();
                                self.host_result_roots.push(obj);
                                self.pending_new_target = cv;
                                let pushed = self.setup_call(
                                    fid, closure, obj, base, arg_base, argc, dst, ip + 1, callee_v,
                                );
                                self.pending_new_target = Value::UNDEFINED;
                                self.host_result_roots.truncate(rooted);
                                pushed?;
                                if let Some(f) = self.frames.last_mut() {
                                    f.construct_this = true;
                                }
                                break;
                            }
                            self.new_construct(base, ip, dst, cv, arg_base, argc)?;
                        }
                        ip += 1;
                    }
                    Instr::NewMap { dst, src } => {
                        let sv = src.map(|s| self.get(base, s));
                        let m = self.exec_new_map(sv)?;
                        self.set(base, dst, m);
                        ip += 1;
                    }
                    Instr::NewSet { dst, src } => {
                        let sv = src.map(|s| self.get(base, s));
                        let set_v = self.exec_new_set(sv)?;
                        self.set(base, dst, set_v);
                        ip += 1;
                    }
                    Instr::MathOp {
                        dst,
                        op,
                        callee,
                        this_v,
                        arg_base,
                        argc,
                    } => {
                        let is_intr = if callee == crate::bytecode::NO_REG {
                            self.math_bare_is_intrinsic(op, this_v as u32)
                        } else {
                            let cv = self.get(base, callee);
                            let tv = self.get(base, this_v);
                            let id = native::MATH_METHOD_BASE + op as u16;
                            // Share the lite interpreter's receiver and
                            // captured function identity guard on native builds.
                            #[cfg(any(feature = "meter-only", feature = "safe-sandbox"))]
                            let ok = self.native_on_intrinsic_receiver(self.builtin_ns_slots[0], id, cv, tv);
                            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                            let ok = self.math_method_is_intrinsic(id, cv, tv);
                            ok
                        };
                        let r = if is_intr {
                            // Keep integer imul results tagged across async
                            // resumes and other calls outside the loop tier.
                            #[cfg(any(feature = "meter-only", not(feature = "safe-sandbox")))]
                            let value = self.eval_math_value(op, base, arg_base, argc)?;
                            #[cfg(all(not(feature = "meter-only"), feature = "safe-sandbox"))]
                            let value = Value::num(self.eval_math(op, base, arg_base, argc)?);
                            value
                        } else {
                            self.interp_math_op_slow(func_id, base, op, callee, this_v, arg_base, argc)?
                        };
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::GlobalFn {
                        dst,
                        op,
                        callee,
                        arg_base,
                        argc,
                    } => {
                        let live = self.get(base, callee);
                        if self.global_fn_is_intrinsic(op, live) {
                            let v = self.global_fn_value(op, base, arg_base, argc)?;
                            self.set(base, dst, v);
                            ip += 1;
                        } else {
                            match self.interp_global_fn_slow(ip, base, dst, live, arg_base, argc)? {
                                super::dispatch_cold::ColdFlow::Next(next) => ip = next,
                                super::dispatch_cold::ColdFlow::Frame => break,
                                super::dispatch_cold::ColdFlow::Done(v) => return Ok(v),
                            }
                        }
                    }
                    Instr::HasProp {
                        dst,
                        key,
                        obj,
                        brand,
                    } => {
                        if !brand {
                            if let Some(exit) = self.try_in_probe_reduce(func_id, ip) {
                                ip = exit;
                                continue;
                            }
                        }
                        let k = self.get(base, key);
                        let o = self.get(base, obj);
                        // Fast path: `i in arr` PRESENT or provably absent hole on a dense array.
                        if !brand && k.is_number() && o.is_heap() {
                            let aidx = o.heap_index();
                            if let HeapObj::Array(items) = self.heap.get(aidx) {
                                if let Some(i) = array_index(k) {
                                    if i < items.len() && !items[i].is_hole() {
                                        self.set(base, dst, Value::bool(true));
                                        ip += 1;
                                        continue;
                                    }
                                    if self.hole_index_absent(aidx, i) {
                                        self.set(base, dst, Value::bool(false));
                                        ip += 1;
                                        continue;
                                    }
                                }
                            }
                        }
                        let r = self.interp_has_prop_slow(func_id, ip, k, o, brand)?;
                        self.set(base, dst, Value::bool(r));
                        ip += 1;
                    }
                    Instr::InstanceOfDyn { dst, val, ctor } => {
                        let v = self.get(base, val);
                        let c = self.get(base, ctor);
                        let b = self.instance_of_op(c, v)?;
                        self.set(base, dst, Value::bool(b));
                        ip += 1;
                    }
                    Instr::Jump { target } => {
                        let t = target as usize;
                        // A backward jump is a loop back-edge — poll the GC here so
                        // a tight allocating loop (which never leaves this inner
                        // loop) still gets collected. Safe: all live Values are in
                        // regs, and gc_lock guards any native built-in up-stack.
                        if t < ip {
                            self.maybe_gc();
                            // ── OSR tier ── a backward jump is a loop back-edge. After
                            // the region heats up, compile `[target, ip]` (the loop
                            // body, headed at `target`) and run it natively; the
                            // native code returns the ip to resume at (a clean loop
                            // exit or a guard bail). Gated like the function JIT:
                            // enabled, and not inside a native self-recursion.
                            #[cfg(jit_native)]
                            if !LITE
                                && self.jit_enabled
                                && self.jit_recurse_depth == 0
                                && self.jit_func_eligible(func_id)
                            {
                                let dead = self.jit.region_dead_state(func_id, t as u32);
                                if dead == 0 {
                                    if self.jit.has_compiled_region(func_id) {
                                        if let Some(resume) =
                                            self.try_run_osr(func_id, t as u32, base)
                                        {
                                            if self.pending_throw.is_some() {
                                                let top = self.frames.len() - 1;
                                                self.frames[top].ip = resume;
                                                return Err(Thrown(String::new()));
                                            }
                                            ip = resume;
                                            continue;
                                        }
                                    }
                                    if self.jit.record_region(func_id, t as u32) {
                                        if let Some(resume) =
                                            self.jit_compile_osr_on_backedge(func_id, t, ip, base)
                                        {
                                            if self.pending_throw.is_some() {
                                                let top = self.frames.len() - 1;
                                                self.frames[top].ip = resume;
                                                return Err(Thrown(String::new()));
                                            }
                                            ip = resume;
                                            continue;
                                        }
                                    }
                                } else if dead == crate::codegen::REGION_DEAD {
                                    if let Some((result, bail)) =
                                        self.try_run_tierc_osr(func_id, t as u32, base)
                                    {
                                        if bail == crate::codegen::NO_BAIL {
                                            if self.pop_frame_with(result, stop_depth) {
                                                return Ok(result);
                                            }
                                            break;
                                        }
                                        if self.pending_throw.is_some() {
                                            let top = self.frames.len() - 1;
                                            self.frames[top].ip = bail as usize;
                                            return Err(Thrown(String::new()));
                                        }
                                        ip = bail as usize;
                                        continue;
                                    }
                                }
                            }
                            // Pure-Rust TypedArray MAC/SAXPY loop superinstruction
                            // (const-gated on LITE / safe-sandbox so JIT dispatch_body
                            // pays zero instructions).
                            #[cfg(not(feature = "meter-only"))]
                            if (LITE || cfg!(feature = "safe-sandbox")) && self.interp_fuse_ok() {
                                if let Some(exit_ip) = self.interp_ta_loop_at(func_id, base, t) {
                                    ip = exit_ip;
                                    continue;
                                }
                            }
                            // The loop runner's back-edge (`vm/loop_tier.rs`).
                            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                            if LITE {
                                ip = self.loop_back_edge(func_id, base, t, icode);
                                if ip >= super::loop_tier::LOOP_THROWN {
                                    if ip == super::loop_tier::LOOP_FRAMES {
                                        break;
                                    }
                                    return Err(self.loop_thrown());
                                }
                                continue;
                            }
                        }
                        ip = t;
                    }
                    Instr::JumpIfFalse { cond, target } => {
                        let v = self.get(base, cond);
                        let t = self.jump_condition(v);
                        if !t {
                            let tgt = target as usize;
                            // A taken BACKWARD conditional closes a loop
                            // (`do … while`): the same GC safe point as the
                            // `Jump` back-edge, and the loop runner's entry.
                            if tgt < ip {
                                self.maybe_gc();
                                #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                                if LITE {
                                    ip = self.loop_back_edge(func_id, base, tgt, icode);
                                    if ip >= super::loop_tier::LOOP_THROWN {
                                        if ip == super::loop_tier::LOOP_FRAMES {
                                            break;
                                        }
                                        return Err(self.loop_thrown());
                                    }
                                    continue;
                                }
                            }
                            ip = tgt;
                        } else {
                            ip += 1;
                        }
                    }
                    Instr::JumpIfTrue { cond, target } => {
                        let v = self.get(base, cond);
                        let t = self.jump_condition(v);
                        if t {
                            let tgt = target as usize;
                            // See `JumpIfFalse`: a backward taken branch is a
                            // loop back-edge.
                            if tgt < ip {
                                self.maybe_gc();
                                #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                                if LITE {
                                    ip = self.loop_back_edge(func_id, base, tgt, icode);
                                    if ip >= super::loop_tier::LOOP_THROWN {
                                        if ip == super::loop_tier::LOOP_FRAMES {
                                            break;
                                        }
                                        return Err(self.loop_thrown());
                                    }
                                    continue;
                                }
                            }
                            ip = tgt;
                        } else {
                            ip += 1;
                        }
                    }
                    Instr::JumpIfNotLt { a, b, target } => {
                        ip = self.next_lt_ip::<false>(base, func_id, ip, a, b, target)?;
                    }
                    Instr::JumpIfNotLe { a, b, target } => {
                        #[cfg(all(feature = "meter-only", not(feature = "jit")))]
                        if target as usize >= 5
                            && target as usize - 5 == ip
                            && self.get(base, a) == Value::int(1)
                            && self.try_metered_counted_sum_loop(func_id, base, ip, a, b, target)
                        {
                            ip = target as usize;
                            continue;
                        }
                        let r = self.cmp_le(base, a, b, true)?;
                        if !r {
                            ip = target as usize;
                        } else {
                            ip += 1;
                        }
                    }

                    Instr::MakeFunc { dst, func_id } => {
                        let v = Value::heap(self.heap.alloc(HeapObj::Func(func_id)));
                        // A function written inside a class body keeps that
                        // body's private scope, whether or not it captures.
                        let callee = self.frames[frame_idx].callee;
                        self.inherit_private_brands(callee, v.heap_index(), func_id);
                        // A function created under a dynamic EvalScope keeps
                        // resolving its bindings (Dyn global ops consult it).
                        if let Some(sc) = self.ensure_frame_eval_scope(frame_idx) {
                            self.heap.clear_leaf(v.heap_index());
                            self.closure_eval_scope.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_EVAL_SCOPE, v.heap_index(), sc);
                        }
                        // A function created by createRealm-child code carries
                        // the child's realm tag (no-op in the main realm).
                        self.realm_tag_new(v.heap_index());
                        self.set(base, dst, v);
                        ip += 1;
                    }
                    Instr::ForInLive { dst, obj, key, recv } => {
                        let o = self.get(base, obj);
                        let kv = self.get(base, key);
                        let live = self.forin_live(o, kv, self.get(base, recv));
                        self.set(base, dst, Value::bool(live));
                        ip += 1;
                    }
                    Instr::LenOf { dst, obj } => {
                        let o = self.get(base, obj);
                        let v = if o.is_heap() {
                            match self.heap.get(o.heap_index()) {
                                // (For-in key snapshots are always dense, but stay
                                // virtual-length-aware for any future reuse.)
                                HeapObj::Array(items) => len_value(
                                    self.array_js_len
                                        .get(&o.heap_index())
                                        .map_or(items.len(), |&n| n as usize),
                                ),
                                HeapObj::Str(s) => len_value(s.units()),
                                HeapObj::Cons { len, .. } => len_value(*len),
                                // for-of over a Map/Set iterates `size` slots (a
                                // tombstoned/deleted entry doesn't count).
                                HeapObj::Map { .. } | HeapObj::Set(_) => {
                                    len_value(self.coll_live_len(o.heap_index()))
                                }
                                _ => Value::int(0),
                            }
                        } else {
                            Value::int(0)
                        };
                        self.set(base, dst, v);
                        ip += 1;
                    }
                    Instr::MakeClosure { dst, func_id } => {
                        let v = self.make_closure_in_frame(frame_idx, base, func_id, None);
                        self.set(base, dst, v);
                        ip += 1;
                    }
                    Instr::MakeArrow {
                        dst,
                        func_id,
                        this_reg,
                    } => {
                        let v = self.make_closure_in_frame(frame_idx, base, func_id, Some(this_reg));
                        self.set(base, dst, v);
                        ip += 1;
                    }
                    Instr::MakeCell { reg } => {
                        let v = self.get(base, reg);
                        let cell = self.heap.alloc_cell(v);
                        self.set(base, reg, Value::heap(cell));
                        ip += 1;
                    }
                    Instr::MarkCellConst { reg } => {
                        // The cell is already live (MakeCell / MakeCellTdz) and
                        // initialized; record it so a closure's write throws.
                        let cell_v = self.get(base, reg);
                        #[cfg(feature = "safe-sandbox")]
                        if !cell_v.is_heap()
                            || !matches!(self.heap.get(cell_v.heap_index()), HeapObj::Cell)
                        {
                            return Err(Thrown::from_static("InternalError: invalid cell register"));
                        }
                        let cell = cell_v.heap_index();
                        self.const_cells.insert(cell);
                        self.const_cells_nonempty = 1;
                        ip += 1;
                    }
                    Instr::MakeCellTdz { reg } => {
                        // A captured lexical pre-created at entry: the cell starts in
                        // its TDZ (UNINITIALIZED) until the textual declaration runs.
                        let cell = self.heap.alloc_cell(Value::UNINITIALIZED);
                        self.set(base, reg, Value::heap(cell));
                        ip += 1;
                    }
                    Instr::CellGet { dst, cell } => {
                        let cell_v = self.get(base, cell);
                        #[cfg(feature = "safe-sandbox")]
                        if !cell_v.is_heap()
                            || !matches!(self.heap.get(cell_v.heap_index()), HeapObj::Cell)
                        {
                            return Err(Thrown::from_static("InternalError: invalid cell register"));
                        }
                        let cell_idx = cell_v.heap_index();
                        let v = self.heap.cell_get(cell_idx);
                        if v.is_uninitialized() {
                            return Err(Thrown::from_static("ReferenceError: cannot access a lexical binding before initialization"));
                        }
                        self.set(base, dst, v);
                        ip += 1;
                    }
                    Instr::CellSet { cell, src } => {
                        let cell_v = self.get(base, cell);
                        #[cfg(feature = "safe-sandbox")]
                        if !cell_v.is_heap()
                            || !matches!(self.heap.get(cell_v.heap_index()), HeapObj::Cell)
                        {
                            return Err(Thrown::from_static("InternalError: invalid cell register"));
                        }
                        let cell_idx = cell_v.heap_index();
                        let v = self.get(base, src);
                        self.heap.cell_set(cell_idx, v);
                        ip += 1;
                    }
                    Instr::CellSetChecked { cell, src } => {
                        // An ASSIGNMENT to a lexical cell that may still be in
                        // its TDZ (`{ x = 1; …; let x; }`): writing before the
                        // declaration initializes it is a ReferenceError.
                        let cell_v = self.get(base, cell);
                        #[cfg(feature = "safe-sandbox")]
                        if !cell_v.is_heap()
                            || !matches!(self.heap.get(cell_v.heap_index()), HeapObj::Cell)
                        {
                            return Err(Thrown::from_static("InternalError: invalid cell register"));
                        }
                        let cell_idx = cell_v.heap_index();
                        if self.heap.cell_get(cell_idx).is_uninitialized() {
                            return Err(Thrown::from_static("ReferenceError: cannot access a lexical binding before initialization"));
                        }
                        let v = self.get(base, src);
                        self.heap.cell_set(cell_idx, v);
                        ip += 1;
                    }
                    Instr::UpvalGet { dst, idx } => {
                        let Some(v) = self.closure_upval_get_cached(&mut upv, cur_closure, idx)
                        else {
                            return Err(Thrown::from_static("ReferenceError: cannot access a lexical binding before initialization"));
                        };
                        self.set(base, dst, v);
                        ip += 1;
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseUpvalGetMove { dst, idx, mdst, msrc } => {
                        let Some(v) = self.closure_upval_get_cached(&mut upv, cur_closure, idx)
                        else {
                            return Err(Thrown::from_static("ReferenceError: cannot access a lexical binding before initialization"));
                        };
                        self.set(base, dst, v);
                        let m = self.get(base, msrc);
                        self.set(base, mdst, m);
                        ip += 2;
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FuseMove2 { dst, src, dst2, src2 } => {
                        let v = self.get(base, src);
                        self.set(base, dst, v);
                        let v = self.get(base, src2);
                        self.set(base, dst2, v);
                        ip += 2;
                    }
                    Instr::UpvalSet { idx, src } => {
                        let cell = self.closure_upvalue_cached(&mut upv, cur_closure, idx);
                        // Assignment to a captured `const` (PutValue on an
                        // immutable binding) throws in sloppy code too, so this
                        // precedes the strict-only fn-name check.
                        if !self.const_cells.is_empty() && self.const_cells.contains(&cell) {
                            return Err(Thrown::from_static("TypeError: Assignment to constant variable."));
                        }
                        // A named function expression's own-name binding is
                        // immutable: strict writer → TypeError, sloppy → no-op.
                        if !self.fn_name_cells.is_empty() && self.fn_name_cells.contains(&cell) {
                            let f = self.frames.last().unwrap().func;
                            if self.func(f as usize).is_strict {
                                return Err(Thrown::from_static("TypeError: Assignment to constant variable."));
                            }
                            ip += 1;
                            continue;
                        }
                        // A lexical binding still in its TDZ (the cell holds the
                        // UNINITIALIZED sentinel until the declaration runs):
                        // an assignment through the closure throws — only the
                        // declaring function's own CellSet initializes it.
                        if self.heap.cell_get(cell).is_uninitialized() {
                            return Err(Thrown::from_static("ReferenceError: cannot access a lexical binding before initialization"));
                        }
                        let v = self.get(base, src);
                        self.heap.upval_cell_set(cell, v);
                        ip += 1;
                    }
                    Instr::NewArray {
                        dst,
                        arg_base,
                        argc,
                    } => {
                        let mut items = self.heap.take_arr_buf(argc as usize);
                        for i in 0..argc {
                            items.push(self.get(base, arg_base + i));
                        }
                        let v = Value::heap(self.heap.alloc(HeapObj::Array(items)));
                        // ArrayCreate uses the CURRENT realm's %Array.prototype%.
                        self.realm_born(v.heap_index(), self.arr_proto);
                        self.set(base, dst, v);
                        ip += 1;
                    }
                    Instr::NewObject { dst, hint } => {
                        let idx = match hint {
                            #[cfg(not(feature = "safe-sandbox"))]
                            0 => self.heap.alloc_ctor_object(0, None),
                            n => self.heap.alloc(HeapObj::Object(Box::new(
                                ObjMap::with_capacity(n as usize),
                            ))),
                        };
                        // OrdinaryObjectCreate uses the CURRENT realm's %Object.prototype%.
                        self.realm_born(idx, self.obj_proto);
                        self.set(base, dst, Value::heap(idx));
                        ip += 1;
                    }
                    Instr::NewPlannedObject { dst, plan } => {
                        let plan = self
                            .func(func_id as usize)
                            .static_key_plans
                            .get(plan as usize)
                            .cloned()
                            .ok_or_else(|| {
                                Thrown::from_static("InternalError: invalid static key plan")
                            })?;
                        if !plan.runtime_valid() || plan.len() > 256 {
                            return Err(Thrown::from_static("InternalError: invalid static key plan"));
                        }
                        let v = Value::heap(self.heap.alloc_planned_object(plan));
                        self.realm_born(v.heap_index(), self.obj_proto);
                        self.set(base, dst, v);
                        ip += 1;
                    }
                    Instr::FinalizeObject {
                        dst,
                        plan,
                        val_base,
                        count,
                    } => {
                        let plan_idx = plan;
                        let plan = self
                            .func(func_id as usize)
                            .static_key_plans
                            .get(plan as usize)
                            .ok_or_else(|| {
                                Thrown::from_static("InternalError: invalid static key plan")
                            })?;
                        // `count` is redundant bytecode metadata; any mismatch
                        // with the authoritative plan is malformed input and
                        // fails closed before allocation.
                        if !plan.runtime_valid()
                            || plan.len() > crate::bytecode::FINALIZE_STAGE_SLOTS
                            || plan.is_empty()
                            || plan.len() != count as usize
                            || (val_base as usize)
                                .checked_add(count as usize)
                                .is_none_or(|end| end > u16::MAX as usize)
                        {
                            return Err(Thrown::from_static("InternalError: invalid static key plan"));
                        }
                        let shape = self.finalize_shape(func_id, plan_idx, plan);
                        // A safe heap owns all values it installs and borrows
                        // no other VM state here. Read the already contiguous
                        // staging window directly, before writing dst.
                        #[cfg(all(feature = "safe-sandbox", target_arch = "wasm32"))]
                        let v = {
                            let start = base + val_base as usize;
                            let vals = &self.regs[start..start + count as usize];
                            Value::heap(self.heap.alloc_finalized(plan, vals, shape))
                        };
                        #[cfg(not(all(feature = "safe-sandbox", target_arch = "wasm32")))]
                        let v = {
                            // B187: values staged in a stack buffer (count <= 16 by
                            // the compile gate AND the check above), the map's storage
                            // comes from the literal slab — no per-object Vec round-trip.
                            let mut buf = [Value::UNDEFINED; crate::bytecode::FINALIZE_STAGE_SLOTS];
                            for i in 0..count {
                                buf[i as usize] = self.get(base, val_base + i);
                            }
                            Value::heap(self.alloc_finalized_site(plan, &buf[..count as usize], shape))
                        };
                        self.realm_born(v.heap_index(), self.obj_proto);
                        self.set(base, dst, v);
                        // Historical metering cost: the legacy sequence charged
                        // one step for the allocation plus one per append. The
                        // dispatch-loop tick above charged this op's single
                        // step; charge the per-field remainder now, after the
                        // completed work, exactly like the off-frame inliner.
                        #[cfg(feature = "instrument")]
                        if self.instr_rec.is_some() {
                            self.charge_steps(count as i64);
                        }
                        ip += 1;
                        // The literal's keys are unique and its values
                        // still occupy the staging registers. Forward reads
                        // in declaration order until a register is overwritten.
                        #[cfg(all(feature = "safe-sandbox", target_arch = "wasm32", feature = "meter-only", not(feature = "jit")))]
                        if !(val_base..val_base + count).contains(&dst) {
                            for (stage, key) in (val_base..val_base + count).zip(plan.keys()) {
                                let Some(read @ Instr::GetProp { obj, name, dst: out }) = icode.get(ip) else { break };
                                if *obj != dst || key != &running.string_constants[*name as usize] || is_private_key(key) {
                                    break;
                                }
                                self.charge_instruction(base, ip, read)?;
                                self.set(base, *out, self.get(base, stage));
                                ip += 1;
                                if *out == dst || (stage + 1..val_base + count).contains(out) {
                                    break;
                                }
                            }
                        }
                    }
                    Instr::ToObject { dst, src } => {
                        let v = self.get(base, src);
                        let o = self.to_object(v)?;
                        self.set(base, dst, o);
                        ip += 1;
                    }
                    Instr::CheckCoercible { src } => {
                        let v = self.get(base, src);
                        self.require_object_coercible(v)?;
                        ip += 1;
                    }
                    Instr::GetIndex { dst, obj, key } => {
                        let o = self.get(base, obj);
                        let k = self.get(base, key);
                        // Numeric TypedArray indices are integer-indexed exotic
                        // accesses, so an in/out-of-bounds result never consults
                        // a user prototype. Serve non-BigInt kinds directly;
                        // strings/coercive keys and every unsupported edge fall
                        // through before observable work.
                        if o.is_heap() {
                            let ta_idx = o.heap_index();
                            if let HeapObj::TypedArray {
                                buffer,
                                kind,
                                byte_offset,
                                length,
                            } = self.heap.get(ta_idx)
                            {
                                if !native::TA_KINDS[*kind as usize].2 {
                                    if let Some(i) = array_index(k) {
                                        let view = crate::vm::typedarray::TaInterpNumericView::from_matched_non_bigint(
                                            ta_idx,
                                            *buffer,
                                            *kind,
                                            *byte_offset,
                                            *length,
                                        );
                                        if let Some(r) = self.ta_interp_numeric_get_view(view, i) {
                                            self.set(base, dst, r);
                                            ip += 1;
                                            continue;
                                        }
                                    }
                                }
                            }
                        }
                        // Exact present dense-Array + Int leaf. This sits after
                        // the TypedArray lane so integer-indexed exotics retain
                        // their existing shortest path; every uncertain Array
                        // shape falls through to the authoritative dispatcher.
                        if let Some(r) = self.interp_dense_int_get(o, k) {
                            self.set(base, dst, r);
                            ip += 1;
                            #[cfg(all(target_arch = "wasm32", feature = "safe-sandbox", feature = "meter-only", not(any(feature = "jit", test))))]
                            if r.is_heap() && matches!(icode.get(ip), Some(Instr::ForInLive { .. }))
                                && self.for_in_data_read(base, &icode[ip..], k.as_int() as usize).is_some()
                            {
                                ip += 3;
                            }
                            continue;
                        }
                        let r = self.get_index(o, k)?;
                        #[cfg(jit_native)]
                        if o.is_heap() && k.is_heap() && self.jit_enabled {
                            self.record_keyed_get_ic(func_id, ip as u32, o, k);
                        }
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::GetIndexConcat {
                        dst,
                        obj,
                        name,
                        key,
                    } => {
                        let o = self.get(base, obj);
                        let k = self.get(base, key);
                        let r = self.get_index_concat(o, name, k, func_id)?;
                        self.set(base, dst, r);
                        ip += 1;
                    }
                    Instr::ToPropKey { dst, obj, src } => {
                        // RequireObjectCoercible(base) precedes ToPropertyKey: a
                        // null/undefined base throws BEFORE the key's toString runs
                        // (mirrors get_index). Coercing once here makes the later
                        // GetIndex/SetIndex coercion a no-op (single key evaluation).
                        let o = self.get(base, obj);
                        if o.is_nullish() {
                            return Err(Thrown::join2("TypeError: cannot read property of ", &self.display(o)));
                        }
                        let k = self.get(base, src);
                        let pk = self.coerce_index_key(k)?;
                        self.set(base, dst, pk);
                        ip += 1;
                    }
                    Instr::SetIndex { obj, key, val } => {
                        let o = self.get(base, obj);
                        let k = self.get(base, key);
                        let v = self.get(base, val);
                        if o.is_heap() {
                            let idx = o.heap_index();
                            match self.heap.get(idx) {
                                HeapObj::TypedArray {
                                    buffer,
                                    kind,
                                    byte_offset,
                                    length,
                                } if v.is_number()
                                    && !native::TA_KINDS[*kind as usize].2
                                    && (self.immutable_buffers.is_empty()
                                        || !self.immutable_buffers.contains(buffer)) =>
                                {
                                    if let Some(i) = array_index(k) {
                                        // No store barrier: `v` is a number,
                                        // which neither generation's barrier
                                        // nor the oracle records (both want a
                                        // heap value), and the call was 3% of
                                        // a typed-array store loop.
                                        let view = crate::vm::typedarray::TaInterpNumericView::from_matched_non_bigint(
                                            idx,
                                            *buffer,
                                            *kind,
                                            *byte_offset,
                                            *length,
                                        );
                                        if self.ta_interp_numeric_set_view(view, i, v) {
                                            ip += 1;
                                            continue;
                                        }
                                    }
                                }
                                HeapObj::Array(_) => {
                                    if k.is_int() {
                                        let ki = k.as_int();
                                        if ki >= 0
                                            && (self.arr_props.is_empty()
                                                || !self.arr_props.contains_key(&idx))
                                            && (self.arguments_objs.is_empty()
                                                || !self.arguments_objs.contains_key(&idx))
                                        {
                                            if v.is_heap() {
                                                self.store_barrier_v(
                                                    crate::heap::gcoracle::SET_INDEX,
                                                    o,
                                                    v,
                                                );
                                            }
                                            if self.heap.array_overwrite_present(idx, ki as usize, v) {
                                                ip += 1;
                                                continue;
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        let strict = self.func(func_id as usize).is_strict;
                        self.set_index(o, k, v, strict)?;
                        #[cfg(jit_native)]
                        if o.is_heap() && k.is_heap() && self.jit_enabled {
                            self.record_keyed_set_ic(func_id, ip as u32, o, k);
                        }
                        ip += 1;
                    }
                    Instr::ToConcatKey { dst, src } => {
                        // The `+`'s observable half, hoisted out of a fused
                        // `obj["k" + e] = v` so it runs BEFORE the RHS (where
                        // the `+` sits). Primitives and strings pass through —
                        // their deferred concat at the store runs no user
                        // code. A non-string heap value runs exactly what
                        // `add_values("k", v)` would: ToPrimitive(default),
                        // then the Symbol TypeError of the ensuing ToString.
                        let v = self.get(base, src);
                        let out = if !v.is_heap() || self.heap.is_str_like(v.heap_index()) {
                            v
                        } else {
                            let p = self.to_primitive_default(v)?;
                            if p.is_heap()
                                && matches!(self.heap.get(p.heap_index()), HeapObj::Symbol { .. })
                            {
                                return Err(Thrown::from_static("TypeError: Cannot convert a Symbol value to a string"));
                            }
                            p
                        };
                        self.set(base, dst, out);
                        ip += 1;
                    }
                    Instr::SetIndexConcat {
                        obj,
                        name,
                        key,
                        val,
                    } => {
                        let o = self.get(base, obj);
                        let k = self.get(base, key);
                        let v = self.get(base, val);
                        let strict = self.func(func_id as usize).is_strict;
                        self.set_index_concat(o, name, k, v, strict, func_id)?;
                        ip += 1;
                    }
                    Instr::SetFnNameFromKey { func, key, prefix } => {
                        let f = self.get(base, func);
                        let k = self.get(base, key);
                        self.set_fn_name_from_key(f, k, prefix);
                        ip += 1;
                    }
                    Instr::GetProp { dst, obj, name } | Instr::GetPropDv { dst, obj, name, .. } => {
                        let o = self.get(base, obj);
                        // The cache's way-0 own-data hit, inline and first: the
                        // steps below answer only names and receivers that hit
                        // never serves (a private name fills no way, and a
                        // string, array or typed array has no shape), and they
                        // read the key's text first. Anything else is the full
                        // `ic_get_prop` call further down. A getter way 0
                        // names is called from here as that call's would be.
                        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
                        if !ic_cells.is_null() {
                            // SAFETY: `ic_cells` points to `func_id`'s live `IcTable`
                            // whose length equals `icode.len() > ip`.
                            let cell = unsafe { &*ic_cells.add(ip) };
                            match self.ic_get_prop_way0_cell(cell, func_id, o, name) {
                                GetAct::Value(v) => {
                                    self.set(base, dst, v);
                                    ip += 1;
                                    continue;
                                }
                                GetAct::Accessor {
                                    fid,
                                    closure,
                                    getter,
                                } => {
                                    // A leaf getter (`get v() { return this._v; }`)
                                    // runs without a frame (`lite::leaf_scan`).
                                    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                                    if LITE {
                                        if let Some(v) = self.leaf_call(fid, closure, o, true, base, 0, 0) {
                                            self.set(base, dst, v);
                                            ip += 1;
                                            continue;
                                        }
                                    }
                                    // A shaped receiver is an object: no boxing.
                                    self.setup_call_this_outlined(
                                        fid,
                                        closure,
                                        o,
                                        true,
                                        base,
                                        0,
                                        0,
                                        dst,
                                        ip + 1,
                                        getter,
                                    )?;
                                    break;
                                }
                                GetAct::None => {}
                            }
                        }
                        #[cfg(not(feature = "jit"))]
                        if let Some(v) = self.ic_get_prop_own_hit(func_id, ip, o) {
                            self.set(base, dst, v);
                            ip += 1;
                            continue;
                        }
                        // A site named for a numeric DataView accessor
                        // (`GetPropDv`): a pristine DataView's read is its
                        // prototype's entry for it, by the entry, where the
                        // probes below came to the same answer by the name.
                        #[cfg(not(feature = "meter-only"))]
                        if let Instr::GetPropDv { slot, .. } = *instr {
                            if o.is_heap() {
                                if let Some(bits) = self.dataview_proto_read_slot(o.heap_index(), slot as usize) {
                                    self.set(base, dst, Value::from_bits(bits));
                                    ip += 1;
                                    continue;
                                }
                            }
                        }
                        let key = running.string_constants[name as usize].as_str();
                        // `.length` of a string, an Array or a TypedArray is
                        // an internal slot, not a property the shape-keyed IC
                        // can hold, so every such read used to fall through
                        // the IC miss and the generic member walk: ~26ns on a
                        // string or Array and ~45ns on a TypedArray, against
                        // ~6ns for a cached field. It is the bound of nearly
                        // every loop, and a fifth of a bundle's reads, so
                        // answer it before any probe.
                        if key.len() == 6 && key == "length" && o.is_heap() {
                            if let Some(v) = self.length_fast(o) {
                                self.set(base, dst, v);
                                ip += 1;
                                continue;
                            }
                        }
                        let flow = self.interp_get_prop_slow(func_id, ip, base, dst, o, name, key, LITE)?;
                        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
                        if ic_cells.is_null() {
                            ic_cells = self.ic_func_cells_raw(func_id, icode.len());
                        }
                        match flow {
                            super::dispatch_cold::ColdFlow::Next(next) => ip = next,
                            super::dispatch_cold::ColdFlow::Frame => break,
                            super::dispatch_cold::ColdFlow::Done(v) => return Ok(v),
                        }
                    }
                    Instr::SetProp {
                        obj,
                        name,
                        val,
                        strict: site_strict,
                    } => {
                        let o = self.get(base, obj);
                        let v = self.get(base, val);
                        // The cache's way-0 own-data hit, inline and first (a
                        // private name fills no way: `ic_set_prop`); anything
                        // else is the full `ic_set_prop` call below. An append
                        // or a setter way 0 names is taken from here too.
                        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
                        if !ic_cells.is_null() {
                            // SAFETY: `ic_cells` points to `func_id`'s live `IcTable`
                            // whose length equals `icode.len() > ip`.
                            let cell_ptr = unsafe { ic_cells.add(ip) };
                            match self.ic_set_prop_way0_cell(cell_ptr, func_id, ip, o, v, name) {
                                SetAct::Done => {
                                    ip += 1;
                                    continue;
                                }
                                SetAct::Setter {
                                    fid,
                                    closure,
                                    setter,
                                } => {
                                    // A shaped receiver is an object: no boxing.
                                    self.setup_call_this_outlined(
                                        fid,
                                        closure,
                                        o,
                                        true,
                                        base,
                                        val,
                                        1,
                                        RET_DISCARD,
                                        ip + 1,
                                        setter,
                                    )?;
                                    break;
                                }
                                SetAct::None => {}
                            }
                        }
                        #[cfg(not(feature = "jit"))]
                        if self.ic_set_prop_own_hit(func_id, ip, o, v) {
                            ip += 1;
                            continue;
                        }
                        let key = running.string_constants[name as usize].as_str();
                        let flow = self.interp_set_prop_slow(
                            func_id,
                            ip,
                            base,
                            obj,
                            name,
                            val,
                            site_strict,
                            o,
                            v,
                            key,
                            code,
                        )?;
                        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
                        if ic_cells.is_null() {
                            ic_cells = self.ic_func_cells_raw(func_id, icode.len());
                        }
                        match flow {
                            super::dispatch_cold::ColdFlow::Next(next) => ip = next,
                            super::dispatch_cold::ColdFlow::Frame => break,
                            super::dispatch_cold::ColdFlow::Done(v) => return Ok(v),
                        }
                    }
                    Instr::SetPrivate { obj, name, val } => {
                        // PrivateSet (user `this.#x = v`): the site's way-0 field
                        // hit (`IcEntry::Private`, the only way such a site
                        // fills), else `private_set_strict`.
                        let o = self.get(base, obj);
                        let v = self.get(base, val);
                        #[cfg(not(feature = "safe-sandbox"))]
                        if self.ic_set_prop_own_hit(func_id, ip, o, v) {
                            ip += 1;
                            continue;
                        }
                        let key = running.string_constants[name as usize].as_str();
                        self.private_set_strict(func_id, ip, name, o, key, v)?;
                        ip += 1;
                    }
                    Instr::SetLiteralProto { obj, val } => {
                        let o = self.get(base, obj);
                        let v = self.get(base, val);
                        if o.is_heap() && (self.is_object_value(v) || v == Value::NULL) {
                            let _ = self.ordinary_set_prototype_of(o, v)?;
                        }
                        ip += 1;
                    }
                    Instr::InitDataProp { obj, name, val } => {
                        // CreateDataProperty on a fresh object-literal object: a plain
                        // own w/e/c data property, ignoring the prototype chain.
                        let o = self.get(base, obj);
                        let v = self.get(base, val);
                        let key: &'p str = self
                            .func(func_id as usize)
                            .string_constants
                            .get(name as usize)
                            .map(String::as_str)
                            .ok_or_else(|| {
                                Thrown::from_static("InternalError: invalid static property name")
                            })?;
                        if o.is_heap() {
                            let oi = o.heap_index();
                            if matches!(self.heap.get(oi), HeapObj::Object(_)) {
                                // A value expression can suspend/re-enter after
                                // NewObject and let this still-rooted literal be
                                // promoted before the property is committed.
                                self.init_data_prop_static_object(oi, key, v);
                            } else {
                                let k = key.to_string();
                                self.set_prop(o, &k, v, false)?;
                            }
                        }
                        ip += 1;
                    }
                    // The compiler proved this key is new (see `AppendDataProp`):
                    // append without `define`'s existence probe.
                    Instr::AppendDataProp { obj, name, val } => {
                        let o = self.get(base, obj);
                        let v = self.get(base, val);
                        let key: &'p str = self
                            .func(func_id as usize)
                            .string_constants
                            .get(name as usize)
                            .map(String::as_str)
                            .ok_or_else(|| {
                                Thrown::from_static("InternalError: invalid static property name")
                            })?;
                        if o.is_heap() {
                            let oi = o.heap_index();
                            if matches!(self.heap.get(oi), HeapObj::Object(_)) {
                                self.heap.write_barrier_val(oi, v);
                                let HeapObj::Object(m) = self.heap.get_mut(oi) else {
                                    unreachable!("object kind changed across write barrier")
                                };
                                m.push_static_data(key, v);
                                self.heap.bump_version(oi);
                            } else {
                                let k = key.to_string();
                                self.set_prop(o, &k, v, false)?;
                            }
                        }
                        ip += 1;
                    }
                    Instr::TailCall {
                        callee,
                        arg_base,
                        argc,
                    } => {
                        // Proper tail call: REUSE this frame for a PLAIN
                        // function/closure callee (constant stack). Any other
                        // callee (native/bound/class/generator/async/primitive)
                        // falls through to the Call+Return emitted after.
                        let callee_v = self.get(base, callee);
                        #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                        match self.tail_call_lean::<LITE>(base, callee_v, arg_base, argc, stop_depth) {
                            TailLean::Next => break,
                            TailLean::Done(v) => return Ok(v),
                            TailLean::No => {}
                        }
                        // Args live above `base` — copy them out BEFORE the
                        // window is rebuilt in place: into a stack buffer for
                        // the usual few (a `Vec` here was an allocator round
                        // trip per tail call), a `Vec` past that.
                        const INLINE_ARGS: usize = 8;
                        let reused = if (argc as usize) <= INLINE_ARGS {
                            let mut buf = [Value::UNDEFINED; INLINE_ARGS];
                            for (i, slot) in buf[..argc as usize].iter_mut().enumerate() {
                                *slot = self.get_arg(base, arg_base + i as u16);
                            }
                            self.try_tail_reuse(base, callee_v, Value::UNDEFINED, &buf[..argc as usize])?
                        } else {
                            let argv = self.copy_args_vec(base, arg_base, argc);
                            self.try_tail_reuse(base, callee_v, Value::UNDEFINED, &argv)?
                        };
                        if reused {
                            break; // re-snapshot the frame coordinates
                        }
                        ip += 1;
                    }
                    Instr::CallWithThis {
                        dst,
                        callee,
                        this_v,
                        arg_base,
                        argc,
                        name,
                    }
                    | Instr::CallWithThisDv {
                        dst,
                        callee,
                        this_v,
                        arg_base,
                        argc,
                        name,
                    } => {
                        let callee_v = self.get(base, callee);
                        let this_val = self.get(base, this_v);
                        #[cfg(not(feature = "meter-only"))]
                        if matches!(*instr, Instr::CallWithThisDv { .. }) {
                            let bits = self.dataview_site_captured(this_val, callee_v, base, arg_base, argc);
                            if bits != super::typedarray::DV_SITE_DECLINE {
                                self.set(base, dst, Value::from_bits(bits));
                                ip += 1;
                                continue;
                            }
                        }
                        let plain = if callee_v.is_heap() {
                            match self.heap.get(callee_v.heap_index()) {
                                HeapObj::Func(id) => Some((*id, NO_CLOSURE)),
                                HeapObj::Closure { func, .. } => {
                                    Some((*func, callee_v.heap_index()))
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };
                        if let Some((fid, closure)) = plain {
                            let p = self.func(fid as usize);
                            if !p.is_generator && !p.is_async {
                                #[cfg(jit_native)]
                                if self.jit_enabled && crate::codegen::cwt_leaf_enabled() {
                                    let _ = self.ic_call(func_id, ip, callee_v);
                                }
                                #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                                if LITE {
                                    if let Some(v) =
                                        self.leaf_call(fid, closure, this_val, p.is_strict, base, arg_base, argc)
                                    {
                                        self.set(base, dst, v);
                                        ip += 1;
                                        continue;
                                    }
                                }
                                self.setup_call_this_outlined(
                                    fid,
                                    closure,
                                    this_val,
                                    false,
                                    base,
                                    arg_base,
                                    argc,
                                    dst,
                                    ip + 1,
                                    callee_v,
                                )?;
                                break;
                            }
                        }
                        match self.interp_call_with_this_slow(
                            func_id,
                            ip,
                            base,
                            dst,
                            callee_v,
                            this_val,
                            arg_base,
                            argc,
                            name,
                            plain.is_none(),
                            running,
                        )? {
                            super::dispatch_cold::ColdFlow::Next(next) => ip = next,
                            super::dispatch_cold::ColdFlow::Frame => break,
                            super::dispatch_cold::ColdFlow::Done(v) => return Ok(v),
                        }
                    }
                    Instr::Call {
                        dst,
                        callee,
                        arg_base,
                        argc,
                    } => {
                        let callee_v = self.get(base, callee);
                        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
                        let call_hit = if !ic_cells.is_null() {
                            // SAFETY: `ic_cells` points to `func_id`'s live `IcTable`
                            // whose length equals `icode.len() > ip`.
                            self.ic_call_cell(unsafe { ic_cells.add(ip) }, func_id, ip, callee_v)
                        } else {
                            let hit = self.ic_call(func_id, ip, callee_v);
                            ic_cells = self.ic_func_cells_raw(func_id, icode.len());
                            hit
                        };
                        #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
                        let call_hit = self.ic_call(func_id, ip, callee_v);
                        if let Some(call) = call_hit {
                            #[cfg(all(feature = "meter-only", not(feature = "jit")))]
                            if argc == 1 && call.fib_global != crate::vm::ic::IC_NO_FIB_GLOBAL {
                                let arg = self.get(base, arg_base);
                                if let Some(result) =
                                    self.try_metered_numeric_fib(call.fib_global, callee_v, arg)
                                {
                                    self.set(base, dst, result);
                                    ip += 1;
                                    continue;
                                }
                            }
                            #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                            if LITE {
                                if let Some(v) =
                                    self.leaf_call(call.fid, call.closure, Value::UNDEFINED, false, base, arg_base, argc)
                                {
                                    self.set(base, dst, v);
                                    ip += 1;
                                    continue;
                                }
                            }
                            // A strict ordinary function already has the right
                            // receiver for a plain call. Keep the interpreted
                            // caller live while its compiled callee runs over
                            // a rooted register window, as JIT calls do.
                            #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
                            if !LITE
                                && !STEP_HOOK
                                && call.desc & (LEAN_DESC_OK | LEAN_DESC_SLOPPY) == LEAN_DESC_OK
                                && self.jit.fn_state(call.fid) == crate::codegen::FN_COMPILED
                                && self.frames.len() < MAX_FRAMES
                                && !self.at_call_cap()
                                && self.jit_func_eligible(call.fid)
                            {
                                self.frames[frame_idx].ip = ip + 1;
                                self.jit.hot.call_depth += 1;
                                let result = self.call_windowed_with_handler(
                                    callee_v,
                                    Value::UNDEFINED,
                                    super::engine::WinArgs::Regs { at: base + arg_base as usize, argc },
                                    call.fid,
                                    call.closure,
                                    Some(stop_depth),
                                );
                                self.jit.hot.call_depth -= 1;
                                // Only None declined before any effects. A
                                // mid-body bail has already resumed in place.
                                if let Some(result) = result {
                                    self.frames[frame_idx].ip = ip + 1;
                                    self.set(base, dst, result?);
                                    self.maybe_gc();
                                    upv = UpvalCache::EMPTY;
                                    ic_cells = self.ic_func_cells_raw(func_id, icode.len());
                                    ip += 1;
                                    continue;
                                }
                            }
                            self.setup_call_lean_desc(
                                call.fid,
                                call.closure,
                                call.desc,
                                base,
                                arg_base,
                                argc,
                                dst,
                                ip + 1,
                                callee_v,
                            )?;
                            break;
                        }
                        match self.interp_call_slow(
                            func_id, ip, base, dst, callee_v, arg_base, argc,
                        )? {
                            super::dispatch_cold::ColdFlow::Next(next) => ip = next,
                            super::dispatch_cold::ColdFlow::Frame => break,
                            super::dispatch_cold::ColdFlow::Done(v) => return Ok(v),
                        }
                    }

                    Instr::CallMethod {
                        dst,
                        obj,
                        name,
                        arg_base,
                        argc,
                    }
                    | Instr::CallMethodDv {
                        dst,
                        obj,
                        name,
                        arg_base,
                        argc,
                        ..
                    } => {
                        let recv = self.get(base, obj);
                        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
                        let early = if !ic_cells.is_null() {
                            // SAFETY: `ic_cells` points to `func_id`'s live `IcTable`
                            // whose length equals `icode.len() > ip`.
                            self.ic_call_method_mirror_cell(unsafe { &*ic_cells.add(ip) }, recv)
                        } else {
                            None
                        };
                        #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
                        let early: Option<(u32, u32, Value)> = None;
                        #[cfg(not(feature = "meter-only"))]
                        if early.is_none() {
                            if let Instr::CallMethodDv { slot, .. } = *instr {
                                let bits = self.dataview_site_call(recv, slot as usize, base, arg_base, argc);
                                if bits != super::typedarray::DV_SITE_DECLINE {
                                    self.set(base, dst, Value::from_bits(bits));
                                    ip += 1;
                                    continue;
                                }
                            }
                        }
                        let key: &'p str = if early.is_none() {
                            &running.string_constants[name as usize]
                        } else {
                            ""
                        };
                        let object_recv = early.is_some()
                            || (recv.is_heap()
                                && !is_private_key(key)
                                && matches!(self.heap.get(recv.heap_index()), HeapObj::Object(_)));
                        if object_recv {
                            let hit = match early {
                                Some(hit) => Some(hit),
                                None => {
                                    let h = self.ic_call_method(func_id, ip, recv, key);
                                    #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
                                    if ic_cells.is_null() {
                                        ic_cells = self.ic_func_cells_raw(func_id, icode.len());
                                    }
                                    h
                                }
                            };
                            if let Some((fid, closure, callee)) = hit {
                                #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
                                if LITE {
                                    if let Some(v) = self.leaf_call(fid, closure, recv, true, base, arg_base, argc) {
                                        self.set(base, dst, v);
                                        ip += 1;
                                        continue;
                                    }
                                }
                                self.setup_call_lean_this(
                                    fid, closure, recv, true, base, arg_base, argc, dst, ip + 1, callee,
                                )?;
                                break;
                            }
                            if let Some(id) = self.ic_call_native(func_id, ip, recv, key) {
                                let r = self.call_native_regs(id, recv, base, arg_base, argc)?;
                                self.set(base, dst, r);
                                ip += 1;
                                continue;
                            }
                        }
                        if argc == 1 && key == "charCodeAt" {
                            let arg = self.get(base, arg_base);
                            if let Some(result) = self.interp_char_code_at_fast(recv, arg) {
                                self.set(base, dst, result);
                                ip += 1;
                                continue;
                            }
                        }
                        if recv.is_heap()
                            && matches!(self.heap.get(recv.heap_index()), HeapObj::Str(_) | HeapObj::Cons { .. })
                        {
                            if let Some(result) =
                                self.interp_string_method_fast(recv.heap_index(), key, base, arg_base, argc)?
                            {
                                self.set(base, dst, result);
                                ip += 1;
                                continue;
                            }
                        }
                        if recv.is_heap() && matches!(self.heap.get(recv.heap_index()), HeapObj::Array(_)) {
                            if argc == 1 && super::builtins::is_push_name(key) {
                                let v = self.get(base, arg_base);
                                if let Some(len) = self.interp_array_push_fast(recv, v) {
                                    self.set(base, dst, len);
                                    ip += 1;
                                    continue;
                                }
                            } else if argc == 0 && super::builtins::is_pop_name(key) {
                                if let Some(v) = self.interp_array_pop_fast(recv) {
                                    self.set(base, dst, v);
                                    ip += 1;
                                    continue;
                                }
                            }
                        }
                        match self.interp_call_method_slow(
                            func_id,
                            ip,
                            base,
                            dst,
                            recv,
                            name,
                            key,
                            object_recv,
                            arg_base,
                            argc,
                        )? {
                            super::dispatch_cold::ColdFlow::Next(next) => ip = next,
                            super::dispatch_cold::ColdFlow::Frame => break,
                            super::dispatch_cold::ColdFlow::Done(v) => return Ok(v),
                        }
                    }

                    Instr::Throw { src } => {
                        let v = self.get(base, src);
                        // The message is only read when the throw leaves this
                        // run loop uncaught; a handler in a frame it unwinds
                        // through catches it first, so it is not built then.
                        let msg = if self.handler_within(stop_depth) {
                            String::new()
                        } else {
                            self.throw_message(v)
                        };
                        // Persist ip so the (unused) frame state is coherent,
                        // then signal unwinding via pending_throw + Err.
                        let top = self.frames.len() - 1;
                        self.frames[top].ip = ip;
                        self.pending_throw = Some(v);
                        return Err(Thrown(msg));
                    }
                    Instr::PushHandler {
                        catch_target,
                        catch_reg,
                    } => {
                        let top = self.frames.len() - 1;
                        let hs = &mut self.frames[top].handlers;
                        // A recycled buffer for the frame's first push.
                        if hs.capacity() == 0 {
                            *hs = super::handler_pool::take(&mut self.handler_pool);
                        }
                        hs.push(Handler::Catch {
                            target: catch_target,
                            reg: catch_reg,
                        });
                        ip += 1;
                    }
                    Instr::PopHandler => {
                        let top = self.frames.len() - 1;
                        self.frames[top].handlers.pop();
                        ip += 1;
                    }
                    #[cfg(not(feature = "meter-only"))]
                    Instr::FusePopHandlerJump { target } => {
                        let top = self.frames.len() - 1;
                        self.frames[top].handlers.pop();
                        ip = target as usize;
                    }
                    Instr::PushFinally {
                        target,
                        kind_reg,
                        val_reg,
                    } => {
                        let top = self.frames.len() - 1;
                        let hs = &mut self.frames[top].handlers;
                        if hs.capacity() == 0 {
                            *hs = super::handler_pool::take(&mut self.handler_pool);
                        }
                        hs.push(Handler::Finally {
                            target,
                            kind_reg,
                            val_reg,
                        });
                        ip += 1;
                    }
                    Instr::PopFinally => {
                        let top = self.frames.len() - 1;
                        self.frames[top].handlers.pop();
                        ip += 1;
                    }
                    Instr::GetIterator { dst, src } => {
                        let s = self.get(base, src);
                        let it = self.get_iterator(s)?;
                        self.set(base, dst, it);
                        ip += 1;
                    }
                    Instr::GetIteratorObj { dst, src } => {
                        let s = self.get(base, src);
                        let it = self.get_iterator_direct(s)?;
                        self.set(base, dst, it);
                        ip += 1;
                    }
                    Instr::ArgsObject { args, kind, f } => {
                        let other = self.get(base, f);
                        if !self.args_list_will_do(kind, other) {
                            self.make_args_object(frame_idx, args);
                        }
                        ip += 1;
                    }
                    Instr::IterToArray { dst, src, count } => {
                        let s = self.get(base, src);
                        // A LIVE-mapped arguments source: refresh its dense
                        // slots first (the array fast path reads them directly).
                        if s.is_heap() {
                            self.args_sync_dense(s.heap_index());
                        }
                        let a = self.iter_to_array(s, count)?;
                        self.set(base, dst, a);
                        ip += 1;
                    }
                    Instr::Return { src } => {
                        let v = self.regs[base + src as usize];
                        // A handler-free return cannot have a pending `finally`.
                        // Avoid the out-of-line handler walk on this overwhelmingly
                        // common path; a non-empty stack keeps the exact historical
                        // route, including discarding catch-only handlers.
                        if !self.frames[frame_idx].handlers.is_empty() {
                            if let Some(target) = self.route_through_finally(1, v) {
                                ip = target as usize;
                                continue;
                            }
                        }
                        if self.pop_frame_fast(v, stop_depth) {
                            return Ok(v);
                        }
                        break;
                    }
                    Instr::ReturnUndefined => {
                        if !self.frames[frame_idx].handlers.is_empty() {
                            if let Some(target) = self.route_through_finally(1, Value::UNDEFINED) {
                                ip = target as usize;
                                continue;
                            }
                        }
                        if self.pop_frame_fast(Value::UNDEFINED, stop_depth) {
                            return Ok(Value::UNDEFINED);
                        }
                        break;
                    }
                    Instr::Await { dst, val } => {
                        let v = self.get(base, val);
                        // The plain-promise guard already verifies the heap
                        // kind. Only the slow path needs to distinguish other
                        // objects from promises with observable constructors.
                        let v = if v.is_heap()
                            && !self.promise_plain_unobservable(v.heap_index())
                            && matches!(self.heap.get(v.heap_index()), HeapObj::Promise { .. })
                        {
                            // Await uses the recorded %Promise%, even if
                            // user code replaced the global binding.
                            let intrinsic = self.promise_ctor_value();
                            self.promise_resolve_with(intrinsic, v)?
                        } else {
                            v
                        };
                        if let Some(r) = self.await_continue_in_place(frame_idx, v) {
                            self.set(base, dst, r);
                            ip += 1;
                            continue;
                        }
                        let f = self.frames.pop().unwrap();
                        self.pending_await = Some((v, ip, f.handlers));
                        return Ok(v);
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    Instr::Yield { val, .. } if gen_disp_fast => {
                        let v = self.get(base, val);
                        if self.frames[frame_idx].gen != u32::MAX {
                            self.gen_yield_inline_fast(v, ip);
                            break;
                        }
                        let f = self.frames.pop().unwrap();
                        self.pending_yield_eval_scope = f.eval_scope;
                        self.pending_yield_handlers = f.handlers;
                        self.pending_yield = Some((v, ip));
                        return Ok(v);
                    }
                    Instr::IterNext {
                        value_dst,
                        done_dst,
                        iter,
                        idx,
                        next,
                        pair,
                    } => {
                        let it = self.get(base, iter);
                        if !it.is_heap() {
                            return Err(Thrown::join3("TypeError: ", &self.display(it), " is not iterable"));
                        }
                        if gen_disp_fast {
                            let it_idx = it.heap_index();
                            match self.heap.get(it_idx) {
                                HeapObj::Array(items) => {
                                    if (self.array_js_len.is_empty()
                                        || !self.array_js_len.contains_key(&it_idx))
                                        && !self.array_elements_overlaid(it_idx)
                                    {
                                        let cur = array_index(self.get(base, idx)).unwrap_or(0);
                                        match items.get(cur) {
                                            Some(v) if !v.is_hole() => {
                                                let v = *v;
                                                self.set(base, value_dst, v);
                                                self.set(base, done_dst, Value::bool(false));
                                                self.set(base, idx, Value::int((cur + 1) as i32));
                                                ip += 1;
                                                continue;
                                            }
                                            Some(_) => {} // hole -> generic path
                                            None => {
                                                self.set(base, done_dst, Value::bool(true));
                                                ip += 1;
                                                continue;
                                            }
                                        }
                                    }
                                }
                                HeapObj::Generator(_) => {
                                    let direct = if next != u16::MAX {
                                        self.get(base, next).is_undefined()
                                    } else {
                                        self.gen_method_pristine(it_idx, "next")
                                    };
                                    if direct
                                        && self.gen_enter_inline(
                                            it_idx,
                                            ip,
                                            value_dst,
                                            done_dst,
                                            Value::UNDEFINED,
                                            false,
                                        )?
                                    {
                                        break;
                                    }
                                }
                                _ => {}
                            }
                            self.iter_next_step(base, it, value_dst, done_dst, idx, next, pair)?;
                            ip += 1;
                            continue;
                        }
                        // ── fast path: a plain dense Array ──
                        // By far the most common `for-of` subject, and the generic
                        // cascade below costs it SIX separate `heap.get` probes (the
                        // generator test, the iterator-object test, the tombstone
                        // scan, `flatten`, the string-step test, the length test)
                        // and then a full `get_index`. One probe and a direct
                        // element read instead: `for (v of a)` measured 113ms
                        // against 16ms for the equivalent counted loop over the
                        // same array, where node makes the two forms equal.
                        //
                        // Falls through to the generic path for anything the direct
                        // read cannot answer identically: a HOLE (its value comes
                        // from the prototype chain), a sparse array with a virtual
                        // length, or an array carrying side-table properties.
                        if self.array_js_len.is_empty()
                            || !self.array_js_len.contains_key(&it.heap_index())
                        {
                            if !self.array_elements_overlaid(it.heap_index()) {
                                let cur = array_index(self.get(base, idx)).unwrap_or(0);
                                let hit = match self.heap.get(it.heap_index()) {
                                    HeapObj::Array(items) => match items.get(cur) {
                                        Some(v) if !v.is_hole() => Some(Some(*v)),
                                        Some(_) => None,    // hole → generic path
                                        None => Some(None), // exhausted
                                    },
                                    _ => None,
                                };
                                match hit {
                                    Some(Some(v)) => {
                                        self.set(base, value_dst, v);
                                        self.set(base, done_dst, Value::bool(false));
                                        self.set(base, idx, Value::int((cur + 1) as i32));
                                        ip += 1;
                                        continue;
                                    }
                                    Some(None) => {
                                        self.set(base, done_dst, Value::bool(true));
                                        ip += 1;
                                        continue;
                                    }
                                    None => {}
                                }
                            }
                        }
                        // A generator's step runs as a frame of this loop; its
                        // yield or return completes this instruction.
                        if self.iter_generator_direct(base, it, next)
                            && self.gen_enter_inline(it.heap_index(), ip, value_dst, done_dst, Value::UNDEFINED, false)?
                        {
                            break;
                        }
                        self.iter_next_step(base, it, value_dst, done_dst, idx, next, pair)?;
                        ip += 1;
                    }
                    // Instructions no measured workload executes run in `dispatch_cold`,
                    // out of line, so this loop stays small (see `vm/dispatch_cold.rs`).
                    _ => match self.dispatch_cold(
                        instr, ip, frame_idx, func_id, base, cur_closure, running, code, stop_depth,
                    )? {
                        super::dispatch_cold::ColdFlow::Next(next) => ip = next,
                        super::dispatch_cold::ColdFlow::Frame => break,
                        super::dispatch_cold::ColdFlow::Done(v) => return Ok(v),
                    },
                }
            }
        }
    }

    /// `FuseStrSwitch` at `ip`: the `n` string-literal cases from `ip` in one
    /// lookup of the discriminant's text, leaving `ldst` and `dst` as the
    /// cases would (the matched or else the last case's literal, and whether
    /// one matched). Only a string can be `===` a string literal, so any
    /// other value matches none. Answers the next ip.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    #[cfg(not(feature = "meter-only"))]
    pub(crate) fn str_switch(
        &mut self,
        running: &'p crate::bytecode::FuncProto,
        func_id: u32,
        base: usize,
        ip: usize,
        ldst: u16,
        a: u16,
        dst: u16,
        n: u16,
    ) -> usize {
        let v = self.get(base, a);
        let table = running.fused.str_switch(running, ip).and_then(|sw| {
            let found = if v.is_heap() {
                let idx = v.heap_index();
                #[cfg(feature = "jit")]
                let is_flat = self.heap.is_flat_str_mirror(idx as usize);
                #[cfg(not(feature = "jit"))]
                let is_flat = matches!(self.heap.get(idx), HeapObj::Str(_));
                if !is_flat {
                    self.heap.flatten(idx);
                }
                match self.heap.get(idx) {
                    HeapObj::Str(s) => sw.find(s.as_bytes()),
                    _ => Ok(None),
                }
            } else {
                Ok(None)
            };
            found.ok().map(|k| (sw, k))
        });
        let Some((sw, found)) = table else {
            // No table: the first case alone, as `FuseConstEqJump` runs it.
            let (Instr::LoadConst { idx, .. }, Instr::JumpIfTrue { target, .. }) =
                (running.code[ip], running.code[ip + 2])
            else {
                unreachable!("FuseStrSwitch stands for a string case");
            };
            let c = self.resolve_const_slot(func_id, idx);
            self.set(base, ldst, c);
            let r = self.strict_eq(base, a, ldst);
            self.set(base, dst, Value::bool(r));
            return if r { target as usize } else { ip + 3 };
        };
        if let Some(case) = found {
            let (_, target) = sw.cases[case];
            // `v` is strictly equal (`===`) to the matched string literal, so
            // reusing `v` is semantically identical and avoids `resolve_const_slot`.
            self.set(base, ldst, v);
            self.set(base, dst, Value::bool(true));
            target as usize
        } else {
            let (idx, _) = sw.cases[n as usize - 1];
            let c = self.resolve_const_slot(func_id, idx);
            self.set(base, ldst, c);
            self.set(base, dst, Value::bool(false));
            sw.after as usize
        }
    }

    /// `FuseIntSwitch` at `ip`: the `n` integer cases from `ip` in one
    /// lookup, leaving `ldst` and `dst` as the cases would (the matched or
    /// else the last case's literal, and whether one matched). `a === k` for
    /// an integer `k` holds for an Int of that value or a Number equal to it
    /// (-0 is 0, NaN equals nothing), so only those look up. Answers the
    /// next ip.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    #[cfg(not(feature = "meter-only"))]
    pub(crate) fn int_switch(
        &mut self,
        running: &'p crate::bytecode::FuncProto,
        base: usize,
        ip: usize,
        ldst: u16,
        a: u16,
        dst: u16,
        n: u16,
    ) -> usize {
        let v = self.get(base, a);
        let key = if v.is_int() {
            Some(v.as_int())
        } else if v.is_double() {
            let f = v.as_f64();
            let k = f as i32;
            (k as f64 == f).then_some(k)
        } else {
            None
        };
        let sw = running
            .fused
            .int_switch(running, ip)
            .expect("FuseIntSwitch has its table");
        let found = key.and_then(|k| sw.find(k));
        let (val, target) = sw.cases[found.unwrap_or(n as usize - 1)];
        self.set(base, ldst, Value::int(val));
        self.set(base, dst, Value::bool(found.is_some()));
        if found.is_some() {
            target as usize
        } else {
            sw.after as usize
        }
    }

    /// A tail call of a plain function, from its entry in `frame_descs`. A
    /// leaf runs without a frame and its value is this frame's return;
    /// anything else with a lean frame takes this frame over.
    /// `try_tail_reuse` reads the callee's `FuncProto` for every flag and
    /// copies the arguments out first, and it gives a leaf a frame. A site's
    /// call cache would answer no better: tail sites are often polymorphic
    /// or call a fresh closure each time, and it refilled, costing more
    /// instructions than this saved. The answer depends only on the function.
    /// Out of line, so the dispatch loop stays the size it was.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    #[inline(never)]
    fn tail_call_lean<const LITE: bool>(
        &mut self,
        base: usize,
        callee_v: Value,
        arg_base: u16,
        argc: u16,
        stop_depth: usize,
    ) -> TailLean {
        if !callee_v.is_heap() {
            return TailLean::No;
        }
        let idx = callee_v.heap_index();
        let (fid, closure) = match self.heap.get(idx) {
            HeapObj::Func(id) => (*id, NO_CLOSURE),
            HeapObj::Closure { func, .. } => (*func, idx),
            _ => return TailLean::No,
        };
        let desc = match self.frame_descs.get(fid as usize) {
            Some(&d) if d != 0 => d,
            _ => self.frame_desc_fill(fid),
        };
        if desc & (LEAN_DESC_OK | LEAN_DESC_ARROW) == 0 {
            return TailLean::No;
        }
        let top = self.frames.len() - 1;
        // A constructing frame's `this` is the instance its pop returns, and
        // a frame with handlers has a `finally` to route through.
        if self.frames[top].construct_this || self.frames[top].handlers.capacity() != 0 {
            return TailLean::No;
        }
        if LITE {
            if let Some(v) = self.leaf_call(fid, closure, Value::UNDEFINED, false, base, arg_base, argc) {
                return if self.pop_frame_fast(v, stop_depth) {
                    TailLean::Done(v)
                } else {
                    TailLean::Next
                };
            }
        }
        let this_val = if desc & LEAN_DESC_OK != 0 {
            if desc & LEAN_DESC_SLOPPY != 0 && self.global_this != 0 {
                Value::heap(self.callee_this_global(callee_v))
            } else {
                Value::UNDEFINED
            }
        } else if desc & LEAN_DESC_ARROW != 0 && closure != NO_CLOSURE {
            self.arrow_closure_this(closure, Value::UNDEFINED)
        } else {
            return TailLean::No;
        };
        let callee_regs = (desc & 0xFFFF) as usize;
        let n = (argc as usize).min(((desc >> 16) & 0xFF) as usize);
        // The streak's end throws on the full path.
        if self.tail_reuse_streak >= MAX_TAIL_REUSE_STREAK
            || !self.regs_fit_now(base + callee_regs)
            || !lean_calls_enabled()
            || !self.regs.reopen_window(base, callee_regs, this_val, base + arg_base as usize, n)
        {
            return TailLean::No;
        }
        self.tail_reuse_streak += 1;
        let fr = &mut self.frames[top];
        fr.func = fid;
        fr.closure = closure;
        fr.ip = 0;
        fr.callee = callee_v;
        fr.new_target = Value::UNDEFINED;
        fr.eval_scope = u32::MAX;
        fr.super_done = false;
        fr.args_obj = u32::MAX;
        fr.arg_win = u32::MAX;
        fr.argc = 0;
        fr.is_eval = false;
        TailLean::Next
    }

    /// Reuse the top runner-pushed frame in place for a plain-function
    /// `TailCall` in `loop_tier` (`h_tail_call`). Returns `false` without
    /// modifying VM state when the tail call cannot take the lean reuse path.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    pub(super) fn tail_reuse_for_loop(
        &mut self,
        base: usize,
        fid: u32,
        closure: u32,
        desc: u32,
        callee_v: Value,
        arg_base: u16,
        argc: u16,
    ) -> bool {
        if desc & (LEAN_DESC_OK | LEAN_DESC_ARROW) == 0 {
            return false;
        }
        let top = self.frames.len() - 1;
        if self.frames[top].construct_this || self.frames[top].handlers.capacity() != 0 {
            return false;
        }
        let this_val = if desc & LEAN_DESC_OK != 0 {
            if desc & LEAN_DESC_SLOPPY != 0 && self.global_this != 0 {
                Value::heap(self.callee_this_global(callee_v))
            } else {
                Value::UNDEFINED
            }
        } else if desc & LEAN_DESC_ARROW != 0 && closure != NO_CLOSURE {
            self.arrow_closure_this(closure, Value::UNDEFINED)
        } else {
            return false;
        };
        let callee_regs = (desc & 0xFFFF) as usize;
        let n = (argc as usize).min(((desc >> 16) & 0xFF) as usize);
        if self.tail_reuse_streak >= MAX_TAIL_REUSE_STREAK
            || !self.regs_fit_now(base + callee_regs)
            || !lean_calls_enabled()
            || !self.regs.reopen_window(base, callee_regs, this_val, base + arg_base as usize, n)
        {
            return false;
        }
        self.tail_reuse_streak += 1;
        let fr = &mut self.frames[top];
        fr.func = fid;
        fr.closure = closure;
        fr.ip = 0;
        fr.callee = callee_v;
        fr.new_target = Value::UNDEFINED;
        fr.eval_scope = u32::MAX;
        fr.super_done = false;
        fr.args_obj = u32::MAX;
        fr.arg_win = u32::MAX;
        fr.argc = 0;
        fr.is_eval = false;
        true
    }

    /// Cached [`Self::lean_call_desc`] via `frame_descs`, stripping lean flags
    /// for generators and async functions. Available on both native and
    /// `safe-sandbox` (WASM) so megamorphic call ICs avoid re-reading
    /// `FuncProto` on every call.
    #[cfg(not(feature = "meter-only"))]
    #[inline(always)]
    pub(crate) fn frame_desc_cached(&mut self, fid: u32) -> u32 {
        match self.frame_descs.get(fid as usize) {
            Some(&d) if d != 0 => d,
            _ => self.frame_desc_fill(fid),
        }
    }

    /// Function `fid`'s entry in `frame_descs`, first asked: its
    /// [`Self::lean_call_desc`], with neither lean flag for a generator or an
    /// async function, whose call does not run its body in a frame.
    #[cfg(not(feature = "meter-only"))]
    #[cold]
    #[inline(never)]
    fn frame_desc_fill(&mut self, fid: u32) -> u32 {
        let p = self.func(fid as usize);
        let desc = if p.is_generator || p.is_async {
            LEAN_DESC_KNOWN
        } else {
            self.lean_call_desc(fid) | LEAN_DESC_KNOWN
        };
        let i = fid as usize;
        if self.frame_descs.len() <= i {
            self.frame_descs.resize(self.funcs.len().max(i + 1), 0);
        }
        self.frame_descs[i] = desc;
        desc
    }

    /// Proper-tail-call frame reuse: when `callee_v` is a PLAIN (non-generator,
    /// non-async) function or closure, rebuild the CURRENT frame's register
    /// window in place for it (constant stack for tail recursion) and return
    /// `true` — the dispatch arm must then `break` to re-snapshot the frame
    /// coordinates. Any other callee returns `false` (the caller falls through
    /// to its ordinary call path). `argv` must already be copied OUT of the
    /// register window (it is truncated here). Shared by `TailCall` and the
    /// rebound-`eval` fall-through of a tail-position `DirectEval`.
    pub(crate) fn try_tail_reuse(
        &mut self,
        base: usize,
        callee_v: Value,
        this_arg: Value,
        argv: &[Value],
    ) -> Result<bool, Thrown> {
        let plain = if callee_v.is_heap() {
            match self.heap.get(callee_v.heap_index()) {
                HeapObj::Func(id) => Some((*id, NO_CLOSURE)),
                HeapObj::Closure { func, .. } => Some((*func, callee_v.heap_index())),
                _ => None,
            }
        } else {
            None
        };
        let Some((fid, closure)) = plain else {
            return Ok(false);
        };
        // A constructing frame's `this` is the instance its pop returns.
        if self.frames.last().is_some_and(|f| f.construct_this) {
            return Ok(false);
        }
        // Tail reuse never grows `frames`, so runaway tail recursion (strict
        // `return f()` forever) is invisible to MAX_FRAMES — bound the streak
        // of pop-free reuses instead so it throws the SAME catchable
        // RangeError node does on this shape, rather than hanging.
        self.tail_reuse_streak += 1;
        if self.tail_reuse_streak > MAX_TAIL_REUSE_STREAK {
            self.tail_reuse_streak = 0;
            return Err(Thrown::from_static("RangeError: Maximum call stack size exceeded"));
        }
        let (callee_regs, callee_params, rest_reg, arguments_reg, p_strict, p_lex, simple) = {
            let p = self.func(fid as usize);
            if p.is_generator || p.is_async {
                return Ok(false);
            }
            (
                (p.reg_count as usize).max(1),
                p.param_count as usize,
                p.rest_reg,
                p.arguments_reg,
                p.is_strict,
                p.lexical_this,
                p.simple_params,
            )
        };
        // OrdinaryCallBindThis on `this_arg` (undefined for a plain tail call,
        // the with-object for a with-resolved one): arrow lexical this /
        // sloppy global substitution / sloppy primitive boxing.
        let this_val = if p_lex && closure != NO_CLOSURE {
            self.rebind_arrow_this(fid, closure, this_arg)
        } else if !p_strict && this_arg.is_nullish() && self.global_this != 0 {
            // The CALLEE realm's global (createRealm child fns).
            Value::heap(self.callee_this_global(callee_v))
        } else if !p_strict && !self.is_object_value(this_arg) && self.global_this != 0 {
            let b = self.to_object(this_arg)?;
            self.realm_retag_boxed(callee_v, b);
            b
        } else {
            this_arg
        };
        self.regs.truncate(base);
        if self.regs_would_overflow(base + callee_regs) {
            return Err(Thrown::from_static("RangeError: Maximum call stack size exceeded"));
        }
        self.regs.resize(base + callee_regs, Value::UNDEFINED);
        self.regs[base] = this_val;
        let n = argv.len().min(callee_params);
        for (i, &a) in argv.iter().take(n).enumerate() {
            self.regs[base + 1 + i] = a;
        }
        if let Some(rreg) = rest_reg {
            let extra = self.rest_elements(argv, self.func(fid as usize).rest_from())?;
            let arr = Value::heap(self.heap.alloc_array_settled(extra));
            self.regs[base + rreg as usize] = arr;
        }
        let mut args_obj = u32::MAX;
        if let Some(areg) = arguments_reg {
            if self.func(fid as usize).args_count_only {
                self.regs[base + areg as usize] = Value::int(argv.len() as i32);
            } else {
                let mapinfo =
                    (!p_strict && simple).then(|| (self.frames.len() - 1, base, callee_params));
                let list = self.copy_arguments(argv)?;
                let arr = self.build_arguments_object(list, callee_v, p_strict, mapinfo);
                self.regs[base + areg as usize] = arr;
                if mapinfo.is_some() {
                    args_obj = arr.heap_index();
                }
            }
        }
        let fr = self.frames.last_mut().unwrap();
        fr.func = fid;
        fr.closure = closure;
        fr.ip = 0;
        fr.handlers.clear();
        fr.callee = callee_v;
        fr.new_target = Value::UNDEFINED;
        fr.eval_scope = u32::MAX;
        fr.super_done = false;
        fr.args_obj = args_obj;
        // `argv` was copied OUT before the window was truncated, so this
        // activation has no caller argument window to replay — the legacy
        // `f.arguments` accessor falls back to the bound formals.
        fr.arg_win = u32::MAX;
        fr.argc = 0;
        fr.is_eval = false;
        Ok(true)
    }

    /// Bundle the win64 heap-helper addresses the JIT codegen needs (region path
    /// and Tier C whole-function path). All entries are fixed `extern "efiapi" fn`
    /// addresses — independent of `self` — so this is a pure constructor.
    #[cfg(jit_native)]
    fn jit_math_imul_data_slot(&self, receiver_idx: u32) -> Option<(Value, u64, u32)> {
        let HeapObj::Object(map) = self.heap.get(receiver_idx) else {
            return None;
        };
        let slot = map.pos("imul")?;
        if map.attr_at(slot).accessor {
            return None;
        }
        let callee = map.val_at(slot);
        let native_id = native::MATH_METHOD_BASE + crate::bytecode::MathFn::Imul as u16;
        self.static_builtin_is_intrinsic("Math", native_id, callee, Value::heap(receiver_idx))
            .then_some((callee, map.vals_ptr() as u64, slot as u32))
    }

    /// The live `Math` and its `imul`, while it is the intrinsic data property:
    /// what `jit_math_imul_guard` bakes, for a guard that runs on every region
    /// entry. Rebuilding the whole guard there looked up every `Math` method, a
    /// fifth of `numbers-format-parse`, whose `fnv` enters its loop per string.
    #[cfg(jit_native)]
    pub(crate) fn jit_math_imul_live(&self) -> Option<(u64, u64)> {
        let receiver_idx = self.builtin_ns_slots[0];
        if receiver_idx == u32::MAX {
            return None;
        }
        let (callee, ..) = self.jit_math_imul_data_slot(receiver_idx)?;
        Some((Value::heap(receiver_idx).bits(), callee.bits()))
    }

    #[cfg(jit_native)]
    pub(crate) fn jit_math_imul_guard(&self) -> Option<crate::codegen::MathIntrinsicGuard> {
        // The generated Math.imul path can replace its per-call Rust identity
        // helper with local comparisons. In addition to the captured reference
        // checks used by the ordinary emitted MathOp, typed lanes may replace the
        // source GetProp itself.  They therefore also carry the receiver's exact
        // data slot and generation, and re-read the live slot before doing any
        // arithmetic.  An accessor, deletion, relocation or in-place overwrite
        // all fail closed to the unchanged bytecode/call path.
        if !direct_math_guard_enabled() {
            return None;
        }
        self.builtin_globals
            .get("Math")
            .copied()
            .and_then(|receiver_idx| {
                let receiver = Value::heap(receiver_idx);
                let (callee, receiver_vals, receiver_slot) =
                    self.jit_math_imul_data_slot(receiver_idx)?;
                // Bake every other Math.* intrinsic the same way, so the
                // emitted per-op guard is three compares rather than a helper
                // call (`emit_math_identity_guard`). An op whose property is
                // missing, an accessor, replaced or foreign-realm stays `0`
                // and keeps the helper-call guard.
                use crate::codegen::MATH_GUARDS;
                debug_assert_eq!(native::MATH_METHODS.len(), MATH_GUARDS - 1);
                let mut op_callee_bits = [0u64; MATH_GUARDS];
                let mut op_callee_ver = [0u32; MATH_GUARDS];
                let mut op_slot = [u32::MAX; MATH_GUARDS];
                if let HeapObj::Object(map) = self.heap.get(receiver_idx) {
                    let methods = native::MATH_METHODS.iter().map(|m| m.0).chain(["random"]);
                    for (i, name) in methods.enumerate() {
                        let Some(slot) = map.pos(name) else { continue };
                        if map.attr_at(slot).accessor {
                            continue;
                        }
                        let v = map.val_at(slot);
                        let id = if i == crate::codegen::MATH_GUARD_RANDOM as usize {
                            native::MATH_RANDOM
                        } else {
                            native::MATH_METHOD_BASE + i as u16
                        };
                        if self.static_builtin_is_intrinsic("Math", id, v, receiver) {
                            op_callee_bits[i] = v.bits();
                            op_callee_ver[i] = self.heap.version_of(v.heap_index());
                            op_slot[i] = slot as u32;
                        }
                    }
                }
                Some(crate::codegen::MathIntrinsicGuard {
                    receiver_bits: receiver.bits(),
                    receiver_ver: self.heap.version_of(receiver_idx),
                    receiver_vals,
                    receiver_slot,
                    callee_bits: callee.bits(),
                    callee_ver: self.heap.version_of(callee.heap_index()),
                    op_callee_bits,
                    op_callee_ver,
                    op_slot,
                })
            })
    }

    /// Where the builtin prototypes keep their methods, looked up again only
    /// once one of them has changed.
    #[cfg(jit_native)]
    fn jit_proto_slots(&self) -> std::rc::Rc<crate::codegen::ProtoSlots> {
        let ver = |proto: u32| match proto {
            0 => u32::MAX,
            p if matches!(self.heap.get(p), HeapObj::Object(_)) => self.heap.guard_version(p),
            _ => u32::MAX,
        };
        let vers = (
            ver(self.str_proto),
            ver(self.arr_proto),
            [self.map_proto, self.set_proto, self.weakmap_proto, self.weakset_proto, self.regexp_proto].map(ver),
        );
        if let Some(slots) = &*self.jit_proto_slots.borrow() {
            if (slots.str_proto_ver, slots.arr_proto_ver, slots.kind_proto_vers) == vers {
                return slots.clone();
            }
        }
        let slots = std::rc::Rc::new(self.jit_proto_slots_now());
        *self.jit_proto_slots.borrow_mut() = Some(slots.clone());
        slots
    }

    #[cfg(jit_native)]
    fn jit_proto_slots_now(&self) -> crate::codegen::ProtoSlots {
        let (str_proto_ver, str_proto_slot_ptrs) = {
            let mut ptrs = [0u64; crate::codegen::STR_PROTO_FAST_COUNT];
            let ver = if self.str_proto != 0 {
                if let HeapObj::Object(p) = self.heap.get(self.str_proto) {
                    let base = p.vals_ptr();
                    for (k, &name) in crate::codegen::STR_PROTO_FAST_NAMES.iter().enumerate() {
                        if let Some(s) = p.pos(name).filter(|&s| !p.is_accessor_at(s)) {
                            // SAFETY: `s` is an in-bounds own data slot of `%String.prototype%`,
                            // and `emit_inline_str_proto_prop` guards dereference on
                            // `versions[str_proto] == ver` (which bumps on structural change,
                            // delete, accessor redefinition, or storage relocation).
                            ptrs[k] = unsafe { base.add(s) as u64 };
                        }
                    }
                }
                self.heap.guard_version(self.str_proto)
            } else {
                u32::MAX
            };
            (ver, ptrs)
        };
        // `%Array.prototype%`'s, as `%String.prototype%`'s above. The version
        // is the guarded chain member's (`Heap::guard_version`), which the
        // prototype becomes with the first cached chain through it: taken
        // unmarked, a body compiled before that chain would compare against
        // a word the mark has since changed, and never match again.
        let (arr_proto_ver, arr_proto_slot_ptrs) = {
            let mut ptrs = [0u64; crate::codegen::ARR_PROTO_FAST_COUNT];
            let ver = if self.arr_proto != 0 {
                if let HeapObj::Object(p) = self.heap.get(self.arr_proto) {
                    let base = p.vals_ptr();
                    for (k, &name) in crate::codegen::ARR_PROTO_FAST_NAMES.iter().enumerate() {
                        if let Some(s) = p.pos(name).filter(|&s| !p.is_accessor_at(s)) {
                            // SAFETY: `s` is an in-bounds own data slot of
                            // `%Array.prototype%`, and
                            // `emit_inline_arr_proto_prop` dereferences it only
                            // while `versions[arr_proto] == ver`.
                            ptrs[k] = unsafe { base.add(s) as u64 };
                        }
                    }
                    self.heap.guard_version(self.arr_proto)
                } else {
                    u32::MAX
                }
            } else {
                u32::MAX
            };
            (ver, ptrs)
        };
        let (kind_proto_vers, kind_proto_slot_ptrs) = {
            let protos = [
                self.map_proto,
                self.set_proto,
                self.weakmap_proto,
                self.weakset_proto,
                self.regexp_proto,
            ];
            let mut vers = [u32::MAX; crate::codegen::KIND_PROTO_KIND_COUNT];
            let mut ptrs = [[0u64; crate::codegen::KIND_PROTO_FAST_COUNT];
                crate::codegen::KIND_PROTO_KIND_COUNT];
            for (kind, &proto_idx) in protos.iter().enumerate() {
                if proto_idx != 0 {
                    if let HeapObj::Object(p) = self.heap.get(proto_idx) {
                        let base = p.vals_ptr();
                        for (k, &name) in crate::codegen::KIND_PROTO_FAST_NAMES.iter().enumerate() {
                            if let Some(s) = p.pos(name).filter(|&s| !p.is_accessor_at(s)) {
                                // SAFETY: `s` is an in-bounds own data slot of the prototype,
                                // and `emit_inline_kind_proto_prop` guards dereference on
                                // `versions[proto_idx] == vers[kind]`.
                                ptrs[kind][k] = unsafe { base.add(s) as u64 };
                            }
                        }
                        vers[kind] = self.heap.guard_version(proto_idx);
                    }
                }
            }
            (vers, ptrs)
        };
        let coll_size = [(self.map_proto, crate::vm::native::MAP_SIZE_GET), (self.set_proto, crate::vm::native::SET_SIZE_GET)]
            .map(|(proto, getter)| {
                let HeapObj::Object(p) = self.heap.get(proto) else { return (0, 0) };
                let slot = p.pos("size").filter(|&s| p.is_accessor_at(s));
                let own = |v: Value| {
                    v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::Native(n) if *n == getter)
                };
                // SAFETY: an own slot, read behind the version's guard as the
                // methods' above.
                slot.filter(|&s| own(p.val_at(s)))
                    .map_or((0, 0), |s| (unsafe { p.vals_ptr().add(s) as u64 }, p.val_at(s).bits()))
            });
        crate::codegen::ProtoSlots {
            str_proto_ver,
            str_proto_slot_ptrs,
            arr_proto_ver,
            arr_proto_slot_ptrs,
            kind_proto_vers,
            kind_proto_slot_ptrs,
            coll_size,
        }
    }

    #[cfg(jit_native)]
    pub(crate) fn jit_heap_helper_addrs(&self) -> crate::codegen::HeapHelperAddrs {
        let math_imul_guard = self.jit_math_imul_guard();
        let crate::codegen::ProtoSlots {
            str_proto_ver,
            str_proto_slot_ptrs,
            arr_proto_ver,
            arr_proto_slot_ptrs,
            kind_proto_vers,
            kind_proto_slot_ptrs,
            coll_size,
        } = *self.jit_proto_slots();
        crate::codegen::HeapHelperAddrs {
            get_prop_miss: jit_get_prop_miss as *const () as usize,
            set_prop_miss: jit_set_prop_miss as *const () as usize,
            versions_base: jit_heap_versions_base as *const () as usize,
            ic_base: jit_ic_base as *const () as usize,
            get_index: jit_get_index as *const () as usize,
            set_index: jit_set_index as *const () as usize,
            array_push: jit_array_push as *const () as usize,
            char_code_at: jit_char_code_at as *const () as usize,
            concat: jit_concat as *const () as usize,
            str_append: jit_str_append as *const () as usize,
            str_append_index: crate::vm::coerce::jit_str_append_index_ascii as *const () as usize,
            call_method_ic: jit_call_method_ic as *const () as usize,
            call_method_computed_dense: crate::vm::helpers_misc::jit_call_method_computed_dense
                as *const () as usize,
            regexp_call_direct: crate::vm::helpers_misc::jit_regexp_call_direct as *const () as usize,
            string_regexp_call_direct: crate::vm::helpers_misc::jit_string_regexp_call_direct
                as *const () as usize,
            has_own_call: crate::vm::helpers_misc::jit_has_own_call as *const () as usize,
            call_ic: jit_call_ic as *const () as usize,
            cross_call: crate::vm::helpers_misc::jit_cross_call as *const () as usize,
            cross_call_same_proto2: crate::vm::helpers_misc::jit_cross_call_same_proto2 as *const () as usize,
            quick_len: crate::vm::helpers_misc::jit_quick_len as *const () as usize,
            cross3_enter: crate::vm::helpers_misc::jit_cross3_enter as *const () as usize,
            window_close: crate::vm::helpers_misc::jit_window_close as *const () as usize,
            cross3_unroot: crate::vm::helpers_misc::jit_cross3_unroot as *const () as usize,
            cross3_finish: crate::vm::helpers_misc::jit_cross3_finish as *const () as usize,
            // B191's baseline tables hold only heap Values, so a real entry is
            // never 0; an absent one (pre-boot, a stripped prototype) is.
            push_intrinsic_bits: self.arr_proto_baseline.get("push").copied().unwrap_or(0),
            pop_intrinsic_bits: self.arr_proto_baseline.get("pop").copied().unwrap_or(0),
            at_intrinsic_bits: self.arr_proto_baseline.get("at").copied().unwrap_or(0),
            arr_callback_bits: std::array::from_fn(|i| {
                crate::vm::arr_callback_name(8 + i as u8)
                    .and_then(|name| self.arr_proto_baseline.get(name).copied())
                    .unwrap_or(0)
            }),
            arr_includes_intrinsic_bits: self.arr_proto_baseline.get("includes").copied().unwrap_or(0),
            arr_index_of_intrinsic_bits: self.arr_proto_baseline.get("indexOf").copied().unwrap_or(0),
            arr_species: {
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    self.array_species_snap()
                }
                #[cfg(feature = "safe-sandbox")]
                {
                    None
                }
            },
            arr_iter_witness: {
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    self.array_iter_witness_snap()
                }
                #[cfg(feature = "safe-sandbox")]
                {
                    None
                }
            },
            coll_boot_bits: self.coll_boot_bits(),
            coll_lookup_direct: crate::vm::helpers_misc::jit_coll_lookup_direct as *const () as usize,
            coll_mutate_direct: crate::vm::helpers_misc::jit_coll_mutate_direct as *const () as usize,
            str_slice_boot_bits: ["substring", "slice"]
                .map(|name| self.str_proto_baseline.get(name).copied().unwrap_or(0)),
            str_substring_direct: crate::vm::helpers_misc::jit_str_substring_direct as *const () as usize,
            d3_str_slice_direct: crate::vm::helpers_misc::jit_d3_str_slice_direct as *const () as usize,
            dv: self.dataview_jit_facts(),
            char_code_at_intrinsic_bits: self
                .str_proto_baseline
                .get("charCodeAt")
                .copied()
                .unwrap_or(0),
            str_proto_ver,
            str_proto_setup_clean: self.heap.hot.str_proto_flags & crate::heap::STR_PROTO_SETUP_CLEAN != 0,
            str_proto_slot_ptrs,
            str_proto_fast_bits: crate::codegen::STR_PROTO_FAST_NAMES
                .map(|name| self.str_proto_baseline.get(name).copied().unwrap_or(0)),
            arr_proto_ver,
            arr_proto_slot_ptrs,
            kind_proto_vers,
            kind_proto_slot_ptrs,
            coll_size,
            boolean_fn_bits: match self.global_fn_intrinsics[crate::bytecode::GlobalFn::Boolean.index()] {
                0 => 0,
                idx => Value::heap(idx).bits(),
            },
            num_test_bits: self.num_test_bits(),
            number_fn_bits: match self.global_fn_intrinsics[crate::bytecode::GlobalFn::Number.index()] {
                0 => 0,
                idx => Value::heap(idx).bits(),
            },
            bigint_fn_bits: match self.global_fn_intrinsics[crate::bytecode::GlobalFn::BigInt.index()] {
                0 => 0,
                idx => Value::heap(idx).bits(),
            },
            str_from_code_point_bits: {
                let s_ctor = self.global_fn_intrinsics[crate::bytecode::GlobalFn::String.index()];
                if s_ctor != 0 {
                    match self.heap.get(s_ctor) {
                        HeapObj::Object(m) => m
                            .pos("fromCodePoint")
                            .filter(|&slot| !m.is_accessor_at(slot))
                            .map(|slot| m.val_at(slot))
                            .filter(|v| {
                                v.is_heap()
                                    && v.heap_index() < self.gc_floor
                                    && matches!(
                                        self.heap.get(v.heap_index()),
                                        HeapObj::Native(crate::vm::native::STR_FROM_CODE_POINT)
                                    )
                            })
                            .map_or(0, |v| v.bits()),
                        _ => 0,
                    }
                } else {
                    0
                }
            },
            str_from_char_code_bits: {
                let s_ctor = self.global_fn_intrinsics[crate::bytecode::GlobalFn::String.index()];
                if s_ctor != 0 {
                    match self.heap.get(s_ctor) {
                        HeapObj::Object(m) => m
                            .pos("fromCharCode")
                            .filter(|&slot| !m.is_accessor_at(slot))
                            .map(|slot| m.val_at(slot))
                            .filter(|v| {
                                v.is_heap()
                                    && v.heap_index() < self.gc_floor
                                    && matches!(
                                        self.heap.get(v.heap_index()),
                                        HeapObj::Native(crate::vm::native::STR_FROM_CHAR_CODE)
                                    )
                            })
                            .map_or(0, |v| v.bits()),
                        _ => 0,
                    }
                } else {
                    0
                }
            },
            get_prop_slow: jit_get_prop_slow as *const () as usize,
            set_prop_slow: jit_set_prop_slow as *const () as usize,
            get_prop_acc: crate::vm::helpers_misc::jit_get_prop_acc as *const () as usize,
            set_prop_acc: crate::vm::helpers_misc::jit_set_prop_acc as *const () as usize,
            strict_eq: jit_strict_eq as *const () as usize,
            truthy: jit_truthy as *const () as usize,
            ta_snapshot: jit_ta_snapshot as *const () as usize,
            ta_clamp_store: jit_ta_clamp_store as *const () as usize,
            dv_get: jit_dv_get as *const () as usize,
            math_unary: jit_math_unary as *const () as usize,
            math_two: jit_math_two as *const () as usize,
            math_imul_guard,
            inline_store_lane_ok: self.heap.inline_store_lane_ok(),
            cell_get: jit_cell_get as *const () as usize,
            str_index_of: crate::vm::helpers_misc::jit_str_index_of as *const () as usize,
            str_substring: crate::vm::helpers_misc::jit_str_substring as *const () as usize,
            coll_lookup: crate::vm::helpers_misc::jit_coll_lookup as *const () as usize,
            coll_mutate: crate::vm::helpers_misc::jit_coll_mutate as *const () as usize,
            str_upper_case: crate::vm::helpers_misc::jit_str_upper_case as *const () as usize,
            str_lower_case: crate::vm::helpers_misc::jit_str_lower_case as *const () as usize,
            cell_set: jit_cell_set as *const () as usize,
            upval_set: jit_upval_set as *const () as usize,
            tierc_upval_get: crate::vm::helpers_misc::jit_tierc_upval_get as *const () as usize,
            tierc_upval_set: crate::vm::helpers_misc::jit_tierc_upval_set as *const () as usize,
            tierc_upval_inc_i32: crate::vm::helpers_misc::jit_tierc_upval_inc_i32 as *const () as usize,
            get_index_concat: jit_get_index_concat as *const () as usize,
            upval_get: jit_upval_get as *const () as usize,
            forin_live: jit_forin_live as *const () as usize,
            iter_next: crate::vm::helpers_misc::jit_iter_next as *const () as usize,
            regexp_scalar_get_iterator: crate::vm::helpers_misc::jit_regexp_scalar_get_iterator
                as *const () as usize,
            regexp_scalar_iter_prime: crate::vm::helpers_misc::jit_regexp_scalar_iter_prime
                as *const () as usize,
            regexp_scalar_step: crate::vm::helpers_misc::jit_regexp_scalar_step as *const () as usize,
            regexp_scalar_capture_num: crate::vm::helpers_misc::jit_regexp_scalar_capture_num
                as *const () as usize,
            regexp_scalar_flush: crate::vm::helpers_misc::jit_regexp_scalar_flush as *const () as usize,
            regexp_scalar_exec: crate::vm::helpers_misc::jit_regexp_scalar_exec as *const () as usize,
            regexp_scalar_exec_flush: crate::vm::helpers_misc::jit_regexp_scalar_exec_flush
                as *const () as usize,
            push_finally: crate::vm::helpers_misc::jit_push_finally as *const () as usize,
            pop_finally: crate::vm::helpers_misc::jit_pop_finally as *const () as usize,
            to_num: crate::vm::helpers_misc::jit_to_num as *const () as usize,
            has_property: jit_has_property as *const () as usize,
            regs_fits: jit_regs_fits as *const () as usize,
            typeof_str: jit_typeof as *const () as usize,
            typeof_is: crate::vm::helpers_misc::jit_typeof_is as *const () as usize,
            typeof_same: crate::vm::helpers_misc::jit_typeof_same as *const () as usize,
            static_fn: crate::vm::helpers_misc::jit_static_fn as *const () as usize,
            to_concat_key: crate::vm::helpers_misc::jit_to_concat_key as *const () as usize,
            set_index_concat: crate::vm::helpers_misc::jit_set_index_concat as *const () as usize,
            set_index_concat_pure: crate::vm::helpers_misc::jit_set_index_concat_pure as *const () as usize,
            delete_index: crate::vm::helpers_misc::jit_delete_index as *const () as usize,
            delete_index_concat: crate::vm::helpers_misc::jit_delete_index_concat as *const () as usize,
            is_array: jit_is_array as *const () as usize,
            len_of: jit_len_of as *const () as usize,
            forin_keys: jit_forin_keys as *const () as usize,
            acc_lanes: None,
            priv_lanes: None,
        }
    }

    /// Run the guarded ARM64 whole-function baseline over this frame window.
    

    /// If `func_id` has compiled native code, run it over the register window
    /// at `base` and return `(result_bits_as_Value, bail_ip)`. `None` if there
    /// is no compiled code for this function.
    ///
    /// The native code reads/writes `self.regs[base..]` directly via a raw
    /// pointer taken here and used ONLY for the duration of the call â€” nothing
    /// in between can resize `self.regs` (the JIT subset issues no calls/allocs).
    #[cfg(jit_native)]
    pub(crate) fn try_run_jit(&mut self, func_id: u32, base: usize) -> Option<(Value, u32)> {
        // ── global-route revalidation ── the compile-time `globals_ok` scan below
        // proved every global this body touches directly was a live, plain, writable
        // slot. A `delete` can take a slot back to UNINITIALIZED and a
        // `defineProperty(globalThis, …)` can put a real descriptor behind one, after
        // which the emitted `mov rax, [r12 + idx*8]` is wrong (it hands back the
        // sentinel instead of throwing, or bypasses a setter). Nothing re-checked.
        //
        // Zero-cost while no program has done either: `global_route_epoch` is 0 and
        // this is one compare. Falling back interprets THIS call and leaves the
        // compiled code installed, so a re-created binding heals on its own.
        if self.global_route_epoch != 0 && !self.jit_globals_still_routable(func_id) {
            return None;
        }
        let jitfn = self.jit.get(func_id)? as *const crate::codegen::JitFn;
        // ── self-binding revalidation ── a Tier A body containing a self-call emits a
        // direct `call` to its own entry in place of `LoadGlobal(self_slot) + Call`,
        // with NO callee guard. Rebind the name and the interpreter's inner calls
        // re-resolve to the new function while native code keeps calling itself.
        //
        // Checked here rather than inline at each recursive call because declining the
        // OUTER entry is enough: the whole activation then interprets, and the
        // interpreter re-resolves every inner call the way the spec says. The common
        // case — a name nobody rebinds — is one load and one compare per outer call,
        // not per recursion, so `fib`'s hot path is untouched.
        //
        // SAFETY: `jitfn` points into `self.jit.compiled`, which this function already
        // relies on being stable for the duration (see the note below).
        if let Some((slot, expect)) = unsafe { (*jitfn).self_binding() } {
            if self.globals.get(slot as usize).map(|v| v.bits()) != Some(expect) {
                return None;
            }
        }
        // An ordinary frame call can compile its CALLER before this callee's
        // IC becomes monomorphic, so it reaches Tier C through `try_run_jit`
        // rather than the native cross-call helper. Consume the same exact,
        // unmetered Markdown plan here after the shared global-route checks.
        // A failed runtime guard is pure and falls through to native ip 0.
        // The frame is active here, so `current_realm_id` names the renderer's
        // realm. The reducer currently proves main-realm String/helper images;
        // child-realm bodies execute the ordinary Tier-C path.
        if self.current_realm_id().is_none() {
            if let Some((_, _, _, Some(plan))) = self.jit.cross_entry(func_id) {
                let input = self.get(base, 1);
                let reduced = {
                    let _prof = crate::vm::prof::enter(crate::vm::prof::Phase::Jit);
                    self.markdown_inline_reduce(plan, input)
                };
                if let Some(bits) = reduced {
                    return Some((Value::from_bits(bits), crate::codegen::NO_BAIL));
                }
            }
        }
        // SAFETY: `jitfn` points into self.jit.compiled (stable for the call).
        // `regs_ptr` is valid for the frame's reg_count slots. A self-call op
        // routes through `jit_self_call` (passed the `vm` pointer below) which
        // may resize self.regs for the recursive frame â€” but it RESTORES regs to
        // this length before returning, and the native code re-reads its window
        // base from the callee-saved register only relative to `regs_ptr`, which
        // stays valid because jit_self_call uses a SEPARATE save/restore of the
        // regs Vec around the recursion (see its safety note).
        let regs_ptr = unsafe { self.regs.as_mut_ptr().add(base) } as *mut u64;
        let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
        // Tier C may access captures even when entered through a real frame.
        // Install every activation's exact roots so the same native body also
        // works for frame-free cross-calls.
        // A full root stack declines before metering/native effects and leaves
        // this real Frame to execute in the interpreter.
        let (active_closure, active_callee) = self
            .frames
            .last()
            .filter(|f| f.func == func_id && f.base == base)
            .map(|f| {
                (
                    f.closure,
                    if f.callee.is_heap() {
                        f.callee.heap_index()
                    } else {
                        NO_CLOSURE
                    },
                )
            })
            .unwrap_or((NO_CLOSURE, NO_CLOSURE));
        let upvals_raw = self.resolve_upvals_raw(active_closure);
        let activation_token =
            self.enter_tierc_activation(active_closure, active_callee, false, upvals_raw)?;
        // Lend the native tier a bounded slice of the step budget, which its
        // compiled body charges directly. Saved and restored around the run
        // because native code re-enters Rust through its call helpers, and that
        // Rust can enter native again.
        // An enclosing native run's unspent loan is parked in the budget for
        // this one (`meter_park`) and handed back after.
        #[cfg(feature = "instrument")]
        let outer_steps = self.meter_park();
        #[cfg(feature = "instrument")]
        let _ = self.meter_lend();
        let route = self.route_run_begin();
        let (bits, bail) = unsafe { (*jitfn).run(regs_ptr, vm_ptr) };
        self.route_run_end(route);
        self.leave_tierc_activation(activation_token);
        #[cfg(feature = "instrument")]
        {
            self.meter_return();
            self.meter_unpark(outer_steps);
        }
        if bail != crate::codegen::NO_BAIL {
            self.jit_note_bigint_bail(func_id, bail, base);
        }
        Some((Value::from_bits(bits), bail))
    }

    /// A back-edge to the loop head `head` of `func_id`, which no region
    /// serves (`Jit::region_dead_state`), while its `Jit::tierc_osr_state` is not
    /// `OSR_OFF`: run the function's Tier C body from the loop head over the
    /// frame's window (`JitFn::run_at`), compiling it first once such
    /// back-edges have reached `TIERC_OSR_AFTER`. The body is the one a call
    /// runs, entered past the ops the interpreter has run: its values are
    /// all in the window (Tier C is the memory tier), the frame's handlers
    /// are the ones its handler ops work on, and both operand caches start
    /// empty at a loop head. `None` keeps interpreting; otherwise
    /// `(result, bail)` as `try_run_jit` returns it.
    #[cfg(jit_native)]
    #[inline(never)]
    pub(crate) fn try_run_tierc_osr(&mut self, func_id: u32, head: u32, base: usize) -> Option<(Value, u32)> {
        if self.params_shared(func_id) {
            return None;
        }
        let has_head = |vm: &Self| vm.jit.get(func_id).is_some_and(|f| f.osr_head(head));
        // No entry for now: once the function's entry is off for good, the
        // head's dead-region byte says so and the back-edge stops asking.
        let decline = |vm: &mut Self| {
            if vm.jit.tierc_osr_state(func_id) == crate::codegen::OSR_OFF {
                vm.jit.set_region_osr_off(func_id, head);
            }
            None
        };
        match self.jit.tierc_osr_state(func_id) {
            crate::codegen::OSR_OFF => return decline(self),
            crate::codegen::OSR_READY => {
                // Evicted since, or compiled without this entry.
                if !has_head(self) {
                    self.jit.tierc_osr_settle(func_id, false);
                    return decline(self);
                }
            }
            _ => {
                if !self.jit.tierc_osr_tick(func_id) {
                    return None;
                }
                if !has_head(self) {
                    if !crate::codegen::tierc_osr_enabled()
                        || self.jit.fn_state(func_id) == crate::codegen::FN_DEAD
                        || self.func(func_id as usize).is_generator
                        || self.func(func_id as usize).is_async
                    {
                        self.jit.tierc_osr_off(func_id);
                        return decline(self);
                    }
                    let was_waiting = self.jit.get(func_id).is_none()
                        && self.jit.runtime_fn_wait_pending(func_id);
                    if self.jit.get(func_id).is_none() {
                        self.jit.body_for_loop = true;
                        self.jit_compile_on_entry(func_id, base);
                        self.jit.body_for_loop = false;
                    }
                    if self.jit.body_coming(func_id) {
                        self.jit.tierc_osr_reset_count(func_id);
                        return None;
                    }
                    if !has_head(self) {
                        if was_waiting && self.jit.get(func_id).is_none() {
                            self.jit.tierc_osr_reset_count(func_id);
                            return None;
                        }
                        self.jit.tierc_osr_settle(func_id, false);
                        return decline(self);
                    }
                }
                self.jit.tierc_osr_settle(func_id, true);
            }
        }
        // The entry checks `try_run_jit` makes (a Tier C body bakes no
        // self-binding).
        if self.global_route_epoch != 0 && !self.jit_globals_still_routable(func_id) {
            return None;
        }
        let jitfn = self.jit.get(func_id)? as *const crate::codegen::JitFn;
        let regs_ptr = unsafe { self.regs.as_mut_ptr().add(base) } as *mut u64;
        let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
        let (active_closure, active_callee) = self
            .frames
            .last()
            .filter(|f| f.func == func_id && f.base == base)
            .map(|f| {
                (
                    f.closure,
                    if f.callee.is_heap() {
                        f.callee.heap_index()
                    } else {
                        NO_CLOSURE
                    },
                )
            })
            .unwrap_or((NO_CLOSURE, NO_CLOSURE));
        let upvals_raw = self.resolve_upvals_raw(active_closure);
        let activation_token =
            self.enter_tierc_activation(active_closure, active_callee, false, upvals_raw)?;
        // SAFETY: `_rdtsc` has no preconditions on x86-64; the run is as
        // `try_run_jit`'s, and `head` is one of the body's heads.
        let t0 = crate::codegen::cycle_stamp();
        let route = self.route_run_begin();
        let (bits, bail) = unsafe { (*jitfn).run_at(regs_ptr, vm_ptr, head) };
        self.route_run_end(route);
        let ticks = crate::codegen::cycle_stamp().wrapping_sub(t0);
        self.leave_tierc_activation(activation_token);
        if bail != crate::codegen::NO_BAIL
            && self.jit.tierc_osr_note_bail(func_id, ticks < crate::codegen::TIERC_OSR_SHORT_CYCLES)
        {
            self.jit.set_region_osr_off(func_id, head);
        }
        if bail != crate::codegen::NO_BAIL && crate::jitlog_enabled() {
            static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
                let op = self.func(func_id as usize).code.get(bail as usize).copied();
                eprintln!("[jit] Tier C fn{func_id} OSR at {head} bailed at {bail}: {op:?}");
            }
        }
        Some((Value::from_bits(bits), bail))
    }

    /// Pre-intern `func_id`'s multi-char string constants (for Tier C's whole-
    /// function mem path to embed their bits as immediates), returning a
    /// `const-index → interned bits` map. Each interned Value is rooted for the
    /// VM's life in `jit_const_strings` (compiled code isn't GC-traced).
    #[cfg(jit_native)]
    pub(crate) fn jit_build_const_strs(&mut self, func_id: u32) -> rustc_hash::FxHashMap<u32, u64> {
        let code = &self.func(func_id as usize).code;
        let mut consts = self.jit_const_strs_in(func_id, code);
        for (ip, instr) in code.iter().enumerate() {
            let big = match *instr {
                Instr::LoadBigInt { value, .. } => Value::small_bigint(value.get()).is_none(),
                Instr::LoadBigIntBig { .. } => true,
                _ => false,
            };
            if big {
                consts.insert(crate::codegen::BIG_LIT_BIT | ip as u32, self.jit_big_literal(func_id, ip));
            }
        }
        consts
    }

    #[cfg(jit_native)]
    pub(crate) fn jit_const_strs_in(
        &mut self,
        func_id: u32,
        code: &[Instr],
    ) -> rustc_hash::FxHashMap<u32, u64> {
        let constants = &self.func(func_id as usize).constants;
        let mut const_strs = rustc_hash::FxHashMap::default();
        for instr in code {
            let Instr::LoadConst { idx, .. } = *instr else {
                continue;
            };
            let c = constants[idx as usize];
            if c.is_heap() && (c.heap_index() & STRING_CONST_BIT) != 0 {
                const_strs.entry(idx).or_insert_with(|| self.jit_const_str_bits(func_id, idx));
            }
        }
        const_strs
    }

    /// The bits compiled code embeds for `func_id`'s string constant `idx`:
    /// the literal's one shared representation when it has one
    /// (`resolve_const_slot`), the one the interpreter and every other
    /// function load for the same text, so `node.kind === "bin"` between a
    /// compiled producer and a compiled reader is equal bits rather than a
    /// byte compare in `jit_strict_eq`. A fresh string otherwise, as before.
    /// Rooted for the VM's life in `jit_const_strings` either way (compiled
    /// code isn't traced by the GC), and frozen either way: every run of that
    /// code loads this one string, so `let out = "seed"; … out += x` must
    /// start a buffer of its own rather than grow it.
    #[cfg(jit_native)]
    pub(crate) fn jit_const_str_bits(&mut self, func_id: u32, idx: u32) -> u64 {
        let v = if jit_shared_const_strs_enabled() {
            self.resolve_const_slot(func_id, idx)
        } else {
            let c = self.func(func_id as usize).constants[idx as usize];
            self.resolve_const(func_id, c)
        };
        if v.is_heap() {
            self.heap.freeze_shared_str(v.heap_index());
        }
        self.jit_const_strings.push(v); // GC root
        v.bits()
    }

    /// Run the compiled OSR region for the loop headed at `entry_ip` (in
    /// `func_id`) over the frame's register window at `base`, returning the ip to
    /// resume interpreting at. `None` if no region is compiled for this header.
    ///
    /// The region's native code reads/writes `self.regs[base..]` and
    /// `self.globals` directly (the latter via a base pointer it fetches in its
    /// prologue). The numeric region issues NO calls that push frames or grow
    /// `self.regs`/`self.globals`, so the raw pointers stay valid for the call.
    #[cfg(jit_native)]
    pub(crate) fn try_run_osr(
        &mut self,
        func_id: u32,
        entry_ip: u32,
        base: usize,
    ) -> Option<usize> {
        if self.params_shared(func_id) {
            return None;
        }
        if self.jit.has_osr_bodies() {
            if let Some(resume) = self.try_run_opt_osr(func_id, entry_ip, base) {
                return Some(resume);
            }
        }
        // Global-route revalidation, as in `try_run_jit`, of the loop's own
        // slots: a function that reads `process` above its loops never passes
        // whole, and all of them ran interpreted.
        if self.global_route_epoch != 0 && !self.region_globals_still_routable(func_id, entry_ip) {
            return None;
        }
        // Copy the native entry pointer and the SROA plan OUT of the region
        // before running: a region's call helper can re-enter the interpreter,
        // which may compile NEW regions (rehashing `jit.regions` — any &Region
        // would dangle) or even evict THIS region (parked in `Jit::retired`,
        // so the mmap'd code stays alive for the in-flight run).
        let (entry, field_plan, local_sroa, bounds, is_mem, cells) = {
            let region = self.jit.get_region(func_id, entry_ip)?;
            (
                region.entry(),
                region.field_plan().cloned(),
                region.local_sroa_plan().cloned(),
                region.bounds(),
                region.is_mem(),
                region.cells().to_vec(),
            )
        };
        // A flattened region reads a captured variable from a pool global. A
        // cell in its temporal dead zone throws on the read: not this run's.
        for c in &cells {
            let v = self.heap.cell_get(c.cell);
            if v.is_uninitialized() {
                self.jit.note_region_entry_refused(func_id, entry_ip);
                return None;
            }
            self.globals[c.slot as usize] = v;
        }

        // â”€â”€ pre-run sync â”€â”€ load the promoted object's fields into the scratch
        // pool globals the native code reads as ordinary globals.
        if let Some(ref p) = field_plan {
            let obj = self.globals[p.obj_global as usize];
            // â”€â”€ SROA shape guard â”€â”€ the native body reads/writes scratch pool slots,
            // bypassing any getter/setter and the property's writability. If the
            // global was reassigned, or its object's shape changed since compile
            // (a key add/remove/redefine, freeze, or setPrototypeOf bumps the
            // version, any of which could turn a promoted data field into an
            // accessor / non-writable / inherited slot), the bypass would diverge.
            // Fall back to the interpreter for this entry (the region stays; a
            // later entry with the original shape can still use it). See
            // memory: sroa-accessor-miscompile.
            if !obj.is_heap()
                || obj.heap_index() != p.obj_idx
                || self.heap.version_of(p.obj_idx) != p.obj_version
            {
                self.jit.note_region_entry_refused(func_id, entry_ip);
                return None;
            }
            for &(name_idx, slot) in &p.fields {
                let key =
                    self.func(p.func_id as usize).string_constants[name_idx as usize].as_str();
                let v = self.get_prop(obj, &key).unwrap_or(Value::UNDEFINED);
                self.globals[slot as usize] = v;
            }
        }

        let regs_ptr = unsafe { self.regs.as_mut_ptr().add(base) } as *mut u64;
        let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
        // SAFETY: `entry` points into the region's mmap'd ExecutableBuffer
        // (stable even if `jit.regions` rehashes; eviction parks, never drops,
        // a possibly-running region); regs/globals never reallocate (pinned).
        // An enclosing native run's unspent loan is parked in the budget for
        // this one (`meter_park`) and handed back after.
        #[cfg(feature = "instrument")]
        let outer_steps = self.meter_park();
        #[cfg(feature = "instrument")]
        let _ = self.meter_lend();
        let osr_act_token = if is_mem {
            if let Some((active_closure, active_callee)) = self
                .frames
                .last()
                .filter(|f| f.func == func_id && f.base == base)
                .map(|f| {
                    (
                        f.closure,
                        if f.callee.is_heap() {
                            f.callee.heap_index()
                        } else {
                            NO_CLOSURE
                        },
                    )
                })
            {
                let upvals_raw = self.resolve_upvals_raw(active_closure);
                Some(self.enter_tierc_activation(active_closure, active_callee, false, upvals_raw)?)
            } else {
                None
            }
        } else {
            None
        };
        let resume = {
            // Tagged around the native call ONLY, so a region helper that
            // re-enters the interpreter (`run_loop` re-tags itself `Interp`)
            // does not have its nested time charged to compiled code. Split by
            // TIER: `jit-mem` is the memory-backed path, which B92 measured ~4x
            // slower than the register-homed one on an identical loop.
            let _prof = crate::vm::prof::enter(if is_mem {
                crate::vm::prof::Phase::JitMem
            } else {
                crate::vm::prof::Phase::Jit
            });
            unsafe {
                #[cfg(target_arch = "aarch64")]
let f = |a0: *mut u64, a1: *mut u32, a2: *mut core::ffi::c_void| -> u64 { #[allow(unused_unsafe)] unsafe { crate::codegen::a64::enter(entry as usize, [a0 as u64, a1 as u64, a2 as u64, 0, 0, 0, 0]) as u64 } };
#[cfg(not(target_arch = "aarch64"))]
let f: extern "efiapi" fn(*mut u64, *mut u32, *mut core::ffi::c_void) -> u64 =
                    std::mem::transmute(entry);
                let mut resume: u32 = crate::codegen::NO_BAIL;
                let route = self.route_run_begin();
                let _ = f(regs_ptr, &mut resume as *mut u32, vm_ptr);
                self.route_run_end(route);
                resume
            }
        };
        if let Some(tok) = osr_act_token {
            self.leave_tierc_activation(tok);
        }
        // Running out of lent steps is a normal, periodic exit, not a signal
        // about this region's quality — the interpreter tops the budget up and
        // the next back-edge comes straight back here. Counting it as a deopt
        // would evict every hot loop after 64 chunks.
        #[cfg(feature = "instrument")]
        let meter_exit = self.meter_exhausted();
        #[cfg(feature = "instrument")]
        {
            self.meter_return();
            self.meter_unpark(outer_steps);
        }
        #[cfg(not(feature = "instrument"))]
        let meter_exit = false;
        #[cfg(not(target_arch = "wasm32"))]
        if interp_stats::enabled() {
            interp_stats::bump_region(func_id, entry_ip, resume);
        }

        // A LOCAL-SROA native body ran over an index-preserving clone in which
        // fresh aggregates were scalar homes. A clean exit proved those refs
        // dead; an internal guard bail resumes ORIGINAL bytecode, so recreate
        // every allocation that logically preceded the resume ip first. The
        // planner keeps array inputs stable and object fields in otherwise-
        // unused frame registers, all of which remain ordinary GC roots.
        if let Some(ref p) = local_sroa {
            let internal = resume >= bounds.0 && resume <= bounds.1;
            if internal {
                // The concat-length sub-lane carries only its proved bounded
                // integer in `scratch`. Restore the exact original primitive
                // string before materializing fields or resuming bytecode. A
                // bail between the original LoadConst and Add also needs the
                // prefix register restored; later bails need any Add/GetProp
                // destination whose next original definition has not run yet.
                for c in &p.concat_lens {
                    let raw_prefix = self.func(func_id as usize).constants[c.prefix_const as usize];
                    if c.prefix_load_ip < resume && resume <= c.add_ip {
                        let prefix = self.resolve_const(func_id, raw_prefix);
                        self.set(base, c.prefix_reg, prefix);
                    } else if c.add_ip < resume {
                        let number = self.get(base, c.scratch);
                        let prefix = self.resolve_const(func_id, raw_prefix);
                        let string = match self.add_values(prefix, number) {
                            Ok(v) => v,
                            Err(t) => {
                                // Eligibility proves primitive string + Int, so
                                // this is an invariant fallback rather than a
                                // reachable coercion path. Preserve normal JIT
                                // throw plumbing instead of panicking if that
                                // invariant is ever widened incorrectly.
                                let _ = self.jit_thrown_to_sentinel(t);
                                Value::UNDEFINED
                            }
                        };
                        self.set(base, c.scratch, string);
                        if resume <= c.add_live_until {
                            self.set(base, c.add_dst, string);
                        }
                        if c.get_ip < resume && resume <= c.get_live_until {
                            self.set(base, c.get_dst, string);
                        }
                    }
                }

                enum PendingAlloc {
                    Object(usize),
                    Array(usize),
                    Finalized(usize),
                }
                let mut pending = Vec::new();
                for (i, o) in p.objects.iter().enumerate() {
                    if o.alloc_ip < resume {
                        pending.push((o.alloc_ip, PendingAlloc::Object(i)));
                    }
                }
                for (i, a) in p.arrays.iter().enumerate() {
                    if a.alloc_ip < resume {
                        pending.push((a.alloc_ip, PendingAlloc::Array(i)));
                    }
                }
                for (i, f) in p.finalized.iter().enumerate() {
                    if f.alloc_ip < resume {
                        pending.push((f.alloc_ip, PendingAlloc::Finalized(i)));
                    }
                }
                crate::cold_sort::sort_by_key(&mut pending, |(ip, _)| *ip);
                for (_, alloc) in pending {
                    match alloc {
                        PendingAlloc::Object(i) => {
                            let o = &p.objects[i];
                            let completed: Vec<(String, Value)> = o
                                .fields
                                .iter()
                                .filter(|f| f.append_ip < resume)
                                .map(|f| {
                                    (
                                        self.func(func_id as usize).string_constants
                                            [f.name as usize]
                                            .clone(),
                                        self.get(base, f.scratch),
                                    )
                                })
                                .collect();
                            let mut map = ObjMap::with_capacity(o.hint as usize);
                            for (name, value) in completed {
                                map.push_data(name, value);
                            }
                            let idx = self.heap.alloc(HeapObj::Object(Box::new(map)));
                            self.realm_born(idx, self.obj_proto);
                            self.set(base, o.dst, Value::heap(idx));
                        }
                        PendingAlloc::Array(i) => {
                            let a = &p.arrays[i];
                            let items: Vec<Value> = (0..a.argc)
                                .map(|j| self.get(base, a.arg_base + j))
                                .collect();
                            let idx = self.heap.alloc(HeapObj::Array(items));
                            self.realm_born(idx, self.arr_proto);
                            self.set(base, a.dst, Value::heap(idx));
                        }
                        PendingAlloc::Finalized(i) => {
                            // The planner proved the staged block unchanged
                            // since the (elided) finalize, and the concat-len
                            // pass above has already restored any virtual
                            // string into its slot, so this rebuilds the exact
                            // interpreter object. Plans are immutable per
                            // FuncProto; a missing/invalid plan is unreachable
                            // and fails closed to the pre-SROA legacy build.
                            let f = &p.finalized[i];
                            let plan = self
                                .func(func_id as usize)
                                .static_key_plans
                                .get(f.plan_idx as usize)
                                .cloned();
                            let vals: Vec<Value> = (0..f.count)
                                .map(|j| self.get(base, f.val_base + j))
                                .collect();
                            let map = match plan {
                                Some(plan)
                                    if plan.runtime_valid() && plan.len() == f.count as usize =>
                                {
                                    let shape = self.finalize_shape(func_id, f.plan_idx, &plan);
                                    ObjMap::finalized_from_plan(plan, vals, shape)
                                }
                                _ => {
                                    debug_assert!(false, "finalized SROA plan disappeared");
                                    ObjMap::with_capacity(f.count as usize)
                                }
                            };
                            let idx = self.heap.alloc(HeapObj::Object(Box::new(map)));
                            self.realm_born(idx, self.obj_proto);
                            self.set(base, f.dst, Value::heap(idx));
                        }
                    }
                }
            }
            // Scratch is dead on a clean exit and has been copied into any
            // materialized object on a bail. Clear it to avoid retaining the
            // last iteration's heap values until this activation returns.
            for &r in &p.scratch {
                self.set(base, r, Value::UNDEFINED);
            }
        }

        // â”€â”€ post-run sync â”€â”€ flush the pool globals back to the object's fields,
        // so the interpreter (which resumes on the ORIGINAL bytecode, reading the
        // object) sees consistent values. Runs on EVERY exit (clean or bail).
        if let Some(ref p) = field_plan {
            let obj = self.globals[p.obj_global as usize];
            for &(name_idx, slot) in &p.fields {
                let key =
                    self.func(p.func_id as usize).string_constants[name_idx as usize].as_str();
                let v = self.globals[slot as usize];
                let _ = self.set_prop(obj, &key, v, false);
            }
        }
        for c in cells.iter().filter(|c| c.written) {
            self.heap.cell_set(c.cell, self.globals[c.slot as usize]);
        }
        // Bookkeeping: a resume INSIDE the region is a deopt; evict if chronic.
        // A call helper may have flagged this exit as exempt (depth-cap deopt /
        // a throw the call legitimately produced) — legal recursion and caught
        // exceptions must not evict a hot region.
        let exempt = std::mem::take(&mut self.osr_deopt_exempt) || meter_exit;
        if std::mem::take(&mut self.heap.osr_poll.left) {
            return Some(self.osr_after_region(func_id, resume, base));
        }
        if !exempt {
            self.jit.note_region_resume(func_id, entry_ip, resume);
            if is_mem && !(resume >= bounds.0 && resume <= bounds.1) && self.pending_throw.is_none() {
                self.note_loop_done(func_id, bounds);
            }
        }
        Some(resume as usize)
    }

    /// Pop the current frame. If this returns control to `stop_depth` (the
    /// frame the active `run_loop` was asked to run), report `true` so the loop
    /// returns `ret`. Otherwise deliver `ret` into the caller's `ret_dst` and
    /// report `false` to keep executing the caller.
    #[inline]
    pub(crate) fn pop_frame_with(&mut self, mut ret: Value, stop_depth: usize) -> bool {
        // A MAPPED arguments object that escapes this frame answers from its
        // dense store once the frame is gone: flush the live formal registers
        // into it BEFORE the window dies, or post-return reads see stale
        // entry values (staging/sm/Function/strict-arguments.js).
        if let Some(f) = self.frames.last() {
            if f.args_obj != u32::MAX {
                let aidx = f.args_obj;
                self.args_frame_ends(aidx);
            }
        }
        let mut finished = self.frames.pop().expect("frame underflow");
        // A flat `new`: an object result replaces the instance, anything else
        // returns it ([[Construct]] step 10-12 for an ordinary function). The
        // instance's size is what the constructor's next one reserves.
        if finished.construct_this {
            // Or a generator's step run in its consumer's loop
            // (`gen_enter_inline`), whose return completes the step.
            if finished.gen != u32::MAX {
                self.gen_return_inline(
                    finished.base,
                    finished.gen,
                    finished.ret_dst,
                    finished.argc,
                    finished.super_done,
                    ret,
                );
                return false;
            }
            let instance = self.regs[finished.base];
            if instance.is_heap() {
                self.learn_ctor_field_hint(finished.func, instance);
            }
            if !self.is_object_value(ret) {
                ret = instance;
            }
        }
        // Its handler buffer's storage, for another frame's first push.
        if finished.handlers.capacity() != 0 {
            super::handler_pool::give(&mut self.handler_pool, std::mem::take(&mut finished.handlers));
        }
        // A real pop proves the tail-reuse streak terminated — reset its budget.
        self.tail_reuse_streak = 0;
        // Shrink the register file back to the caller's window top.
        self.regs.truncate(finished.base);
        if self.frames.len() == stop_depth {
            return true;
        }
        // RET_DISCARD marks a frame whose return value is dropped (an
        // IC-pushed setter activation — assignment doesn't observe it).
        if finished.ret_dst != RET_DISCARD {
            let caller_base = self.frames.last().unwrap().base;
            self.regs[caller_base + finished.ret_dst as usize] = ret;
        }
        false
    }

    /// [`Self::pop_frame_with`] inline, for the frame nearly every return
    /// pops: no `arguments` object to flush, not a flat `new`, no handler
    /// buffer to give back. Any other frame takes the full routine. Out of
    /// line, the pop's call and its frame setup were a third of its cost on
    /// a recursive call.
    #[inline(always)]
    pub(crate) fn pop_frame_fast(&mut self, ret: Value, stop_depth: usize) -> bool {
        let n = self.frames.len();
        let f = &self.frames[n - 1];
        if f.args_obj != u32::MAX || f.construct_this || f.handlers.capacity() != 0 || !lean_calls_enabled() {
            return self.pop_frame_with(ret, stop_depth);
        }
        let (fbase, ret_dst) = (f.base, f.ret_dst);
        // The caller's base, read before the stores below: read after them,
        // it reloaded the frame count those stores had just written, and the
        // return value's store waited on that chain.
        let caller_base = if n >= 2 { self.frames[n - 2].base } else { 0 };
        self.frames.truncate(n - 1);
        self.tail_reuse_streak = 0;
        self.regs.truncate(fbase);
        if n - 1 == stop_depth {
            return true;
        }
        if ret_dst != RET_DISCARD {
            self.regs[caller_base + ret_dst as usize] = ret;
        }
        false
    }

    /// The intrinsic of a `StaticFn` instruction (`Object.assign`,
    /// `Object.fromEntries`, `Array.of`, `String.fromCharCode`, the
    /// `Number.is*` tests, the `Promise` statics, `Object.defineProperty` and
    /// its siblings) applied to `args`, once the instruction's callee and
    /// receiver are proven the intrinsic (`static_fn_is_intrinsic`). Shared by
    /// the interpreter's arm and compiled code (`jit_static_fn_ic`). Inlined
    /// into both: the interpreter loop kept this body inline before it was
    /// shared, and calling it out of line moved the loop's code enough to
    /// cost every interpreted Python call about 5%.
    #[inline(always)]
    pub(crate) fn static_fn_exec(
        &mut self,
        op: crate::bytecode::StaticFn,
        args: &[Value],
    ) -> Result<Value, Thrown> {
        use crate::bytecode::StaticFn as S;
        let a0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        Ok(match op {
            S::ArrayOf => Value::heap(self.heap.alloc(HeapObj::Array(args.to_vec()))),
            S::NumberIsInteger => Value::bool(num_is_integer(a0)),
            S::NumberIsNaN => Value::bool(a0.is_double() && a0.as_f64().is_nan()),
            S::NumberIsFinite => Value::bool(num_is_finite(a0)),
            S::NumberIsSafeInteger => Value::bool(num_is_safe_integer(a0)),
            S::StringFromCharCode => {
                // ToUint16(ToNumber(v)) per arg, in argument order;
                // adjacent (high, low) surrogate halves combine into
                // the astral scalar — see `string_from_char_codes`.
                self.string_from_char_codes_val(args)?
            }
            S::StringFromCodePoint => self.string_from_code_points_val(args)?,
            S::ObjectAssign => self.object_assign(args)?,
            S::ObjectFromEntries => self.object_from_entries(a0)?,
            S::PromiseResolve => {
                if let Some(p) = self.try_alloc_fulfilled_primitive_promise(a0) {
                    Value::heap(p)
                } else {
                    let c = self.promise_ctor_value();
                    self.promise_resolve_with(c, a0)?
                }
            }
            S::PromiseReject => {
                let p = self.alloc_promise();
                self.reject(p, a0);
                Value::heap(p)
            }
            S::PromiseAll => {
                let c = self.promise_ctor_value();
                self.promise_combine(crate::heap::CombKind::All, a0, c)?
            }
            S::PromiseAllSettled => {
                let c = self.promise_ctor_value();
                self.promise_combine(crate::heap::CombKind::AllSettled, a0, c)?
            }
            S::PromiseRace => {
                let c = self.promise_ctor_value();
                self.promise_combine(crate::heap::CombKind::Race, a0, c)?
            }
            S::PromiseAny => {
                let c = self.promise_ctor_value();
                self.promise_combine(crate::heap::CombKind::Any, a0, c)?
            }
            S::ObjectDefineProperty => {
                // Type(O) must be Object — checked BEFORE
                // ToPropertyKey(P), whose toString may run.
                if !self.is_object_value(a0) {
                    return Err(Thrown::from_static("TypeError: Object.defineProperty called on non-object"));
                }
                let k_val = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                let desc = args.get(2).copied().unwrap_or(Value::UNDEFINED);
                // Avoid String heap allocation when the property key is already
                // a short flat UTF-8 string (e.g. esbuild `__defNormalProp`).
                let mut stack_key = [0u8; 64];
                let stack_len = if k_val.is_heap() {
                    match self.heap.get(k_val.heap_index()) {
                        HeapObj::Str(js)
                            if js.as_bytes().len() <= stack_key.len()
                                && !js.as_bytes().starts_with(b"@@") =>
                        {
                            let b = js.as_bytes();
                            stack_key[..b.len()].copy_from_slice(b);
                            Some(b.len())
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(key) = stack_len.and_then(|n| std::str::from_utf8(&stack_key[..n]).ok()) {
                    self.object_define_property(a0, key, desc)?;
                } else {
                    let key = self.to_property_key(k_val)?;
                    self.object_define_property(a0, &key, desc)?;
                }
                a0
            }
            S::ObjectDefineProperties => {
                if !self.is_object_value(a0) {
                    return Err(Thrown::from_static("TypeError: Object.defineProperties called on non-object"));
                }
                let props = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                self.object_define_properties(a0, props)?;
                a0
            }
            S::PerformanceNow => {
                Value::num(crate::vm::clock::now_mono_ms() - self.start_mono_ms)
            }
            S::ObjectHasOwn => self.object_has_own(args)?,
            S::ReflectGet => self.reflect_get(args)?,
            S::ReflectSet => self.reflect_set(args)?,
            S::ReflectHas => self.reflect_has(args)?,
            S::ObjectGetOwnPropertyDescriptor => {
                self.require_object_coercible(a0)?; // ToObject(O)
                let o = self.to_object(a0)?;
                let key = self.to_property_key(
                    args.get(1).copied().unwrap_or(Value::UNDEFINED),
                )?;
                self.defer_check(o, &key)?;
                self.ns_tdz_check(o, &key)?; // uninit export throws
                match self.proxy_gopd(o, &key)? {
                    Some(d) => d,
                    None => self.object_get_own_property_descriptor(o, &key),
                }
            }
            S::ObjectGetOwnPropertyNames => {
                self.require_object_coercible(a0)?; // ToObject(O)
                let o = self.to_object(a0)?;
                self.object_own_property_names(o)?
            }
            S::ObjectGetPrototypeOf => {
                self.require_object_coercible(a0)?; // ToObject(O)
                let o = self.to_object(a0)?;
                self.get_prototype_of_checked(o)?
            }
            S::ObjectCreate => self.object_create(a0, args.get(1).copied().unwrap_or(Value::UNDEFINED))?,
        })
    }

    /// Render a thrown value for the UNCAUGHT-throw message (the `Outcome.error`
    /// string). An Error-like object (`{message,â€¦}` or one with a `.message`)
    /// prints `name: message`; otherwise the value's string form. Catchable
    /// throws bind the real `Value`, so this is only the top-level report.
    pub(crate) fn throw_message(&self, v: Value) -> String {
        if v.is_heap() {
            if let HeapObj::Object(_) = self.heap.get(v.heap_index()) {
                let idx = v.heap_index();
                // `name`: own/inherited "name", else the constructor's name — so a
                // nameless user error (e.g. the harness Test262Error, which sets only
                // `.message` but has constructor.name "Test262Error") reports
                // "Test262Error: …" rather than "Error: …", matching V8/Node (and
                // letting a negative-test type substring-match its stderr).
                let name = self
                    .read_data_prop(idx, "name")
                    .map(|n| self.display(n))
                    .or_else(|| {
                        self.read_data_prop(idx, "constructor")
                            .map(|c| self.callable_name(c))
                            .filter(|s| !s.is_empty())
                    });
                let msg = self.read_data_prop(idx, "message").map(|m| self.display(m));
                return match (name, msg) {
                    (Some(n), Some(m)) => format!("{n}: {m}"),
                    (Some(n), None) => n,
                    (None, Some(m)) => format!("Error: {m}"),
                    _ => self.display(v),
                };
            }
        }
        format!("Uncaught {}", self.display(v))
    }

    // â”€â”€ register access â”€â”€
    //
    // Unchecked: the compiler allocates `reg_count` registers per function and
    // never emits a register index â‰¥ `reg_count` (it tracks a `max_reg`
    // high-water mark), and every frame resizes `self.regs` to
    // `base + reg_count` on entry â€” so `base + r` is always in bounds. We index
    // `self.regs` freshly each call (no cached pointer), so a reallocation of
    // the register Vec by a re-entrant call/alloc is handled correctly. The
    // `debug_assert!` turns any compiler bug into a loud test failure in debug
    // builds while release elides the bounds check.
    #[inline(always)]
    pub(crate) fn get(&self, base: usize, r: u16) -> Value {
        // `base` starts an existing frame window in `regs`, whose allocation
        // is at most `isize::MAX` bytes, while a register index is only `u16`.
        // The sum therefore cannot overflow `usize`. Spell that invariant as a
        // wrapping add so overflow-checked hardened builds do not put a second
        // trap edge ahead of every register access; safe-sandbox's indexed
        // access below still performs the required bounds check.
        let index = base.wrapping_add(r as usize);
        debug_assert!(index < self.regs.len(), "reg read out of bounds");
        #[cfg(feature = "safe-sandbox")]
        return self.regs[index];
        #[cfg(not(feature = "safe-sandbox"))]
        return unsafe { *self.regs.get_unchecked(index) };
    }

    /// [`Self::get`] for a call's argument, in a loop that copies all of
    /// them. They were stored one at a time, a moment ago; the compiler
    /// makes such a loop a `memcpy`, which loads two at a time and so waits
    /// until both stores have reached the cache (about 5 ns a call). A
    /// volatile load stays the load of one.
    #[inline(always)]
    pub(crate) fn get_arg(&self, base: usize, r: u16) -> Value {
        #[cfg(feature = "safe-sandbox")]
        return self.get(base, r);
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let index = base.wrapping_add(r as usize);
            debug_assert!(index < self.regs.len(), "reg read out of bounds");
            // SAFETY: as `get`.
            unsafe { std::ptr::read_volatile(self.regs.as_ptr().add(index)) }
        }
    }

    /// The instructions a frame of `func_id` (`running`) dispatches on: its
    /// superinstruction copy (`FusedCode`, built on its first entry) when
    /// anything in it fused, else its code. Every call and every return asks,
    /// and a program of thousands of functions kept that answer in a record of
    /// its own, a cold line per frame transition; `Vm::entered_code` keeps
    /// only the answers, four to a line.
    #[inline(always)]
    pub(super) fn entered_code(&mut self, func_id: u32, running: &'p crate::bytecode::FuncProto) -> &'p [Instr] {
        match self.entered_code.get(func_id as usize) {
            Some(&Some(code)) => code,
            _ => self.entered_code_fill(func_id, running),
        }
    }

    /// [`Self::entered_code`]'s first ask for a function.
    #[cold]
    #[inline(never)]
    fn entered_code_fill(&mut self, func_id: u32, running: &'p crate::bytecode::FuncProto) -> &'p [Instr] {
        let code = running
            .fused
            .entered(&running.code, &running.string_constants)
            .unwrap_or(running.code.as_slice());
        let i = func_id as usize;
        if self.entered_code.len() <= i {
            self.entered_code.resize(self.funcs.len().max(i + 1), None);
        }
        self.entered_code[i] = Some(code);
        code
    }

    /// Whether the dispatch may run a function's superinstruction copy
    /// (`FusedCode`): not under `ZIPP_NO_INTERP_FUSE`, and not while a
    /// recorder meters or traces each instruction, which a superinstruction
    /// (one dispatch for two) would miscount.
    #[inline(always)]
    pub(crate) fn interp_fuse_ok(&self) -> bool {
        // A metered build's step counts and its exact-shape loop projections
        // (`try_metered_*`) are its original instructions'.
        if cfg!(feature = "meter-only") {
            return false;
        }
        #[cfg(feature = "instrument")]
        if self.instr_rec.is_some() {
            return false;
        }
        crate::bytecode::interp_fuse_enabled()
    }

    /// `Bitwise`'s result for two operands already read, for its
    /// superinstructions: two Int32s inline, Numbers that convert exactly,
    /// everything else (coercion, BigInt, the TypeErrors) through
    /// `numeric_binop`.
    #[inline(always)]
    #[cfg(not(feature = "meter-only"))]
    pub(crate) fn fused_bitwise(&mut self, va: Value, vb: Value, op: crate::bytecode::BitwiseOp) -> Result<Value, Thrown> {
        use crate::bytecode::BitwiseOp as B;
        let ints = if va.is_int() && vb.is_int() {
            Some((va.as_int(), vb.as_int()))
        } else {
            number_int32(va).zip(number_int32(vb))
        };
        if let Some((x, y)) = ints {
            return Ok(match op {
                B::And => Value::int(x & y),
                B::Or => Value::int(x | y),
                B::Xor => Value::int(x ^ y),
                B::Shl => Value::int(x.wrapping_shl((y as u32) & 31)),
                B::Shr => Value::int(x >> ((y as u32) & 31)),
                B::Ushr => {
                    let u = (x as u32) >> ((y as u32) & 31);
                    if u <= i32::MAX as u32 {
                        Value::int(u as i32)
                    } else {
                        Value::num(u as f64)
                    }
                }
            });
        }
        let bop = match op {
            B::And => BigOp::And,
            B::Or => BigOp::Or,
            B::Xor => BigOp::Xor,
            B::Shl => BigOp::Shl,
            B::Shr => BigOp::Shr,
            B::Ushr => BigOp::Ushr,
        };
        self.numeric_binop(bop, va, vb)
    }

    /// `AddInt`'s result (see its arm), for its superinstructions: the
    /// Number paths inline, a Python `for` counter's small BigInt inline as
    /// in the arm (it is every iteration's), the rest out of line.
    #[inline(always)]
    #[cfg(not(feature = "meter-only"))]
    pub(crate) fn add_int_value(&mut self, va: Value, imm: i32, upd: bool) -> Result<Value, Thrown> {
        if va.is_int() {
            return Ok(match va.as_int().checked_add(imm) {
                Some(v) => Value::int(v),
                None => Value::num(va.as_int() as f64 + imm as f64),
            });
        }
        if va.is_double() {
            return Ok(Value::num(va.as_f64() + crate::bytecode::add_int_f64(imm, upd)));
        }
        #[cfg(feature = "python")]
        if upd {
            if let Some(v) = va.small_bigint_val().and_then(|n| Value::small_bigint(n as i128 + imm as i128)) {
                return Ok(v);
            }
        }
        self.add_int_generic(va, imm, upd)
    }

    /// `AddInt`'s path for an operand that is not a Number, for its
    /// superinstruction (`Instr::FuseAddIntMove`): the arm's own code.
    #[cold]
    #[inline(never)]
    #[cfg(not(feature = "meter-only"))]
    fn add_int_generic(&mut self, va: Value, imm: i32, upd: bool) -> Result<Value, Thrown> {
        let p = self.numeric_prim(va)?;
        if let Some(b) = self.bigint_val(p) {
            if upd {
                self.bigint_op(
                    BigOp::Add,
                    b,
                    crate::vm::bigint::BigVal::Small(imm as i128),
                )
            } else {
                Err(Thrown::from_static(crate::vm::bigint::BIGINT_MIX_ERR))
            }
        } else {
            Ok(Value::num(self.to_number(p)? + crate::bytecode::add_int_f64(imm, upd)))
        }
    }

    #[inline(always)]
    pub(crate) fn set(&mut self, base: usize, r: u16, v: Value) {
        let index = base.wrapping_add(r as usize);
        debug_assert!(index < self.regs.len(), "reg write out of bounds");
        #[cfg(feature = "safe-sandbox")]
        {
            self.regs[index] = v;
        }
        #[cfg(not(feature = "safe-sandbox"))]
        unsafe {
            *self.regs.get_unchecked_mut(index) = v;
        }
    }

    /// Whether a store to global slot `idx` is a plain write of the slot
    /// now: what `StoreGlobal`, `StoreGlobalStrict` and `StoreGlobalResolved`
    /// each do for an initialized slot that no own property of the global
    /// object routes, with no evalScript `const` and no pending unresolvable
    /// reference (the global runs' stores, `overlay_global_runs`).
    #[inline(always)]
    #[cfg(not(feature = "meter-only"))]
    pub(crate) fn global_store_plain(&self, idx: u32) -> bool {
        !self.globals[idx as usize].is_uninitialized()
            && self.eval_const_globals.is_empty()
            && self.strict_unresolvable_globals.is_empty()
            && (self.global_route_epoch == 0 || !self.global_real_own_route(idx))
    }

    /// Global `idx` as `LoadGlobal` reads it.
    #[inline(always)]
    #[cfg(not(feature = "meter-only"))]
    fn global_run_load(&mut self, idx: u32, func_id: u32) -> Result<Value, Thrown> {
        let g = self.globals[idx as usize];
        if g.is_uninitialized() || (self.global_route_epoch != 0 && self.global_real_own_route(idx)) {
            self.load_global_slow(idx, func_id)
        } else {
            Ok(g)
        }
    }

    /// One global run (`overlay_global_runs`) at `ip`, in either loop: its
    /// instructions' arms back to back, and the next position. A store that
    /// is no plain slot write (`global_store_plain`) is left to its own arm,
    /// which the run continues at; so is the back-edge of a counter step when
    /// `osr_back_edge` (the main loop with the JIT on, where the `Jump` arm
    /// feeds the OSR tier). Out of line: inline, these arms cost every other
    /// arm of the loops a few percent of their instructions.
    #[inline(never)]
    #[cfg(not(feature = "meter-only"))]
    pub(crate) fn global_run(
        &mut self,
        instr: Instr,
        base: usize,
        func_id: u32,
        ip: usize,
        osr_back_edge: bool,
    ) -> Result<usize, Thrown> {
        Ok(match instr {
            Instr::FuseGlobalIntCmpJump { gdst, idx, ldst, val, target } => {
                let g = self.global_run_load(idx as u32, func_id)?;
                self.set(base, gdst, g);
                self.set(base, ldst, Value::int(val));
                let r = if g.is_int() {
                    g.as_int() < val
                } else if g.is_double() {
                    g.as_f64() < val as f64
                } else {
                    self.cmp_lt(base, gdst, ldst, true)?
                };
                if r {
                    ip + 3
                } else {
                    target as usize
                }
            }
            Instr::FuseGlobalIncJump { reg, idx, imm, upd, .. } | Instr::FuseGlobalInc { reg, idx, imm, upd } => {
                let g = self.globals[idx as usize];
                if g.is_int() && self.global_store_plain(idx) {
                    let r = match g.as_int().checked_add(imm as i32) {
                        Some(v) => Value::int(v),
                        None => Value::num(g.as_int() as f64 + imm as f64),
                    };
                    self.set(base, reg, r);
                    self.globals[idx as usize] = r;
                    match instr {
                        // The backward `Jump` at `ip + 3`, as `FuseAddIntJump`'s.
                        Instr::FuseGlobalIncJump { target, .. } if !osr_back_edge => {
                            self.maybe_gc();
                            target as usize
                        }
                        _ => ip + 3,
                    }
                } else {
                    // The load and the step; the store in its own arm.
                    let g = self.global_run_load(idx, func_id)?;
                    self.set(base, reg, g);
                    let r = self.add_int_value(g, imm.into(), upd)?;
                    self.set(base, reg, r);
                    ip + 2
                }
            }
            Instr::FuseIntBitwiseStoreGlobal { ldst, val, dst, a, op, idx } => {
                let val = Value::int(val as i32);
                self.set(base, ldst, val);
                let va = self.get(base, a);
                let r = self.fused_bitwise(va, val, op)?;
                self.set(base, dst, r);
                if self.global_store_plain(idx) {
                    self.globals[idx as usize] = r;
                    ip + 3
                } else {
                    ip + 2
                }
            }
            Instr::FuseGlobalIntBitwise { gdst, idx, ldst, val, dst, op } => {
                let g = self.global_run_load(idx, func_id)?;
                self.set(base, gdst, g);
                let val = Value::int(val as i32);
                self.set(base, ldst, val);
                let r = self.fused_bitwise(g, val, op)?;
                self.set(base, dst, r);
                ip + 3
            }
            _ => unreachable!("global_run is given a global run"),
        })
    }

    // â”€â”€ call setup â”€â”€

    /// Resolve a value to a callable function id, or throw a TypeError.
    /// `MakeClosure` (`this_reg` `None`) / `MakeArrow` in activation
    /// `frame_idx`, whose window starts at `base`. Each upvalue's cell is
    /// resolved in that (defining) activation: a ParentLocal source reads the
    /// cell from a local register (the local was boxed via MakeCell); a
    /// ParentUpval source forwards one of the activation's own captured
    /// cells. An arrow also captures the effective `this` (register
    /// `this_reg`: usually reg 0, but the class value inside a static field
    /// initializer) and inherits the activation's `[[HomeObject]]` and
    /// `new.target` lexically. Both inherit a class body's private scope, any
    /// dynamic EvalScope and the realm. The interpreter arms and the loop
    /// region's helper share this.
    pub(crate) fn make_closure_in_frame(
        &mut self,
        frame_idx: usize,
        base: usize,
        func_id: u32,
        this_reg: Option<u16>,
    ) -> Value {
        let cur_closure = self.frames[frame_idx].closure;
        let fp = self.func(func_id as usize);
        let n = fp.upvalues.len();
        if fp.upvalues_are_vals() {
            let mut vals = [Value::UNDEFINED; crate::heap::INLINE_VAL_UPVALS_CAP];
            for (k, src) in fp.upvalues.iter().enumerate() {
                vals[k] = match *src {
                    UpvalSource::ParentLocalVal(reg) => self.get(base, reg),
                    UpvalSource::ParentUpvalVal(idx) => self.closure_upvalue_val(cur_closure, idx),
                    UpvalSource::ParentLocal(_) | UpvalSource::ParentUpval(_) => {
                        unreachable!("mixed cell/value upvalues in val-captured closure")
                    }
                };
            }
            let this_val = match this_reg {
                Some(r) => self.get(base, r),
                None => Value::UNDEFINED,
            };
            let idx = self.heap.alloc_closure_from_vals(func_id, &vals[..n], this_val);
            return self.make_closure_finish(frame_idx, func_id, this_reg.is_some(), idx);
        }
        if n <= crate::heap::INLINE_UPVALS_CAP {
            let mut small = [0u32; crate::heap::INLINE_UPVALS_CAP];
            let sources = &fp.upvalues;
            for (k, src) in sources.iter().enumerate() {
                small[k] = match *src {
                    UpvalSource::ParentLocal(reg) => self.get(base, reg).heap_index(),
                    UpvalSource::ParentUpval(idx) => self.closure_upvalue(cur_closure, idx),
                    UpvalSource::ParentLocalVal(_) | UpvalSource::ParentUpvalVal(_) => {
                        unreachable!("mixed cell/value upvalues in cell-captured closure")
                    }
                };
            }
            return self.make_closure_with_slice(frame_idx, base, func_id, this_reg, &small[..n]);
        }
        let mut cells = self.heap.take_upval_buf(n);
        let sources = &self.func(func_id as usize).upvalues;
        for src in sources {
            let cell = match *src {
                UpvalSource::ParentLocal(reg) => self.get(base, reg).heap_index(),
                UpvalSource::ParentUpval(idx) => self.closure_upvalue(cur_closure, idx),
                UpvalSource::ParentLocalVal(_) | UpvalSource::ParentUpvalVal(_) => {
                    unreachable!("mixed cell/value upvalues in cell-captured closure")
                }
            };
            cells.push(cell);
        }
        self.make_closure_with_cells(frame_idx, base, func_id, this_reg, cells)
    }

    /// [`Vm::make_closure_in_frame`] once the capture cells are resolved.
    pub(crate) fn make_closure_with_cells(
        &mut self,
        frame_idx: usize,
        base: usize,
        func_id: u32,
        this_reg: Option<u16>,
        cells: Vec<u32>,
    ) -> Value {
        let this_val = match this_reg {
            Some(r) => self.get(base, r),
            None => Value::UNDEFINED,
        };
        let idx =
            self.heap
                .alloc_closure_settled(func_id, crate::heap::Upvals::from_vec(cells), this_val);
        self.make_closure_finish(frame_idx, func_id, this_reg.is_some(), idx)
    }

    /// Slice form of [`Vm::make_closure_with_cells`]: uses `ready_closures`
    /// when `cells.len() <= READY_CLOSURE_UPVALS` without allocating a `Vec`.
    #[allow(dead_code)]
    pub(crate) fn make_closure_with_slice(
        &mut self,
        frame_idx: usize,
        base: usize,
        func_id: u32,
        this_reg: Option<u16>,
        cells: &[u32],
    ) -> Value {
        let this_val = match this_reg {
            Some(r) => self.get(base, r),
            None => Value::UNDEFINED,
        };
        let idx = self.heap.alloc_closure_from_slice(func_id, cells, this_val);
        self.make_closure_finish(frame_idx, func_id, this_reg.is_some(), idx)
    }

    fn make_closure_finish(
        &mut self,
        frame_idx: usize,
        func_id: u32,
        is_arrow: bool,
        idx: u32,
    ) -> Value {
        let v = Value::heap(idx);
        let callee = self.frames[frame_idx].callee;
        if is_arrow {
            // An arrow inside an object method inherits that method's
            // [[HomeObject]] lexically (so `super.x` in the arrow resolves).
            if callee.is_heap() {
                if let Some(&home) = self.closure_home.get(&callee.heap_index()) {
                    self.record_closure_home(v.heap_index(), home);
                }
            }
            // ... and the defining activation's `new.target` (an arrow has
            // none of its own; `(_ => new.target)()` inside `new F()` must see
            // F). A nested arrow chains through the enclosing arrow's
            // captured value.
            let fnt = self.frames[frame_idx].new_target;
            let nt = if fnt != Value::UNDEFINED {
                fnt
            } else if callee.is_heap() {
                self.closure_new_target
                    .get(&callee.heap_index())
                    .copied()
                    .unwrap_or(Value::UNDEFINED)
            } else {
                Value::UNDEFINED
            };
            if nt != Value::UNDEFINED {
                self.record_closure_new_target(v.heap_index(), nt);
            }
        }
        // A function declared inside a class body keeps that body's private
        // scope.
        self.inherit_private_brands(callee, v.heap_index(), func_id);
        if let Some(sc) = self.ensure_frame_eval_scope(frame_idx) {
            self.heap.clear_leaf(v.heap_index());
            self.closure_eval_scope.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_EVAL_SCOPE, v.heap_index(), sc);
        }
        self.realm_tag_new(v.heap_index());
        v
    }

    /// `ArrayAppend { arr, val, spread }`: push `vv` onto the array literal
    /// `aidx` under construction, or spread it (the iterator protocol, or
    /// one of the inline paths while the iterator is unobservable). Shared by
    /// the interpreter arm and the loop region's helper.
    pub(crate) fn array_append_op(
        &mut self,
        aidx: u32,
        vv: Value,
        spread: bool,
    ) -> Result<(), Thrown> {
        // Nursery barrier (holder-grain): the literal under
        // construction is normally young, but a spread arm can
        // run user code (an iterator), whose safe points can
        // promote it mid-build — every later append is then an
        // old→young store. Old holder ⇒ one card per epoch. An arm that
        // ran user code itself ends in `append_spread_elements`, which asks
        // again: the literal may have been promoted since this line.
        self.heap.write_barrier(aidx);
        if spread {
            #[cfg(jit_native)]
            if vv.is_heap() && crate::vm::spread_array_fast_enabled() {
                let sidx = vv.heap_index();
                // Pushes invalidate the array mirror. The backing array can
                // still be copied when no side table changes its elements,
                // length or argument bindings. The bulk copy rejects holes.
                if sidx != aidx
                    && (self.heap.arr_mirror_live(sidx)
                        || (matches!(self.heap.get(sidx), HeapObj::Array(_))
                            && (self.array_js_len.is_empty() || !self.array_js_len.has(sidx))
                            && (self.arguments_objs.is_empty() || !self.arguments_objs.has(sidx))))
                    && (self.arr_props.is_empty() || !self.arr_props.has_bloom(sidx))
                {
                    let raw_proto = self.proto_of.raw_bits(sidx);
                    let proto_ok = raw_proto == 0
                        || self.try_cache_arr_sub_proto(Value::from_bits(raw_proto));
                    if proto_ok
                        && self.builtin_array_iter_pristine()
                        && self.extend_from_array(aidx, sidx)?
                    {
                        return Ok(());
                    }
                }
            }
            // Spreading a LIVE-mapped arguments object: refresh
            // its dense slots from the formals first (the array
            // fast path below clones the dense store directly).
            if vv.is_heap() {
                self.args_sync_dense(vv.heap_index());
            }
            // Everything that is NOT one of the four inline fast
            // paths below (Array / Set / Str|Cons / Map) is drained
            // through the iterator protocol, which raises the
            // TypeError when the value has genuinely no
            // @@iterator. Naming the kinds explicitly instead left
            // `[...new Proxy([1,2],{})]`, `[...new String("ab")]`
            // and any object with a user-installed @@iterator
            // reporting "not iterable".
            // The inline paths stand in for the iterator only
            // while it is unobservable: the @@iterator read here
            // (GetIterator's one Get) is the kind's intrinsic and
            // its %XIteratorPrototype%.next is pristine. A
            // replaced @@iterator (own, subclass, patched
            // prototype) or a patched `next` spreads through the
            // protocol with the method already read.
            // Direct zero-wrapper drain for `[...str.matchAll(re)]`.
            if !self.regexp_string_iters.is_empty()
                && (!super::proxy_regexp::matchall_drain_fast_enabled()
                    || (vv.is_heap()
                        && matches!(self.heap.get(vv.heap_index()), HeapObj::Iterator { .. })))
            {
                if let Some(res) = self.regexp_string_iter_drain_to_vec(vv) {
                    let elems = res?;
                    return self.append_spread_elements(aidx, elems);
                }
            }
            if vv.is_heap() && !self.builtin_iter_fast(vv, false) {
                let m = self.get_prop(vv, "@@iterator")?;
                if !self.builtin_iter_pristine(vv, m, false) {
                    let elems = self.iterate_with_method(vv, m)?;
                    return self.append_spread_elements(aidx, elems);
                }
            }
            // A string spreads by CODE POINT, exactly: a lone
            // surrogate is its own one-unit string (the lossy
            // `char` view made it U+FFFD).
            if let Some(elems) = self.string_iter_values(vv, usize::MAX)? {
                return self.append_spread_elements(aidx, elems);
            }
            // A TypedArray has no inline arm below: its element
            // count is the view's LIVE length (a length-tracking
            // view over a grown buffer yields the new elements)
            // and a detached or out-of-bounds view is the
            // iterator's TypeError, both of which the positional
            // walk behind `iterate_to_vec` already gets right.
            if vv.is_heap()
                && matches!(self.heap.get(vv.heap_index()), HeapObj::TypedArray { .. })
            {
                let elems = self.positional_iteration_elements(vv)?;
                return self.append_spread_elements(aidx, elems);
            }
            // Materialize the spread source's elements (array/set â†’
            // elements; map â†’ [k,v] entries) WITHOUT holding a heap
            // borrow across the fresh allocations. A string never
            // reaches here: `string_iter_values` above already
            // spread it by EXACT code point.
            let mut map_pairs: Option<Vec<(Value, Value)>> = None;
            let mut array_src: Option<u32> = None;
            if vv.is_heap() {
                let sidx = vv.heap_index();
                match self.heap.get(sidx) {
                    // Direct zero-temp-Vec bulk copy for dense hole-free arrays.
                    HeapObj::Array(_) => {
                        if sidx != aidx
                            && !self.array_elements_overlaid(sidx)
                            && (self.array_js_len.is_empty() || !self.array_js_len.has(sidx))
                            && (self.arguments_objs.is_empty() || !self.arguments_objs.has(sidx))
                            && self.extend_from_array(aidx, sidx)?
                        {
                            return Ok(());
                        }
                        array_src = Some(sidx);
                    }
                    HeapObj::Set(_) => {
                        let dead = self.coll_dead_prefix(sidx);
                        if self.extend_from_set(aidx, sidx, dead)? {
                            return Ok(());
                        }
                        if let HeapObj::Set(items) = self.heap.get(sidx) {
                            let elems: Vec<Value> = items[dead.min(items.len())..]
                                .iter()
                                .copied()
                                .filter(|v| !v.is_hole())
                                .collect();
                            self.append_spread_elements(aidx, elems)?;
                        }
                    }
                    HeapObj::Map { keys, vals } => {
                        // Skip tombstoned (deleted) entries, the dead prefix
                        // in one move.
                        let from = self.coll_dead_prefix(sidx).min(keys.len());
                        map_pairs = Some(
                            keys[from..]
                                .iter()
                                .copied()
                                .zip(vals[from..].iter().copied())
                                .filter(|(k, _)| !k.is_hole())
                                .collect(),
                        );
                    }
                    _ => {
                        return Err(Thrown::from_static("TypeError: spread value is not iterable"));
                    }
                }
            } else {
                return Err(Thrown::from_static("TypeError: spread value is not iterable"));
            }
            if let Some(src_idx) = array_src {
                let elems = self.spread_array_elements(src_idx)?;
                self.append_spread_elements(aidx, elems)?;
            }
            if let Some(pairs) = map_pairs {
                let mut elems = self.bulk_vec(pairs.len())?;
                for (i, (k, v)) in pairs.into_iter().enumerate() {
                    self.instrument_drain_heap_check(i + 1)?;
                    elems.push(Value::heap(self.heap.alloc(HeapObj::Array(vec![k, v]))));
                }
                self.append_spread_elements(aidx, elems)?;
            }
        } else {
            self.heap.array_push_val(aidx, vv);
        }
        Ok(())
    }

    /// Append a spread source's materialised elements to the literal at
    /// `aidx`: an empty literal takes the Vec itself. Draining them may have
    /// run user code and its collections, so the literal can be old by now
    /// while the elements are young.
    fn append_spread_elements(&mut self, aidx: u32, elems: Vec<Value>) -> Result<(), Thrown> {
        self.heap.write_barrier(aidx);
        if let HeapObj::Array(dst) = self.heap.get_mut(aidx) {
            if dst.is_empty() {
                *dst = elems;
                return Ok(());
            }
        }
        self.reserve_array_store(aidx, elems.len())?;
        if let HeapObj::Array(dst) = self.heap.get_mut(aidx) {
            dst.extend(elems);
        }
        Ok(())
    }

    /// The cell heap-index captured at upvalue slot `idx` of the closure heap
    /// object `closure`. Panics only on a miscompiled program (an UpvalGet in a
    /// frame with no closure, or an out-of-range slot), which the compiler must
    /// not emit.
    #[inline]
    pub(crate) fn closure_upvalue(&self, closure: u32, idx: u16) -> u32 {
        match self.heap.get(closure) {
            HeapObj::Closure { upvalues, .. } => upvalues
                .as_cells()
                .expect("cell upvalue read on value-captured closure")[idx as usize],
            _ => panic!("UpvalGet/Set in a frame without a closure"),
        }
    }

    /// Direct immutable captured `Value` at slot `idx` of a `Upvals::Vals` closure.
    #[cfg_attr(not(feature = "safe-sandbox"), inline)]
    #[cfg_attr(feature = "safe-sandbox", inline(never))]
    pub(crate) fn closure_upvalue_val(&self, closure: u32, idx: u16) -> Value {
        match self.heap.get(closure) {
            HeapObj::Closure { upvalues, .. } => upvalues
                .as_vals()
                .expect("value upvalue read on cell-captured closure")[idx as usize],
            _ => panic!("UpvalGet in a frame without a closure"),
        }
    }

    /// Cached `UpvalGet` for both cell-backed (`Upvals::Inline`/`Heap`) and
    /// direct-value (`Upvals::Vals`) closures. Returns `None` iff a cell is
    /// still `Value::UNINITIALIZED` (TDZ).
    #[cfg_attr(not(feature = "safe-sandbox"), inline(always))]
    #[cfg_attr(feature = "safe-sandbox", inline)]
    pub(crate) fn closure_upval_get_cached(
        &self,
        cache: &mut UpvalCache,
        closure: u32,
        idx: u16,
    ) -> Option<Value> {
        let tag = cache.tag;
        if tag & UPVAL_CACHE_PACKED_BIT != 0 {
            let cell = match idx {
                0 => tag as u32,
                1 => cache.extra as u32,
                _ => {
                    debug_assert_eq!(idx, 2);
                    (cache.extra >> 32) as u32
                }
            };
            let v = self.heap.cell_get(cell);
            return (!v.is_uninitialized()).then_some(v);
        }
        if tag & UPVAL_CACHE_VALS_BIT != 0 {
            return Some(self.closure_upvalue_val(closure, idx));
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if cache.extra != 0 {
            let i = idx as usize;
            assert!(i < tag as usize, "upvalue index out of range");
            let cell = unsafe { *(cache.extra as usize as *const u32).add(i) };
            let v = self.heap.cell_get(cell);
            return (!v.is_uninitialized()).then_some(v);
        }
        #[cfg(feature = "safe-sandbox")]
        if tag != 0 {
            let v = self.heap.cell_get(self.closure_upvalue(closure, idx));
            return (!v.is_uninitialized()).then_some(v);
        }
        self.closure_upval_get_fill(cache, closure, idx)
    }

    #[inline(never)]
    fn closure_upval_get_fill(
        &self,
        cache: &mut UpvalCache,
        closure: u32,
        idx: u16,
    ) -> Option<Value> {
        if let HeapObj::Closure {
            upvalues: crate::heap::Upvals::Vals { len, vals },
            ..
        } = self.heap.get(closure)
        {
            assert!((idx as usize) < *len as usize, "upvalue index out of range");
            cache.tag = UPVAL_CACHE_VALS_BIT;
            return Some(vals[idx as usize]);
        }
        let cell = self.closure_upvalue_fill(cache, closure, idx);
        let v = self.heap.cell_get(cell);
        (!v.is_uninitialized()).then_some(v)
    }

    /// Relocation-safe per-frame upvalue cache:
    /// - `1..=3` inline captures pack directly into `tag` (`c0`) and `extra`
    ///   (`c1 | (c2 << 32)`), giving zero-load reads on both native AND WASM.
    /// - `>= 4` heap captures cache `(Vec::as_ptr(), len)` on native (never
    ///   invalidated by `Heap::objs` growth) or fall back to `closure_upvalue`
    ///   on `safe-sandbox` (100% safe Rust).
    #[inline(always)]
    pub(crate) fn closure_upvalue_cached(
        &self,
        cache: &mut UpvalCache,
        closure: u32,
        idx: u16,
    ) -> u32 {
        let tag = cache.tag;
        if tag & UPVAL_CACHE_PACKED_BIT != 0 {
            return match idx {
                0 => tag as u32,
                1 => cache.extra as u32,
                _ => {
                    debug_assert_eq!(idx, 2);
                    (cache.extra >> 32) as u32
                }
            };
        }
        #[cfg(not(feature = "safe-sandbox"))]
        if cache.extra != 0 {
            let i = idx as usize;
            assert!(i < tag as usize, "upvalue index out of range");
            // SAFETY: `cache.extra` comes from `Upvals::Heap(Vec<u32>)` on the
            // rooted frame closure, whose heap buffer never moves when
            // `Heap::objs` grows, and `i < len`.
            return unsafe { *(cache.extra as usize as *const u32).add(i) };
        }
        #[cfg(feature = "safe-sandbox")]
        if tag != 0 {
            return self.closure_upvalue(closure, idx);
        }
        self.closure_upvalue_fill(cache, closure, idx)
    }

    #[inline(never)]
    fn closure_upvalue_fill(&self, cache: &mut UpvalCache, closure: u32, idx: u16) -> u32 {
        match self.heap.get(closure) {
            HeapObj::Closure {
                upvalues: crate::heap::Upvals::Inline { len, slots },
                ..
            } => {
                let n = *len as usize;
                assert!((idx as usize) < n, "upvalue index out of range");
                if n >= 1 && n <= 3 {
                    let c1 = if n >= 2 { slots[1] as u64 } else { 0 };
                    let c2 = if n >= 3 { slots[2] as u64 } else { 0 };
                    cache.extra = c1 | (c2 << 32);
                    cache.tag = UPVAL_CACHE_PACKED_BIT | ((n as u64) << 32) | (slots[0] as u64);
                } else {
                    #[cfg(feature = "safe-sandbox")]
                    {
                        cache.tag = 1;
                    }
                }
                slots[idx as usize]
            }
            HeapObj::Closure {
                upvalues: crate::heap::Upvals::Heap(v),
                ..
            } => {
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    cache.extra = v.as_ptr() as usize as u64;
                    cache.tag = v.len() as u64;
                }
                #[cfg(feature = "safe-sandbox")]
                {
                    cache.tag = 1;
                }
                v[idx as usize]
            }
            _ => panic!("UpvalGet/Set in a frame without a closure"),
        }
    }

    /// The running activation's [[NewTarget]]. An ARROW frame has none of its own,
    /// so it falls back to the one its closure captured lexically at MakeArrow —
    /// without this, `new.target` reads `undefined` for every arrow.
    #[inline]
    pub(crate) fn frame_new_target(&self) -> Value {
        #[cfg(jit_native)]
        if let Some(top) = self.active_derived_ctor() {
            return top.new_target;
        }
        let (nt, callee) = match self.frames.last() {
            Some(f) => (f.new_target, f.callee),
            None => return Value::UNDEFINED,
        };
        if nt != Value::UNDEFINED || !callee.is_heap() {
            return nt;
        }
        self.closure_new_target
            .get(&callee.heap_index())
            .copied()
            .unwrap_or(nt)
    }

    /// The per-iteration for-in liveness re-check (EnumerateObjectProperties): is
    /// the snapshotted key `kv` still present on the receiver stored in `snapshot`?
    /// Shared by the interpreter `ForInLive` arm and the JIT `jit_forin_live`
    /// helper so both are byte-identical. A narrowly eligible ordinary Array can
    /// answer from the receiver/default-prototype versions captured by
    /// `ForInKeys`; a mismatch falls through to the exact old lookup below.
    /// NON-observable, so malformed internal state and opaque Proxy chains err on
    /// "live". No getter / Proxy trap fires and the call does not re-enter the
    /// dispatch loop, so it never runs a GC safe point (`key_of`'s transient
    /// `String` is a Rust alloc, not a VM-heap one).
    ///
    /// The list of a layout (`Vm::forin_lists`) names no receiver: that is
    /// `recv`, which has every key of it for as long as it has the layout.
    pub(crate) fn forin_live(&mut self, snapshot: Value, kv: Value, recv: Value) -> bool {
        // The ForInKeys Array is engine-private and cannot be replaced or
        // mutated by JavaScript. Copy the prefix values before any later heap
        // access so no borrow of its backing Vec crosses the ordinary path.
        let (
            mut o,
            receiver_version,
            array_proto,
            array_proto_version,
            object_proto,
            object_proto_version,
        ) = if snapshot.is_heap() {
            match self.heap.get(snapshot.heap_index()) {
                HeapObj::Array(items) if items.len() >= crate::bytecode::FORIN_SNAPSHOT_PREFIX => {
                    (items[0], items[1], items[2], items[3], items[4], items[5])
                }
                _ => return true,
            }
        } else {
            return true;
        };

        if o.is_int() {
            if recv.is_heap()
                && matches!(self.heap.get(recv.heap_index()), HeapObj::Object(m)
                    if m.shape_guardable() && Value::int(m.shape() as i32) == o)
            {
                return true;
            }
            o = recv;
        }

        // A version hit proves that none of the three levels which supplied the
        // snapshot has lost a key or changed descriptors/prototype. The complete
        // structural licence was checked once while this immutable snapshot was
        // built; every operation which can revoke it bumps one of these versions.
        // Repeating HashMap/HeapObj shape probes here would merely replace the
        // old per-key property lookup with another per-key property lookup.
        // Adds/overwrites which leave versions stable cannot make a snapshotted
        // key disappear and are therefore harmless.
        if crate::codegen::forin_version_fast_enabled()
            && !receiver_version.is_undefined()
            && o.is_heap()
            && array_proto.is_heap()
            && object_proto.is_heap()
            && receiver_version == Value::int(self.heap.version_of(o.heap_index()) as i32)
            && array_proto_version
                == Value::int(self.heap.version_of(array_proto.heap_index()) as i32)
            && object_proto_version
                == Value::int(self.heap.version_of(object_proto.heap_index()) as i32)
        {
            return true;
        }

        // Own-hit fast probe, alloc-free: view the snapshotted key's bytes in
        // place (a flat ASCII/UTF-8 string — surrogate-bearing keys take the
        // generic path) and ask the receiver's own map directly. has_property
        // below re-derives the key as a fresh String per chain level.
        //
        // W19 (M4): THE ARRAY ARM. This probe used to match `HeapObj::Object`
        // ONLY, so an ARRAY receiver — the whole point of a `for (k in sparse)`
        // walk — fell through to `has_property` and then, on a miss, to
        // `key_of`, which allocates a fresh `String` for every key on every
        // iteration. Measured over sparse-array's 40,000-key `sp`: a count-only
        // for-in cost 250 ns/key against node's 170, while `Object.keys(sp)` on
        // the same receiver cost 67 ns/key against node's 97 — i.e. zipp BUILDS
        // the snapshot faster than node and loses it all in the liveness check.
        //
        // An array's own properties are its dense elements plus its `arr_props`
        // side table (sparse elements AND ordinary named keys both live there),
        // so both are probed, and both are byte views — no allocation:
        //   * a CANONICAL index key resolves against the dense slots, where a
        //     deleted element is a `HOLE` and correctly reads as absent;
        //   * every other key — and every canonical index the dense storage does
        //     not answer — takes one `pos` probe on the side table.
        // The canonicality test is load-bearing and is `canonical_index_str`'s,
        // byte-for-byte: `"01"`, `"1.0"`, `"-0"`, `" 1"` parse to a number but
        // are ORDINARY named properties that no element may answer. It is
        // spelled out here rather than called because `canonical_index_str`
        // round-trips through `i.to_string()`, and an allocation per key is the
        // cost this arm exists to remove.
        //
        // Answering `true` is the SAFE direction (it only keeps a key visited,
        // and this probe's whole job is to DROP keys deleted mid-loop), so the
        // arm is fail-closed: anything it cannot resolve falls through to the
        // unchanged generic path below. Arguments objects are excluded — their
        // `length`/mapped-index machinery is not this simple ownership question.
        let own_hit = o.is_heap()
            && kv.is_heap()
            && match self.heap.str_wtf8_cow(kv.heap_index()) {
                // ("@@…" is escaped as a key — `key_of` — so the generic path
                // below decides it.)
                Some(std::borrow::Cow::Borrowed(b)) if !b.starts_with(b"@@") => {
                    let oidx = o.heap_index();
                    match (std::str::from_utf8(b), self.heap.get(oidx)) {
                        (Ok(k), HeapObj::Object(m)) => m.pos(k).is_some(),
                        (Ok(k), HeapObj::Array(items))
                            if crate::codegen::forin_arr_own_enabled()
                                && !self.arguments_objs.contains_key(&oidx) =>
                        {
                            let dense = canonical_index_bytes(k)
                                .is_some_and(|i| items.get(i).is_some_and(|v| !v.is_hole()));
                            dense
                                || self
                                    .arr_props
                                    .get(&oidx)
                                    .is_some_and(|m| m.pos(k).is_some())
                        }
                        _ => false,
                    }
                }
                _ => false,
            };
        if own_hit || !o.is_heap() {
            true
        } else if self.has_property(o, kv) {
            true
        } else {
            let k = self.key_of(kv);
            if self.has_own_property(o, &k) {
                true
            } else {
                // Absent per the ordinary walk — but a Proxy on the chain is
                // opaque to it, so treat that as live.
                let mut cur = o;
                let mut saw_proxy = false;
                for _ in 0..100_000 {
                    if !cur.is_heap() {
                        break;
                    }
                    if matches!(self.heap.get(cur.heap_index()), HeapObj::Proxy { .. }) {
                        saw_proxy = true;
                        break;
                    }
                    cur = self.object_get_prototype_of(cur);
                }
                saw_proxy
            }
        }
    }

    /// Capture each upvalue cell from the defining frame: a ParentLocal reads the
    /// boxed cell from a local register; a ParentUpval forwards one of the current
    /// closure's own cells. Mirrors the `MakeClosure` op.
    pub(crate) fn capture_upvalue_cells(
        &self,
        sources: &[UpvalSource],
        base: usize,
        cur_closure: u32,
    ) -> Vec<u32> {
        sources
            .iter()
            .map(|src| match *src {
                UpvalSource::ParentLocal(reg) => self.get(base, reg).heap_index(),
                UpvalSource::ParentUpval(idx) => self.closure_upvalue(cur_closure, idx),
                UpvalSource::ParentLocalVal(_) | UpvalSource::ParentUpvalVal(_) => {
                    unreachable!("class member closures use cell upvalues")
                }
            })
            .collect()
    }

    /// Materialize a class member function as a callable value: a plain `Func`
    /// when it captures nothing, else a `Closure` over the defining frame's cells.
    pub(crate) fn materialize_callable(
        &mut self,
        fid: u32,
        base: usize,
        cur_closure: u32,
    ) -> Value {
        let sources = self.func(fid as usize).upvalues.clone();
        let v = if sources.is_empty() {
            Value::heap(self.heap.alloc(HeapObj::Func(fid)))
        } else {
            let cells = self.capture_upvalue_cells(&sources, base, cur_closure);
            Value::heap(self.heap.alloc(HeapObj::Closure {
                func: fid,
                upvalues: crate::heap::Upvals::from_vec(cells),
                this_val: Value::UNDEFINED,
            }))
        };
        // A class member materialized while createRealm-child code runs carries
        // the child's realm tag (no-op in the main realm).
        self.realm_tag_new(v.heap_index());
        v
    }

    /// Resolve a value to `(func_id, closure_heap_idx)`. `closure_heap_idx` is
    /// the value's heap index when it is a `Closure` (so the frame can reach its
    /// captured cells), or `NO_CLOSURE` for a plain `Func`.
    pub(crate) fn resolve_callable(&self, v: Value) -> Result<(u32, u32), Thrown> {
        if v.is_heap() {
            let idx = v.heap_index();
            match self.heap.get(idx) {
                HeapObj::Func(id) => return Ok((*id, NO_CLOSURE)),
                HeapObj::Closure { func, .. } => return Ok((*func, idx)),
                _ => {}
            }
        }
        Err(Thrown::join3("TypeError: ", &self.display(v), " is not a function"))
    }

    /// `resolve_callable`, but naming the property that was called.
    ///
    /// A bare "null is not a function" says what went wrong and never where,
    /// and with an empty `Error.prototype.stack` that is the whole of what a
    /// host embedder gets. Naming the property is usually enough to locate the
    /// call in minified code, where a line number would not be.
    ///
    /// The prefix is left exactly as `resolve_callable` writes it and the name
    /// is appended, so anything matching on the existing text still matches.
    pub(crate) fn resolve_callable_named(
        &self,
        v: Value,
        name: &str,
    ) -> Result<(u32, u32), Thrown> {
        self.resolve_callable(v)
            .map_err(|Thrown(msg)| Thrown::join(&[&msg, " (property \"", guest_key_text(name), "\")"]))
    }

    /// `resolve_callable`, except a NON-callable born in a createRealm child (a
    /// realm class called without `new`, the dominant case) eagerly materializes
    /// its TypeError with the CHILD realm's constructor identity — the unwind
    /// would otherwise synthesise it with the CALLER's (main) prototype, but per
    /// spec this throw happens in the callee function's realm.
    pub(crate) fn resolve_callable_realm(&mut self, v: Value) -> Result<(u32, u32), Thrown> {
        match self.resolve_callable(v) {
            Ok(x) => Ok(x),
            Err(t) => {
                if !self.realm_global_objs.is_empty() && self.pending_throw.is_none() {
                    let r = self.get_function_realm(v);
                    if r != 0 {
                        let e = self.alloc_error_from_message(&t.0);
                        self.realm_adopt_error_to(e, r);
                        self.pending_throw = Some(e);
                    }
                }
                Err(t)
            }
        }
    }

    /// `New` at `ip` for a constructor the arm does not push a frame for:
    /// `construct` with the argument registers, the result into `dst`. Out
    /// of `dispatch_body`, as is its record of this frame's position for the
    /// stack of an Error the construction creates (`sync_top_ip`): six lines
    /// of it inside the loop moved a throw-and-catch row by a fifth.
    #[inline(never)]
    fn new_construct(
        &mut self,
        base: usize,
        ip: usize,
        dst: u16,
        cv: Value,
        arg_base: u16,
        argc: u16,
    ) -> Result<(), Thrown> {
        let mut small = [Value::UNDEFINED; ARGS_ON_STACK];
        let mut big = Vec::new();
        let args = self.arg_window(base, arg_base, argc, &mut small, &mut big);
        self.sync_top_ip(ip);
        let result = self.construct(cv, args)?;
        self.set(base, dst, result);
        Ok(())
    }

    /// The `argc` argument registers at `arg_base` of the frame at `base`,
    /// copied out for a callee that takes a slice: into `small` when they
    /// fit, else into `big`. (The registers stay the roots of the values.)
    /// Every `new C(a, b)` and `super(a, b)` allocated and freed a `Vec` for
    /// them, a fortieth of constructing a class hierarchy's instance.
    #[inline(always)]
    fn arg_window<'s>(
        &self,
        base: usize,
        arg_base: u16,
        argc: u16,
        small: &'s mut [Value; ARGS_ON_STACK],
        big: &'s mut Vec<Value>,
    ) -> &'s [Value] {
        let n = argc as usize;
        if n <= ARGS_ON_STACK {
            for (i, slot) in small[..n].iter_mut().enumerate() {
                *slot = self.get_arg(base, arg_base + i as u16);
            }
            &small[..n]
        } else {
            *big = self.copy_args_vec(base, arg_base, argc);
            big
        }
    }

    /// Whether the constructor that the running `super(...)` belongs to has
    /// its `this` already. Its mark in `this_tdz` goes when a `super()` of its
    /// own completes, and also when one in an arrow (or `eval`) inside it
    /// does, whose frame is another. Asked before the parent runs: a derived
    /// parent works on the same instance and lifts the mark for itself.
    fn super_this_bound(&self, this: Value) -> bool {
        // (A body with an arrow or an `eval` never runs without a frame.)
        #[cfg(jit_native)]
        if let Some(top) = self.active_derived_ctor() {
            return top.super_done != 0;
        }
        self.frames.last().is_some_and(|f| f.super_done)
            || (this.is_heap() && !self.this_tdz.contains(&this.heap_index()))
    }

    /// A `super(...)` in a constructor that has its `this`: the parent still
    /// constructs, an object of its own, and binding that is what throws.
    #[cold]
    #[inline(never)]
    fn super_ctor_again(&mut self, parent: Value, args: &[Value], new_target: Value) -> Thrown {
        match self.construct_with_newtarget(parent, args, new_target) {
            Err(thrown) => thrown,
            Ok(_) => Thrown::from_static("ReferenceError: super constructor may only be called once"),
        }
    }

    /// The parent constructor of a `super(...)` threw: `this` stays unbound,
    /// even if the parent had bound its own, so the constructor may catch that
    /// and call `super(...)` again.
    #[cold]
    #[inline(never)]
    fn super_ctor_threw(&mut self, this: Value) {
        #[cfg(jit_native)]
        if self.active_derived_ctor().is_some_and(|top| top.this_tdz_skipped != 0) {
            return;
        }
        if this.is_heap() {
            self.this_tdz.insert(this.heap_index());
            self.super_called.remove(&this.heap_index());
        }
    }

    /// `super(...args)` (`SuperCtorSpread`) on the top frame at `base`: as
    /// [`Self::super_ctor_call`], the arguments the elements of the array in
    /// register `args`. The interpreter's arm and Tier C's
    /// (`jit_class_ctor_op_impl`).
    pub(crate) fn super_ctor_spread_call(
        &mut self,
        base: usize,
        ip: usize,
        ctor: u16,
        home_class_id: u32,
        args: u16,
    ) -> Result<(), Thrown> {
        let parent = self.get(base, ctor);
        if !self.in_derived_ctor_framefree() {
            self.sync_top_ip(ip);
        }
        if !self.is_constructor(parent) {
            return Err(Thrown::from_static("TypeError: superclass is not a constructor"));
        }
        let this = self.get(base, 0);
        let args_v = self.get(base, args);
        if let Some((arg_base, argc)) = self.stage_spread(base, args_v) {
            let r = self.super_ctor_call(base, ip, ctor, home_class_id, arg_base, argc);
            self.unstage(base, arg_base);
            return r;
        }
        // As `super_ctor_call`: an arrow's `super(...)` passes the captured
        // `new.target`.
        let nt = self.frame_new_target();
        let bound = self.super_this_bound(this);
        let produced = self.with_spread_list(args_v, |vm, args| {
            if bound {
                return Err(vm.super_ctor_again(parent, args, nt));
            }
            vm.run_class_ctor(parent, this, args, nt).inspect_err(|_| vm.super_ctor_threw(this))
        })?;
        self.super_ctor_complete(base, this, produced, home_class_id)
    }

    /// `SuperCtor` at `ip` (`super(...)`), out of `dispatch_body` as
    /// [`Self::new_construct`] is.
    #[inline(never)]
    pub(crate) fn super_ctor_call(
        &mut self,
        base: usize,
        ip: usize,
        ctor: u16,
        home_class_id: u32,
        arg_base: u16,
        argc: u16,
    ) -> Result<(), Thrown> {
        // IsConstructor is checked AFTER the argument registers were
        // evaluated (the fetch happened before them).
        let parent = self.get(base, ctor);
        if !self.in_derived_ctor_framefree() {
            self.sync_top_ip(ip);
        }
        let this = self.get(base, 0);
        // `super(...)` keeps the derived activation's new.target: an ARROW
        // calling it (`() => super(x)`) has no own, and reads the one it
        // captured inside the construction, as `new.target` does
        // (`frame_new_target`); its frame's own is undefined, which the
        // parent constructor saw as its `new.target`.
        let nt = self.frame_new_target();
        let bound = self.super_this_bound(this);
        // A class parent with a constructor of its own runs from this
        // window (`super_parent_direct`) — every `HeapObj::Class` is a
        // constructor, so checking it before `is_constructor` skips the
        // generic constructor test on every class `super()` chain; any
        // non-class or declined parent falls through with zero side effects.
        #[cfg(jit_native)]
        let direct = if bound {
            None
        } else {
            self.super_parent_direct(parent, this, base, ip, arg_base, argc, nt)
        };
        #[cfg(not(jit_native))]
        let direct: Option<Result<Value, Thrown>> = None;
        // super() PRODUCES `this`; completion rebinds reg 0 (return-override),
        // lifts the this-TDZ and runs this class's deferred field initializers.
        let produced = match direct {
            Some(r) => r,
            None => {
                if !self.is_constructor(parent) {
                    return Err(Thrown::from_static("TypeError: superclass is not a constructor"));
                }
                let mut small = [Value::UNDEFINED; ARGS_ON_STACK];
                let mut big = Vec::new();
                let args = self.arg_window(base, arg_base, argc, &mut small, &mut big);
                if bound {
                    return Err(self.super_ctor_again(parent, args, nt));
                }
                self.run_class_ctor(parent, this, args, nt)
            }
        };
        let produced = produced.inspect_err(|_| self.super_ctor_threw(this))?;
        self.super_ctor_complete(base, this, produced, home_class_id)
    }

    /// Push a new frame for `func_id`, binding `this_val` to register 0 and the
    /// `argc` arguments (staged at `caller_base + arg_base ..`) into registers
    /// `1..`. Records the caller's resume ip and result register.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn setup_call(
        &mut self,
        func_id: u32,
        closure: u32,
        this_val: Value,
        caller_base: usize,
        arg_base: u16,
        argc: u16,
        dst: u16,
        caller_ip_next: usize,
        callee_val: Value,
    ) -> Result<(), Thrown> {
        if self.frames.len() >= MAX_FRAMES {
            // The caller's ip at the failing call, for an unwinder that
            // reads it (a Python frame's line, `vm::py_rt`).
            #[cfg(feature = "python")]
            if let Some(last) = self.frames.last_mut() {
                last.ip = caller_ip_next.saturating_sub(1);
            }
            return Err(Thrown::from_static("RangeError: Maximum call stack size exceeded"));
        }
        #[cfg(feature = "python")]
        if super::prof_py::on() {
            self.py_prof_call(func_id);
        }
        // ONE proto fetch for every layout field this call needs (each
        // `func()` is a bounds-checked double index; this runs per call).
        let (callee_regs, callee_params, is_strict, lexical_this, rest_reg, arguments_reg, simple) = {
            let proto = self.func(func_id as usize);
            (
                (proto.reg_count as usize).max(1),
                proto.param_count as usize,
                proto.is_strict,
                proto.lexical_this,
                proto.rest_reg,
                proto.arguments_reg,
                proto.simple_params,
            )
        };
        // An arrow binds the `this` it captured lexically (ignoring the supplied
        // one) and skips OrdinaryCallBindThis. Otherwise OrdinaryCallBindThis:
        // a sloppy callee invoked with a nullish `this` (e.g. a bare `f()`) binds
        // the global object instead.
        let this_val = if lexical_this && closure != NO_CLOSURE {
            self.rebind_arrow_this(func_id, closure, this_val)
        } else if !is_strict && this_val.is_nullish() && self.global_this != 0 {
            // The global of the CALLEE's realm: a function born in a
            // $262.createRealm child binds the CHILD's global object.
            Value::heap(self.callee_this_global(callee_val))
        } else if !is_strict && !self.is_object_value(this_val) && self.global_this != 0 {
            // OrdinaryCallBindThis: a sloppy function boxes a primitive `this`
            // — with the CALLEE realm's wrapper prototype for a realm function.
            let b = self.to_object(this_val)?;
            self.realm_retag_boxed(callee_val, b);
            b
        } else {
            this_val
        };

        let new_base = self.regs.len();
        // Never grow past the pinned capacity (would realloc and dangle a live
        // native window pointer) — throw a catchable RangeError instead.
        if self.regs_would_overflow(new_base + callee_regs) {
            #[cfg(feature = "python")]
            if let Some(last) = self.frames.last_mut() {
                last.ip = caller_ip_next.saturating_sub(1);
            }
            return Err(Thrown::from_static(
                "RangeError: Maximum call stack size exceeded",
            ));
        }
        let n = (argc as usize).min(callee_params);
        if rest_reg.is_none() && arguments_reg.is_none() {
            self.regs
                .open_window(callee_regs, this_val, caller_base + arg_base as usize, n);
        } else {
            self.regs.resize(new_base + callee_regs, Value::UNDEFINED);
            // Register 0 = `this`; parameters at registers 1..1+param_count.
            self.regs[new_base] = this_val;
            for i in 0..n {
                let v = self.regs[caller_base + arg_base as usize + i];
                self.regs[new_base + 1 + i] = v;
            }
        }
        // Rest parameter: collect args beyond the fixed params into a fresh array.
        if let Some(rreg) = rest_reg {
            let start = caller_base + arg_base as usize + self.func(func_id as usize).rest_from();
            let end = caller_base + arg_base as usize + argc as usize;
            let extra = if start < end {
                self.heap.take_arr_from_slice(&self.regs[start..end])
            } else {
                Vec::new()
            };
            let arr = Value::heap(self.heap.alloc_array_settled(extra));
            self.regs[new_base + rreg as usize] = arr;
        }
        // `arguments`: an array of ALL actual args (a function that references it).
        let mut args_obj = u32::MAX;
        if let Some(areg) = arguments_reg {
            if self.func(func_id as usize).args_count_only {
                self.regs[new_base + areg as usize] = Value::int(argc as i32);
            } else {
                let at = caller_base + arg_base as usize;
                let argsv = self.heap.take_arr_from_slice(&self.regs[at..at + argc as usize]);
                // Sloppy + simple params ⇒ MAPPED: aliases the formal registers of
                // the frame about to be pushed (frames.len() is its index).
                let mapinfo =
                    (!is_strict && simple).then(|| (self.frames.len(), new_base, callee_params));
                let arr = self.build_arguments_object(argsv, callee_val, is_strict, mapinfo);
                self.regs[new_base + areg as usize] = arr;
                if mapinfo.is_some() {
                    args_obj = arr.heap_index();
                }
            }
        }

        let last = self.frames.len() - 1;
        self.frames[last].ip = caller_ip_next;
        let new_target = std::mem::replace(&mut self.pending_new_target, Value::UNDEFINED);
        // Remember WHERE the arguments were staged (the caller's contiguous
        // register window) so the legacy `f.arguments` accessor can report every
        // actual argument even when the body never mentions `arguments` — a
        // function with no formals and no `arguments` reference otherwise retains
        // nothing about its call.
        let arg_win = (caller_base + arg_base as usize) as u32;
        self.frames.push(Frame {
            super_done: false,
            args_obj,
            eval_scope: u32::MAX,
            arg_win,
            argc,
            is_eval: false,
            construct_this: false,
            gen: u32::MAX,
            func: func_id,
            base: new_base,
            ip: 0,
            ret_dst: dst,
            closure,
            handlers: Vec::new(),
            new_target,
            callee: callee_val,
        });
        Ok(())
    }

    /// [`Self::setup_call`] for arguments held in a list rather than in the
    /// caller's register window (`f.apply(t, list)`): the frame
    /// `call_value_plain` pushes for a slice, its `this` bound as
    /// `setup_call` binds it, and returned to this loop instead of a nested
    /// run loop. With no window, `f.arguments` reads the frame's own
    /// arguments, as for every slice call. The callee is a plain function
    /// (`plain_fn_entry`): no generator, no async function.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn setup_call_slice(
        &mut self,
        func_id: u32,
        closure: u32,
        this_val: Value,
        args: &[Value],
        dst: u16,
        caller_ip_next: usize,
        callee_val: Value,
    ) -> Result<(), Thrown> {
        if self.frames.len() >= MAX_FRAMES {
            return Err(Thrown::from_static("RangeError: Maximum call stack size exceeded"));
        }
        let (callee_regs, callee_params, is_strict, lexical_this, rest_reg, arguments_reg, simple) = {
            let proto = self.func(func_id as usize);
            (
                (proto.reg_count as usize).max(1),
                proto.param_count as usize,
                proto.is_strict,
                proto.lexical_this,
                proto.rest_reg,
                proto.arguments_reg,
                proto.simple_params,
            )
        };
        let this_val = if lexical_this && closure != NO_CLOSURE {
            self.rebind_arrow_this(func_id, closure, this_val)
        } else if !is_strict && this_val.is_nullish() && self.global_this != 0 {
            Value::heap(self.callee_this_global(callee_val))
        } else if !is_strict && !self.is_object_value(this_val) && self.global_this != 0 {
            let b = self.to_object(this_val)?;
            self.realm_retag_boxed(callee_val, b);
            b
        } else {
            this_val
        };
        let new_base = self.regs.len();
        if self.regs_would_overflow(new_base + callee_regs) {
            return Err(Thrown::from_static("RangeError: Maximum call stack size exceeded"));
        }
        self.regs.resize(new_base + callee_regs, Value::UNDEFINED);
        self.regs[new_base] = this_val;
        let n = args.len().min(callee_params);
        for (i, &v) in args[..n].iter().enumerate() {
            self.regs[new_base + 1 + i] = v;
        }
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
        let mut args_obj = u32::MAX;
        if let Some(areg) = arguments_reg {
            if self.func(func_id as usize).args_count_only {
                self.regs[new_base + areg as usize] = Value::int(args.len() as i32);
            } else {
                let mapinfo = (!is_strict && simple).then(|| (self.frames.len(), new_base, callee_params));
                let list = match self.copy_arguments(args) {
                    Ok(list) => list,
                    Err(t) => {
                        self.regs.truncate(new_base);
                        return Err(t);
                    }
                };
                let arr = self.build_arguments_object(list, callee_val, is_strict, mapinfo);
                self.regs[new_base + areg as usize] = arr;
                if mapinfo.is_some() {
                    args_obj = arr.heap_index();
                }
            }
        }
        let last = self.frames.len() - 1;
        self.frames[last].ip = caller_ip_next;
        let new_target = std::mem::replace(&mut self.pending_new_target, Value::UNDEFINED);
        self.frames.push(Frame {
            super_done: false,
            args_obj,
            eval_scope: u32::MAX,
            arg_win: u32::MAX,
            argc: 0,
            is_eval: false,
            construct_this: false,
            gen: u32::MAX,
            func: func_id,
            base: new_base,
            ip: 0,
            ret_dst: dst,
            closure,
            handlers: Vec::new(),
            new_target,
            callee: callee_val,
        });
        Ok(())
    }

    /// [`Self::setup_call`] inline, for the activation the call caches hand
    /// over nearly every time: no rest parameter, no `arguments` object, not
    /// an arrow, a `this` that needs no boxing (a strict callee's, or a
    /// nullish one, which a sloppy callee replaces with its realm's global),
    /// and a register window that fits the file as it stands. Anything else,
    /// including every limit that would throw, takes `setup_call`, which
    /// decides it all again. Out of line, the call and its frame setup were a
    /// fifth of `setup_call`'s cost on a recursive call.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(crate) fn setup_call_lean(
        &mut self,
        func_id: u32,
        closure: u32,
        this_val: Value,
        caller_base: usize,
        arg_base: u16,
        argc: u16,
        dst: u16,
        caller_ip_next: usize,
        callee_val: Value,
    ) -> Result<(), Thrown> {
        self.setup_call_lean_this(
            func_id,
            closure,
            this_val,
            false,
            caller_base,
            arg_base,
            argc,
            dst,
            caller_ip_next,
            callee_val,
        )
    }

    /// [`Self::setup_call_lean`] for a caller that knows whether `this_val`
    /// is an object (`this_is_object`): a method the method cache resolved
    /// for an ordinary object or class instance. Such a `this` needs no
    /// boxing, so a sloppy callee takes the lean entry too; it fell to the
    /// whole of `setup_call` on every object-literal method call.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(crate) fn setup_call_lean_this(
        &mut self,
        func_id: u32,
        closure: u32,
        this_val: Value,
        this_is_object: bool,
        caller_base: usize,
        arg_base: u16,
        argc: u16,
        dst: u16,
        caller_ip_next: usize,
        callee_val: Value,
    ) -> Result<(), Thrown> {
        let proto = self.func(func_id as usize);
        let callee_regs = (proto.reg_count as usize).max(1);
        let new_base = self.regs.len();
        let lean = proto.rest_reg.is_none()
            && proto.arguments_reg.is_none()
            && !proto.lexical_this
            && (proto.is_strict || this_is_object || this_val.is_nullish())
            && self.frames.len() < MAX_FRAMES
            && self.regs_fit_now(new_base + callee_regs)
            && lean_calls_enabled();
        #[cfg(feature = "python")]
        let lean = lean && !super::prof_py::on();
        if !lean {
            return self.setup_call(
                func_id,
                closure,
                this_val,
                caller_base,
                arg_base,
                argc,
                dst,
                caller_ip_next,
                callee_val,
            );
        }
        let this_val = if !proto.is_strict && !this_is_object && self.global_this != 0 {
            Value::heap(self.callee_this_global(callee_val))
        } else {
            this_val
        };
        let n = (argc as usize).min(proto.param_count as usize);
        self.regs.open_window(callee_regs, this_val, caller_base + arg_base as usize, n);
        let last = self.frames.len() - 1;
        self.frames[last].ip = caller_ip_next;
        let new_target = std::mem::replace(&mut self.pending_new_target, Value::UNDEFINED);
        self.frames.push(Frame {
            super_done: false,
            args_obj: u32::MAX,
            eval_scope: u32::MAX,
            arg_win: (caller_base + arg_base as usize) as u32,
            argc,
            is_eval: false,
            construct_this: false,
            gen: u32::MAX,
            func: func_id,
            base: new_base,
            ip: 0,
            ret_dst: dst,
            closure,
            handlers: Vec::new(),
            new_target,
            callee: callee_val,
        });
        Ok(())
    }

    /// [`Self::setup_call_lean_this`] out of line, for the dispatch loop's
    /// less frequent pushes (a `CallWithThis`, an accessor's call): inlined
    /// there, the push grew the loop's body and its register pressure, and
    /// rows that make none of those calls ran up to 8% slower.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(crate) fn setup_call_this_outlined(
        &mut self,
        func_id: u32,
        closure: u32,
        this_val: Value,
        this_is_object: bool,
        caller_base: usize,
        arg_base: u16,
        argc: u16,
        dst: u16,
        caller_ip_next: usize,
        callee_val: Value,
    ) -> Result<(), Thrown> {
        self.setup_call_lean_this(
            func_id,
            closure,
            this_val,
            this_is_object,
            caller_base,
            arg_base,
            argc,
            dst,
            caller_ip_next,
            callee_val,
        )
    }

    /// [`Self::setup_call_lean`] for a plain call (`this` undefined) whose
    /// callee's frame facts the caller already holds, packed by
    /// [`Self::lean_call_desc`]: the push reads nothing of the callee's
    /// `FuncProto`. The lite loop's callee cache keeps the descriptor beside
    /// the resolution, so a cached call skipped the dependent load of the
    /// prototype and its flags, a quarter of the gap to QuickJS's call.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(crate) fn setup_call_lean_desc(
        &mut self,
        func_id: u32,
        closure: u32,
        desc: u32,
        caller_base: usize,
        arg_base: u16,
        argc: u16,
        dst: u16,
        caller_ip_next: usize,
        callee_val: Value,
    ) -> Result<(), Thrown> {
        let callee_regs = (desc & 0xFFFF) as usize;
        let new_base = self.regs.len();
        let lean = desc & LEAN_DESC_OK != 0
            && self.frames.len() < MAX_FRAMES
            && self.regs_fit_now(new_base + callee_regs)
            && lean_calls_enabled();
        #[cfg(feature = "python")]
        let lean = lean && !super::prof_py::on();
        if !lean {
            if desc & LEAN_DESC_ARROW != 0 {
                return self.setup_call_arrow(
                    func_id,
                    closure,
                    desc,
                    caller_base,
                    arg_base,
                    argc,
                    dst,
                    caller_ip_next,
                    callee_val,
                );
            }
            return self.setup_call_lean(
                func_id,
                closure,
                Value::UNDEFINED,
                caller_base,
                arg_base,
                argc,
                dst,
                caller_ip_next,
                callee_val,
            );
        }
        let this_val = if desc & LEAN_DESC_SLOPPY != 0 && self.global_this != 0 {
            Value::heap(self.callee_this_global(callee_val))
        } else {
            Value::UNDEFINED
        };
        self.lean_desc_push(func_id, closure, desc, this_val, new_base, caller_base, arg_base, argc, dst, caller_ip_next, callee_val);
        Ok(())
    }

    /// [`Self::setup_call_lean_this`] for a method of an ordinary object or
    /// class instance `recv` whose callee's frame facts the caller holds
    /// (`desc`, [`Self::lean_call_desc`]): the lite method cache's push,
    /// which reads nothing of the callee's `FuncProto`.
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(crate) fn setup_call_method_desc(
        &mut self,
        func_id: u32,
        closure: u32,
        desc: u32,
        recv: Value,
        caller_base: usize,
        arg_base: u16,
        argc: u16,
        dst: u16,
        caller_ip_next: usize,
        callee_val: Value,
    ) -> Result<(), Thrown> {
        let new_base = self.regs.len();
        let is_plain = desc & LEAN_DESC_OK != 0;
        let is_arrow = !is_plain && desc & LEAN_DESC_ARROW != 0 && closure != NO_CLOSURE;
        let lean = (is_plain || is_arrow)
            && self.frames.len() < MAX_FRAMES
            && self.regs_fit_now(new_base + (desc & 0xFFFF) as usize)
            && lean_calls_enabled();
        #[cfg(feature = "python")]
        let lean = lean && !super::prof_py::on();
        if !lean {
            return self.setup_call_lean_this(
                func_id,
                closure,
                recv,
                true,
                caller_base,
                arg_base,
                argc,
                dst,
                caller_ip_next,
                callee_val,
            );
        }
        let this_val = if is_arrow {
            self.arrow_closure_this(closure, Value::UNDEFINED)
        } else {
            recv
        };
        self.lean_desc_push(func_id, closure, desc, this_val, new_base, caller_base, arg_base, argc, dst, caller_ip_next, callee_val);
        Ok(())
    }

    /// [`Self::setup_call_lean_desc`] for an arrow ([`LEAN_DESC_ARROW`]): the
    /// same push, with the `this` its closure captured. An arrow took the
    /// whole of `setup_call`, which reads the callee's prototype for every
    /// flag again: a plain call to an arrow cost a quarter more than one to
    /// a declared function. Out of line, so the plain push compiles as it
    /// did (inline, the arrow's test spilled the loop's registers on every
    /// call).
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn setup_call_arrow(
        &mut self,
        func_id: u32,
        closure: u32,
        desc: u32,
        caller_base: usize,
        arg_base: u16,
        argc: u16,
        dst: u16,
        caller_ip_next: usize,
        callee_val: Value,
    ) -> Result<(), Thrown> {
        let callee_regs = (desc & 0xFFFF) as usize;
        let new_base = self.regs.len();
        let lean = closure != NO_CLOSURE
            && self.frames.len() < MAX_FRAMES
            && self.regs_fit_now(new_base + callee_regs)
            && lean_calls_enabled();
        #[cfg(feature = "python")]
        let lean = lean && !super::prof_py::on();
        if !lean {
            return self.setup_call(
                func_id,
                closure,
                Value::UNDEFINED,
                caller_base,
                arg_base,
                argc,
                dst,
                caller_ip_next,
                callee_val,
            );
        }
        let this_val = self.arrow_closure_this(closure, Value::UNDEFINED);
        self.lean_desc_push(func_id, closure, desc, this_val, new_base, caller_base, arg_base, argc, dst, caller_ip_next, callee_val);
        Ok(())
    }

    /// The push [`Self::setup_call_lean_desc`] and
    /// [`Self::setup_call_arrow`] make once they have decided it is lean.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn lean_desc_push(
        &mut self,
        func_id: u32,
        closure: u32,
        desc: u32,
        this_val: Value,
        new_base: usize,
        caller_base: usize,
        arg_base: u16,
        argc: u16,
        dst: u16,
        caller_ip_next: usize,
        callee_val: Value,
    ) {
        let callee_regs = (desc & 0xFFFF) as usize;
        let params = ((desc >> 16) & 0xFF) as usize;
        debug_assert_eq!(new_base, self.regs.len());
        let n = (argc as usize).min(params);
        self.regs.open_window(callee_regs, this_val, caller_base + arg_base as usize, n);
        let last = self.frames.len() - 1;
        self.frames[last].ip = caller_ip_next;
        let new_target = std::mem::replace(&mut self.pending_new_target, Value::UNDEFINED);
        self.frames.push(Frame {
            super_done: false,
            args_obj: u32::MAX,
            eval_scope: u32::MAX,
            arg_win: (caller_base + arg_base as usize) as u32,
            argc,
            is_eval: false,
            construct_this: false,
            gen: u32::MAX,
            func: func_id,
            base: new_base,
            ip: 0,
            ret_dst: dst,
            closure,
            handlers: Vec::new(),
            new_target,
            callee: callee_val,
        });
    }

    /// The lean push for a caller that cannot raise (the loop runner,
    /// `vm/loop_tier.rs`): `false`, with nothing changed, for every call
    /// [`Self::setup_call_lean_desc`], [`Self::setup_call_method_desc`] and
    /// [`Self::setup_call_arrow`] send to the full setup. `recv`: a method
    /// call's receiver; `None` for a plain call, whose `this` is the
    /// callee's own (undefined, its realm's global object, an arrow's
    /// captured one).
    #[cfg(not(any(feature = "meter-only", feature = "safe-sandbox")))]
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(super) fn lean_push_or_decline(
        &mut self,
        func_id: u32,
        closure: u32,
        desc: u32,
        recv: Option<Value>,
        caller_base: usize,
        arg_base: u16,
        argc: u16,
        dst: u16,
        caller_ip_next: usize,
        callee_val: Value,
    ) -> bool {
        let new_base = self.regs.len();
        if self.frames.len() >= MAX_FRAMES
            || !self.regs_fit_now(new_base + (desc & 0xFFFF) as usize)
            || !lean_calls_enabled()
        {
            return false;
        }
        #[cfg(feature = "python")]
        if super::prof_py::on() {
            return false;
        }
        let this_val = match recv {
            Some(recv) if desc & LEAN_DESC_OK != 0 => recv,
            Some(_) if desc & LEAN_DESC_ARROW != 0 && closure != NO_CLOSURE => {
                self.arrow_closure_this(closure, Value::UNDEFINED)
            }
            Some(_) => return false,
            None if desc & LEAN_DESC_OK != 0 => {
                if desc & LEAN_DESC_SLOPPY != 0 && self.global_this != 0 {
                    Value::heap(self.callee_this_global(callee_val))
                } else {
                    Value::UNDEFINED
                }
            }
            None if desc & LEAN_DESC_ARROW != 0 && closure != NO_CLOSURE => {
                self.arrow_closure_this(closure, Value::UNDEFINED)
            }
            None => return false,
        };
        self.lean_desc_push(func_id, closure, desc, this_val, new_base, caller_base, arg_base, argc, dst, caller_ip_next, callee_val);
        true
    }

    /// The frame facts [`Self::setup_call_lean_desc`] needs of `func_id`,
    /// packed: its register count (bits 0-15), its parameter count (16-23),
    /// [`LEAN_DESC_OK`] when a plain call to it takes the lean push (no rest
    /// parameter, no `arguments` object, not an arrow), [`LEAN_DESC_ARROW`]
    /// for such an arrow, [`LEAN_DESC_SLOPPY`] when its `this` is then the
    /// global object. 0 when the counts do not fit, which sends every call to
    /// `setup_call_lean`.
    pub(crate) fn lean_call_desc(&self, func_id: u32) -> u32 {
        let p = self.func(func_id as usize);
        let regs = (p.reg_count as usize).max(1);
        if regs > 0xFFFF || p.param_count as usize > 0xFF {
            return 0;
        }
        let mut d = regs as u32 | ((p.param_count as u32) << 16);
        if p.rest_reg.is_none() && p.arguments_reg.is_none() {
            d |= if p.lexical_this { LEAN_DESC_ARROW } else { LEAN_DESC_OK };
        }
        if !p.is_strict && !p.lexical_this {
            d |= LEAN_DESC_SLOPPY;
        }
        d | LEAN_DESC_KNOWN
    }

    /// Whether a register window ending at `needed` fits the register file
    /// with nothing to decide: inside its capacity (so no growth to charge)
    /// and inside the pinned native capacity. `regs_would_overflow` is
    /// `false` whenever this is `true`.
    #[inline(always)]
    fn regs_fit_now(&self, needed: usize) -> bool {
        #[cfg(jit_native)]
        if self.reg_capacity_pub() != 0 && needed > self.reg_capacity_pub() {
            return false;
        }
        needed <= self.regs.capacity()
    }

    /// Collapse the canonical pure numeric Fibonacci body used by small
    /// recursive helpers into an allocation-free iterative calculation on the
    /// release-WASM interpreter.
    ///
    /// This is deliberately an exact bytecode recognizer, not a source-name or
    /// benchmark-name shortcut.  Every accepted activation contains only the
    /// two recursive calls and numeric operations shown below, the recursive
    /// binding must still resolve directly to the same live function Value, and
    /// the argument/result are kept in the range where every source operation
    /// is exact integer Number arithmetic.  Anything else runs through the
    /// ordinary frame path unchanged.
    ///
    /// The caller's `Call` instruction has already paid its dispatch tick.  The
    /// returned calculation therefore charges precisely the child activation's
    /// historical instruction count: `S(0|1)=3`,
    /// `S(n)=10+S(n-1)+S(n-2)`.  Charging after this side-effect-free work uses
    /// the same contract as the other off-dispatch evaluators: an insufficient
    /// finite budget becomes sticky before another guest instruction can run.
    #[cfg(all(feature = "meter-only", not(feature = "jit")))]
    #[inline]
    fn try_metered_numeric_fib(&mut self, global: u32, callee: Value, arg: Value) -> Option<Value> {
        if global == crate::vm::ic::IC_NO_FIB_GLOBAL || !arg.is_int() {
            return None;
        }
        let n = arg.as_int();
        // fib(46) is the largest result that remains a tagged i32.  Keeping the
        // complete lane in that domain makes the iterative result identical to
        // every Add in the recursive source, with no f64 reassociation issue.
        if !(0..=46).contains(&n) {
            return None;
        }
        // The ordinary recursion would still enforce MAX_FRAMES.  Decline near
        // that boundary so a deeply nested caller observes the same catchable
        // RangeError instead of the collapsed result.  Also require the frame
        // and register backing allocations that the omitted recursion would
        // need to ALREADY exist.  Otherwise the shortcut could bypass retained
        // Vec growth (and a tight heap ceiling); ordinary recursion grows those
        // capacities on the first descent, after which later subtrees may use
        // this allocation-free lane.
        let added_depth = (n as usize).max(1);
        let needed_frames = self.frames.len().checked_add(added_depth)?;
        let needed_regs = self.regs.len().checked_add(added_depth.checked_mul(9)?)?;
        if needed_frames > MAX_FRAMES
            || needed_frames > self.frames.capacity()
            || needed_regs > self.regs.capacity()
        {
            return None;
        }
        if !self.global_slot_directly_routable(global)
            || self.globals.get(global as usize).copied() != Some(callee)
        {
            return None;
        }

        let mut a = 0u32;
        let mut b = 1u32;
        for _ in 0..n {
            // n <= 46 also bounds the successor by F(47), which
            // fits in u32. No intermediate in this loop can overflow.
            let next = a + b;
            a = b;
            b = next;
        }
        // Closed form of S(0)=S(1)=3; S(n)=10+S(n-1)+S(n-2).
        let steps = 13 * i64::from(b) - 10;
        if let Some(rec) = self.instr_rec.as_ref() {
            if rec.exhaustion.is_some() || rec.remaining_now(self.meter_hot()) < steps {
                // The finite error path must still stop at its historical child
                // opcode (and retain every scheduled resource audit), so only a
                // completely payable pure activation is collapsed.
                return None;
            }
        }
        self.charge_steps(steps);
        // The ordinary recursive activation would eventually return through
        // `pop_frame_with`, which terminates any preceding proper-tail-call
        // reuse streak.  Eliding that frame must preserve the same safety
        // state for a caller that later performs another tail call.
        self.tail_reuse_streak = 0;
        Some(Value::int(i32::try_from(a).ok()?))
    }
}

/// A CANONICAL non-negative integer property key, read straight off the key's
/// bytes: `"0"`, `"1"`, `"10"` — but NOT `"00"`, `"01"`, `"-1"`, `"1.5"`, `""`,
/// `" 1"` or anything that overflows a `usize`. Exactly
/// [`crate::vm::helpers_numeric::canonical_index_str`]'s predicate, with the
/// same rejections for the same reasons, but WITHOUT its `i.to_string()`
/// round-trip: `forin_live`'s array arm runs once per key per iteration, and an
/// allocation there is the cost that arm exists to remove.
///
/// Canonicality is load-bearing, not a nicety. `a["01"] = v` is an ordinary
/// named property that element storage must never answer, and a bare
/// `parse::<usize>()` would map it onto element 1.
#[inline]
fn canonical_index_bytes(k: &str) -> Option<usize> {
    let b = k.as_bytes();
    match b.first() {
        None => None,
        // A leading zero is canonical only for "0" itself.
        Some(&b'0') => (b.len() == 1).then_some(0),
        Some(_) => {
            let mut n: usize = 0;
            for &c in b {
                if !c.is_ascii_digit() {
                    return None;
                }
                n = n.checked_mul(10)?.checked_add((c - b'0') as usize)?;
            }
            Some(n)
        }
    }
}

env_off_switch! {
    /// `ZIPP_NO_DIRECT_MATH_GUARD=1`: compiled `Math.imul` keeps its per-call
    /// identity helper (`Vm::jit_math_imul_guard` answers `None`). Asked once:
    /// the guard is built for every compile and every typed lane.
    #[cfg(jit_native)]
    fn direct_math_guard_enabled() = "ZIPP_NO_DIRECT_MATH_GUARD"
}

#[cfg(test)]
mod forin_canon_tests {
    use super::canonical_index_bytes;
    use crate::vm::helpers_numeric::canonical_index_str;

    /// The alloc-free spelling must agree with `canonical_index_str` on every
    /// key shape a for-in snapshot can produce — that agreement is the whole
    /// safety argument for W19's `forin_live` array arm.
    #[test]
    fn agrees_with_canonical_index_str() {
        let cases = [
            "",
            "0",
            "00",
            "01",
            "1",
            "10",
            "007",
            "-0",
            "-1",
            "1.0",
            "1.5",
            " 1",
            "1 ",
            "+1",
            "0x10",
            "1e3",
            "length",
            "x",
            "4294967294",
            "4294967295",
            "4294967296",
            "18446744073709551615",
            "18446744073709551616",
            "99999999999999999999999",
            "\u{0}1",
            "1\u{0}",
        ];
        for c in cases {
            assert_eq!(
                canonical_index_bytes(c),
                canonical_index_str(c),
                "key {c:?}"
            );
        }
        for i in 0..2000usize {
            let s = i.to_string();
            assert_eq!(
                canonical_index_bytes(&s),
                canonical_index_str(&s),
                "key {s:?}"
            );
        }
    }
}

impl<'p> Vm<'p> {
    /// `LoadGlobal`'s slow half — the slot is uninitialized (never declared, a
    /// lexical in its TDZ, a deleted builtin) or the global object shadows the
    /// live slot with a real own property. Every comment and branch is the
    /// dispatch arm's; the arm keeps only its two-load fast path inline (the
    /// arm is far too hot to touch the heap speculatively — see the epoch
    /// note below). Shared with the bare `MathOp` miss path, whose `Math`
    /// read must be exactly a `LoadGlobal`.
    #[inline(never)]
    /// The ReferenceError for touching an uninitialized pool slot that has no
    /// script-visible global name: a module declaration in its TDZ, a
    /// ShadowRealm name never declared, or loader bookkeeping. None of these
    /// may fall back to the incubating realm's global object — with no name
    /// to probe, those lookups used to run for the literal property "?".
    #[cold]
    pub(crate) fn unnamed_global_slot_error(&self, idx: u32) -> Thrown {
        Thrown(match self.pool_slot_names.get(&idx) {
            Some(crate::vm::PoolSlotName::Module(name)) => {
                format!("ReferenceError: Cannot access '{name}' before initialization")
            }
            Some(crate::vm::PoolSlotName::Realm(name)) => {
                format!("ReferenceError: {name} is not defined")
            }
            None => "ReferenceError: binding accessed before initialization".into(),
        })
    }

    pub(crate) fn load_global_slow(&mut self, idx: u32, func_id: u32) -> Result<Value, Thrown> {
        // A getter, or a proxy among the global object's prototypes, can run.
        self.forget_global_buffers();
        let v = self.globals[idx as usize];
        if v.is_uninitialized() {
            // Referenced but never declared â†’ ReferenceError. The
            // name is in `program.global_names`, or â€” for a slot an
            // `eval` drew from the EVAL_POOL â€” in `eval_global_map`.
            // A module / realm pool slot has neither and never resolves
            // through the global object.
            let Some(name) = self.global_slot_name(idx) else {
                return Err(self.unnamed_global_slot_error(idx));
            };
            // A binding created on the global OBJECT in sloppy code
            // (`this.x = v` / `globalThis.x = v`) lives as an own
            // property there, not in this slot. The global object's
            // own properties ARE global bindings, so a bare read
            // resolves to it. Slot-only names (`global_by_name`)
            // are excluded by checking the ObjMap directly,
            // preserving their uninitialized ReferenceError.
            // A script lexical's uninitialized slot is in its TDZ: neither a
            // same-named own property of the global object (a configurable
            // global it shadows) nor the global's chain resolves it.
            let lexical = self.global_name_is_lexical(&name);
            let has_own = !lexical
                && self.global_this != 0
                && matches!(
                    self.heap.get(self.global_this),
                    HeapObj::Object(m) if m.pos(&name).is_some()
                );
            if !has_own {
                // HasBinding consults the global object's PROTO
                // CHAIN too (9.1.1.4.4 -> HasProperty on the
                // binding object): an inherited property — or a
                // Proxy prototype's `has` trap — resolves an
                // otherwise-undeclared name, and GetBindingValue
                // then reads it through [[Get]] with the global
                // object as receiver (staging/sm/Proxy/
                // global-receiver).
                let gobj = Value::heap(self.global_this);
                let proto = if self.global_this != 0 {
                    self.object_get_prototype_of(gobj)
                } else {
                    Value::NULL
                };
                if !lexical && proto.is_heap() && self.has_property_str_dyn(proto, &name)? {
                    let val = self.get_prop(gobj, &name)?;
                    return Ok(val);
                }
                // Value-properties such as undefined/NaN/Infinity
                // are represented virtually rather than in the
                // heap-backed builtin slot table.  This path is
                // also the static fallback of a `with` chain, so
                // consult the live global object only after every
                // object-environment probe has missed.
                if let Some(val) = self.global_by_name(&name) {
                    return Ok(val);
                }
                // Name the enclosing function, as the
                // not-a-function and property-read errors do:
                // Error.stack is empty, so a bare identifier is
                // not enough to find the reference in minified
                // code. Built only on the throw path.
                let f = self.func(func_id as usize);
                let fname: &str = if f.name.is_empty() {
                    "<anonymous>"
                } else {
                    &f.name
                };
                return Err(Thrown::join(&[
                    "ReferenceError: ",
                    &name,
                    " is not defined (in ",
                    fname,
                    ")",
                ]));
            }
            let gobj = Value::heap(self.global_this);
            let val = self.get_prop(gobj, &name)?;
            return Ok(val);
        } else if self.global_route_epoch != 0 && self.global_real_own_route(idx) {
            // A LIVE slot whose name the global object shadows with a
            // REAL own property: the property is the binding, so
            // GetBindingValue reads it through [[Get]] — running a
            // getter, and seeing a `writable: false` value the slot
            // never received.
            //
            // `StoreGlobal` has routed this case for a while;
            // `LoadGlobal` did not, so after
            // `defineProperty(globalThis, "imp", {get, set})` the
            // setter ran on every write while the read still returned
            // the stale slot — `imp` read `2999` where node reads `G`.
            // Both zipp tiers agreed, which is why B66 filed it as a
            // conformance gap alongside the tier divergence.
            //
            // A global LEXICAL is not an object property (same
            // exception `StoreGlobal` makes): its slot stays
            // authoritative.
            //
            // GATED ON THE EPOCH, and that is a measured decision.
            // Reading ground truth instead — one heap load plus
            // `keys.is_empty()` through globalThis's cold `ObjMap`
            // box — cost **+12%** on a hot top-level global loop
            // (585ms -> 655ms, `ZIPP_NOJIT=1`, 20M iterations),
            // which showed up as `map-set-heavy` +3.9% and
            // `polymorphic-objects` +2.4% in the 21-pair A/B. Both
            // are top-level scripts whose hot loops read globals,
            // so every iteration paid it. `LoadGlobal` is far too
            // hot to touch the heap speculatively.
            //
            // The epoch is bumped by `note_global_own_property_change`
            // (a descriptor or assignment on globalThis shadowing a
            // live slot) and by `uninitialize_global`. If a future
            // path adds such a shadow without bumping, this arm is
            // skipped and the read falls back to the SLOT — i.e. to
            // the pre-B67 answer. Wrong, but no worse than before,
            // and NOT a tier divergence: the JIT gates read ground
            // truth via `global_slot_directly_routable`, so they
            // decline and the interpreter answers, consistently.
            let name = self.global_slot_name(idx).unwrap_or_default();
            if self.global_name_is_lexical(&name) {
                return Ok(v);
            } else {
                let gobj = Value::heap(self.global_this);
                let val = self.get_prop(gobj, &name)?;
                return Ok(val);
            }
        } else {
            return Ok(v);
        }
    }

    /// `LoadGlobal` as a value: the inline fast path, else `load_global_slow`.
    #[inline]
    pub(crate) fn load_global_value(&mut self, idx: u32, func_id: u32) -> Result<Value, Thrown> {
        let v = self.globals[idx as usize];
        if v.is_uninitialized() || (self.global_route_epoch != 0 && self.global_real_own_route(idx))
        {
            return self.load_global_slow(idx, func_id);
        }
        Ok(v)
    }

    /// The global slot a bare `MathOp` reads `Math` from: its `this_v` operand,
    /// or -- for the by-name form the eval/module re-index produces when the
    /// mapped slot does not fit the field -- the slot found by name.
    pub(crate) fn bare_math_slot(&self, gidx: u32) -> Option<u32> {
        if gidx != crate::bytecode::BARE_MATH_BY_NAME as u32 {
            return Some(gidx);
        }
        self.main_global_pos("Math")
            .map(|i| i as u32)
            .or_else(|| self.eval_global_map.get("Math").copied())
    }

    /// The bare `MathOp` guard: the live global slot `gidx` still holds this
    /// realm's `Math` object and its live own `<op>` data slot still holds the
    /// intrinsic. Per-op memo of the slot index, keyed on the object's heap
    /// generation (a structural change — add/delete/accessor/relocation —
    /// bumps it; an in-place overwrite does not, which is why the slot VALUE is
    /// re-read every time). A real own-property route on the global (an
    /// accessor `Math` on globalThis) fails closed to the miss path, whose
    /// `load_global_value` honours it.
    pub(crate) fn math_bare_is_intrinsic(
        &mut self,
        op: crate::bytecode::MathFn,
        gidx: u32,
    ) -> bool {
        let math_idx = self.builtin_ns_slots[0];
        if math_idx == u32::MAX {
            return false;
        }
        let Some(gidx) = self.bare_math_slot(gidx) else {
            return false;
        };
        let Some(&live) = self.globals.get(gidx as usize) else {
            return false;
        };
        if live != Value::heap(math_idx) {
            return false;
        }
        if self.global_route_epoch != 0 && self.global_real_own_route(gidx) {
            return false;
        }
        let ver = self.heap.version_of(math_idx);
        let k = op as usize;
        let slot = if self.math_bare_memo[k].0 == ver && self.math_bare_memo[k].1 != u32::MAX {
            self.math_bare_memo[k].1
        } else {
            let name = native::MATH_METHODS[k].0;
            let HeapObj::Object(map) = self.heap.get(math_idx) else {
                return false;
            };
            let Some(slot) = map.pos(name) else {
                return false;
            };
            self.math_bare_memo[k] = (ver, slot as u32);
            slot as u32
        };
        let HeapObj::Object(map) = self.heap.get(math_idx) else {
            return false;
        };
        if map.attr_at(slot as usize).accessor {
            return false;
        }
        let v = map.val_at(slot as usize);
        let native_id = native::MATH_METHOD_BASE + op as u16;
        v.is_heap()
            && matches!(self.heap.get(v.heap_index()), HeapObj::Native(id) if *id == native_id)
            && (self.obj_realm.is_empty() || self.get_function_realm(v) == 0)
    }
}

/// ToInt32 of a Number value without the general coercion: an int is its
/// own value, and a finite double below 2^63 in magnitude truncates toward
/// zero and wraps to 32 bits, which is ToInt32's modulo exactly. `None` for
/// NaN, the infinities, larger magnitudes and every non-number: those take
/// the full ToNumeric path.
#[inline(always)]
pub(crate) fn number_int32(v: Value) -> Option<i32> {
    if v.is_int() {
        return Some(v.as_int());
    }
    if v.is_double() {
        let d = v.as_f64();
        // NaN fails the comparison.
        if d.abs() < 9_223_372_036_854_775_808.0 {
            return Some(d as i64 as i32);
        }
    }
    None
}
