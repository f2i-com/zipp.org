// Split out of the former monolithic parent file by tools/split_rs.py.
// Pure code move: `use super::*` keeps the parent module's imports in
// scope, and items are widened to pub(crate) so the pieces still see
// each other. No logic changed.
#![allow(unused_imports)]
use super::*;

#[cfg(jit_native)]
env_off_switch! {
    fn const_atom_props_enabled() = "ZIPP_NO_CONST_ATOM_PROPS"
}

/// The CROSS3 finish helper decodes the callee id from the low 24 bits of its
/// packed argument. Wider ids must keep the generic cross-call fallback.
#[cfg(jit_native)]
#[inline]
fn cross3_finish_fid_fits(fid: u32) -> bool {
    fid <= 0x00FF_FFFF
}

/// Byte offsets of a `Vec<T>`'s data pointer and length inside the vector,
/// found by laying a probe vector's words beside what it reports (`as_ptr`,
/// `len` and `capacity`, three different numbers). `None` unless `Vec<T>` is
/// exactly three words and each answer is in exactly one of them: Rust does
/// not fix the field order, so compiled code that reads a vector in place
/// asks this binary instead of assuming it.
#[cfg(jit_native)]
fn vec_raw_offsets<T>() -> Option<(i32, i32)> {
    const W: usize = std::mem::size_of::<usize>();
    if std::mem::size_of::<Vec<T>>() != 3 * W || std::mem::size_of::<T>() == 0 {
        return None;
    }
    let v: Vec<T> = Vec::with_capacity(5);
    // SAFETY: `Vec<T>` is three words (checked above), all initialized.
    let words: [usize; 3] = unsafe { std::mem::transmute_copy(&v) };
    let (ptr, len, cap) = (v.as_ptr() as usize, v.len(), v.capacity());
    let find = |x: usize| {
        let mut at = (0..3).filter(|&i| words[i] == x);
        let i = at.next()?;
        at.next().is_none().then_some(i)
    };
    let (p, l, c) = (find(ptr)?, find(len)?, find(cap)?);
    if p == l || p == c || l == c {
        return None;
    }
    Some(((p * W) as i32, (l * W) as i32))
}

/// Where compiled code finds a heap slot's private list (`codegen::PrivLayout`):
/// `Vm::private_fields`' field offsets, its vectors' probed layouts
/// (`vec_raw_offsets`) and the entry tuple's. Worked out once; `None` when a
/// probe fails, and then no private-field lane is planned.
#[cfg(jit_native)]
pub(crate) fn priv_layout() -> Option<&'static crate::codegen::PrivLayout> {
    type Entry = (u64, u32, Value);
    type List = Vec<Entry>;
    static LAYOUT: std::sync::OnceLock<Option<crate::codegen::PrivLayout>> = std::sync::OnceLock::new();
    LAYOUT
        .get_or_init(|| {
            if std::mem::size_of::<Value>() != 8 || crate::slot_table::EMPTY != u32::MAX {
                return None;
            }
            let (flat_p, flat_l) = vec_raw_offsets::<u32>()?;
            let (vals_p, _) = vec_raw_offsets::<List>()?;
            let (list_p, list_l) = vec_raw_offsets::<Entry>()?;
            let table = core::mem::offset_of!(Vm<'static>, private_fields);
            let flat = table + core::mem::offset_of!(crate::slot_table::SlotTable<List, true>, flat);
            let vals = table + core::mem::offset_of!(crate::slot_table::SlotTable<List, true>, vals);
            let field = |x: usize| i32::try_from(x).ok();
            Some(crate::codegen::PrivLayout {
                flat_ptr: field(flat)? + flat_p,
                flat_len: field(flat)? + flat_l,
                vals_ptr: field(vals)? + vals_p,
                list_size: field(std::mem::size_of::<List>())?,
                list_ptr: list_p,
                list_len: list_l,
                entry_size: field(std::mem::size_of::<Entry>())?,
                brand_off: field(core::mem::offset_of!(Entry, 0))?,
                id_off: field(core::mem::offset_of!(Entry, 1))?,
                val_off: field(core::mem::offset_of!(Entry, 2))?,
            })
        })
        .as_ref()
}

#[cfg(all(test, jit_native))]
mod priv_layout_tests {
    /// The probe finds this binary's vector layout, and reading a live list
    /// through it gives back what `Vec`'s own accessors say.
    #[test]
    fn the_probed_layout_reads_a_list_in_place() {
        let l = super::priv_layout().expect("vectors are three words here");
        let list: Vec<(u64, u32, crate::value::Value)> =
            vec![(7, 9, crate::value::Value::int(5)), (11, 13, crate::value::Value::int(6))];
        let base = &list as *const _ as *const u8;
        // SAFETY: offsets inside the three-word vector header.
        let (ptr, len) = unsafe {
            (
                *(base.add(l.list_ptr as usize) as *const usize),
                *(base.add(l.list_len as usize) as *const usize),
            )
        };
        assert_eq!(ptr, list.as_ptr() as usize);
        assert_eq!(len, 2);
        let e1 = ptr + l.entry_size as usize;
        // SAFETY: entry 1 of a two-entry list.
        unsafe {
            assert_eq!(*((e1 + l.brand_off as usize) as *const u64), 11);
            assert_eq!(*((e1 + l.id_off as usize) as *const u32), 13);
            assert_eq!(*((e1 + l.val_off as usize) as *const u64), crate::value::Value::int(6).bits());
        }
    }
}

#[cfg(all(test, jit_native))]
mod cross3_finish_abi_tests {
    use super::cross3_finish_fid_fits;

    #[test]
    fn callee_id_must_fit_the_finish_helpers_low_24_bits() {
        assert!(cross3_finish_fid_fits(0x00FF_FFFF));
        assert!(!cross3_finish_fid_fits(0x0100_0000));
    }
}

env_off_switch! {
    /// Allow the generic Tier-C cross-call prefix at a call site whose filled IC
    /// ways contain multiple plain-function FuncProto ids. This is a plan-time
    /// profitability decision only: the existing helper still resolves and checks
    /// the live callee Value/fid/entry on every invocation. Metered VMs deliberately
    /// keep the pre-change plan until this broader route has its own explicit
    /// charging gate. `ZIPP_NO_POLY_FID_CROSSCALL=1` is the same-binary off switch.
    #[cfg(jit_native)]
    fn poly_fid_crosscall_enabled() = "ZIPP_NO_POLY_FID_CROSSCALL"
}

/// B270: for each `Call` in `code`, the nearest preceding instruction (in
/// code order) that writes its callee register, when that is an `UpvalGet`
/// or a `LoadGlobal` — the two shapes `cross_callee_from_definition`
/// resolves. Any other recognised writer (`writes_reg`, the int-tier table,
/// which does not know `UpvalGet`) hides the definitions before it. One
/// forward pass: a backward scan per call made a plan for a bundle's
/// module function, thousands of calls long, quadratic in its length.
#[cfg(jit_native)]
fn call_callee_writers(code: &[Instr]) -> rustc_hash::FxHashMap<usize, usize> {
    const HIDDEN: usize = usize::MAX;
    let mut last: rustc_hash::FxHashMap<u16, usize> = rustc_hash::FxHashMap::default();
    let mut out = rustc_hash::FxHashMap::default();
    for (j, ins) in code.iter().enumerate() {
        if let Instr::Call { callee, .. } = *ins {
            if let Some(&w) = last.get(&callee) {
                if w != HIDDEN {
                    out.insert(j, w);
                }
            }
        }
        let def = match *ins {
            Instr::UpvalGet { dst, .. } | Instr::LoadGlobal { dst, .. } => Some(dst),
            _ => None,
        };
        if let Some(r) = crate::codegen::writes_reg(ins) {
            if def != Some(r) {
                last.insert(r, HIDDEN);
            }
        }
        if let Some(dst) = def {
            last.insert(dst, j);
        }
    }
    out
}

#[cfg(jit_native)]
fn computed_drop_obj_is_observable(
    code: &[Instr],
    obj: u16,
    def_ip: usize,
    call_ip: usize,
    region_start: usize,
    region_end: usize,
    allowed_use_ips: &[usize],
) -> bool {
    let _ = (call_ip, region_start, region_end);
    crate::codegen::reg_value_is_observable_after_def(code, obj, def_ip, allowed_use_ips)
}

#[cfg(all(test, jit_native))]
mod computed_drop_liveness_tests {
    use super::*;

    #[test]
    fn post_call_receiver_use_prevents_dropping_its_definition() {
        let code = vec![
            Instr::LoadInt { dst: 1, val: 0 },
            Instr::Move { dst: 9, src: 2 },
            Instr::LoadInt { dst: 3, val: 0 },
            Instr::CallMethodComputed {
                dst: 4,
                obj: 9,
                key: 3,
                arg_base: 5,
                argc: 1,
            },
            Instr::Move { dst: 6, src: 9 },
            Instr::Jump { target: 1 },
        ];
        assert!(computed_drop_obj_is_observable(&code, 9, 1, 3, 1, 5, &[3]));

        let mut no_post_use = code;
        no_post_use[4] = Instr::Move { dst: 6, src: 4 };
        assert!(!computed_drop_obj_is_observable(
            &no_post_use,
            9,
            1,
            3,
            1,
            5,
            &[3]
        ));
    }
}

/// `ZIPP_JITDECLINE` names the constraint a nested-leaf splice failed on —
/// B75's survey showed a bare "Call" (and then a bare "wrapper's inner call not
/// inlinable") cannot choose between the possible generalisations.
#[cfg(jit_native)]
fn nested_reject(why: &str) {
    if crate::jitdecline_enabled() {
        eprintln!("[nested-reject] {why}");
    }
}

env_off_switch! {
    /// `ZIPP_NO_NESTED_CAPTURED_IMUL=1` makes `splice_nested_leaf` decline an inner
    /// body that holds a reference-captured `Math.imul` again, as it did before
    /// the capture was flattened to the bare form there. For a one-binary A/B.
    #[cfg(jit_native)]
    fn nested_captured_imul_enabled() = "ZIPP_NO_NESTED_CAPTURED_IMUL"
}

env_off_switch! {
    /// `ZIPP_NO_PROTO_METHOD_INLINE=1` drops the B78 prototype-chain arm back out of
    /// `build_method_shape`, leaving the class and own-slot arms untouched. Exists so
    /// the change can be A/B'd with `tools/bench.py --ab-env` against ONE binary,
    /// which removes the fat-LTO code-layout confound §2 warns about and that B77 was
    /// reverted for. Cached, because this is read once per candidate receiver per
    /// region compile. (`ZIPP_NO_METHOD_INLINE=1` remains the whole-mechanism switch;
    /// it is no use for attribution, since it also kills the class and own-slot arms.)
    #[cfg(jit_native)]
    fn proto_method_inline_enabled() = "ZIPP_NO_PROTO_METHOD_INLINE"
}

env_off_switch! {
    /// W20 (M2): `ZIPP_NO_OWN_ACCESSOR_INLINE=1` drops the OWN-accessor arm back out
    /// of `build_accessor_shape`, leaving the class arm exactly as it was -- i.e. OFF
    /// reproduces pre-wave behaviour byte-identically, since the own-slot receivers
    /// this admits are precisely the ones that used to `return None`. Exists so the
    /// mechanism can be A/B'd with `tools/bench.py --ab-env` against ONE binary,
    /// which removes the fat-LTO code-layout confound a two-binary A/B carries.
    /// Memoized and read at PLAN time only (once per candidate receiver per region
    /// compile), never on a hot path.
    #[cfg(jit_native)]
    fn own_accessor_inline_enabled() = "ZIPP_NO_OWN_ACCESSOR_INLINE"
}

/// Recognise one exact, effect-free scanner leaf. The match is intentionally
/// instruction-for-instruction: widening any operand relation without also
/// widening the helper's replay proof must fail closed to the generic leaf.
#[cfg(jit_native)]
fn span_code_unit_pred_plan(
    callee: &crate::bytecode::FuncProto,
    body: &[Instr],
    argc: u16,
) -> Option<crate::codegen::SpanCodeUnitPredPlan> {
    if !crate::codegen::span_code_unit_pred_enabled()
        || argc != 2
        || callee.param_count != 2
        || body.len() != 19
    {
        return None;
    }
    let load_global = |i: &Instr| match i {
        Instr::LoadGlobal { dst, idx } => Some((*dst, *idx)),
        _ => None,
    };
    let get_index = |i: &Instr| match i {
        Instr::GetIndex { dst, obj, key } => Some((*dst, *obj, *key)),
        _ => None,
    };
    let load_int = |i: &Instr| match i {
        Instr::LoadInt { dst, val } => Some((*dst, *val)),
        _ => None,
    };
    let eq = |i: &Instr| match i {
        Instr::Eq { dst, a, b } => Some((*dst, *a, *b)),
        _ => None,
    };
    let jump_false = |i: &Instr| match i {
        Instr::JumpIfFalse { cond, target } => Some((*cond, *target)),
        _ => None,
    };

    let (tags_obj, tags_g) = load_global(&body[0])?;
    let (kind, obj, index) = get_index(&body[1])?;
    let (four, 4) = load_int(&body[2])? else {
        return None;
    };
    let (first_flag, a, b) = eq(&body[3])?;
    let (cond, 12) = jump_false(&body[4])? else {
        return None;
    };
    if obj != tags_obj || index != 1 || a != kind || b != four || cond != first_flag {
        return None;
    }

    let (ends_obj, ends_g) = load_global(&body[5])?;
    let (end, obj, key) = get_index(&body[6])?;
    let (starts_obj, starts_g) = load_global(&body[7])?;
    let (start, obj2, key2) = get_index(&body[8])?;
    let (span, sub_a, sub_b) = match &body[9] {
        Instr::Sub { dst, a, b } => (*dst, *a, *b),
        _ => return None,
    };
    let (one, 1) = load_int(&body[10])? else {
        return None;
    };
    let (span_flag, eq_a, eq_b) = eq(&body[11])?;
    let (cond, 18) = jump_false(&body[12])? else {
        return None;
    };
    if obj != ends_obj
        || key != 1
        || obj2 != starts_obj
        || key2 != 1
        || sub_a != end
        || sub_b != start
        || eq_a != span
        || eq_b != one
        || cond != span_flag
    {
        return None;
    }

    let (source_obj, source_g) = load_global(&body[13])?;
    let (starts_obj2, starts_g2) = load_global(&body[14])?;
    let (start2, obj, key) = get_index(&body[15])?;
    let (unit, call_obj, name, arg_base, call_argc) = match &body[16] {
        Instr::CallMethod {
            dst,
            obj,
            name,
            arg_base,
            argc,
        } => (*dst, *obj, *name, *arg_base, *argc),
        _ => return None,
    };
    let (ret_flag, eq_a, eq_b) = eq(&body[17])?;
    let ret = match &body[18] {
        Instr::Return { src } => *src,
        _ => return None,
    };
    if starts_g2 != starts_g
        || starts_obj2 == starts_obj
        || obj != starts_obj2
        || key != 1
        || call_obj != source_obj
        || arg_base != start2
        || call_argc != 1
        || callee
            .string_constants
            .get(name as usize)
            .map(String::as_str)
            != Some("charCodeAt")
        || eq_a != unit
        || eq_b != 2
        || ret != ret_flag
    {
        return None;
    }

    let globals = [tags_g, ends_g, starts_g, source_g];
    if globals.iter().any(|&g| g > u16::MAX as u32) {
        return None;
    }
    let packed_globals = (globals[0] as u64)
        | ((globals[1] as u64) << 16)
        | ((globals[2] as u64) << 32)
        | ((globals[3] as u64) << 48);
    Some(crate::codegen::SpanCodeUnitPredPlan {
        packed_globals,
        helper: crate::vm::helpers_misc::jit_span_code_unit_pred as *const () as usize,
        pair: None,
    })
}

/// Recover the same closed predicate after spec-order call lowering changed
///
/// `source.charCodeAt(starts[i])`
///
/// from one `CallMethod` into `GetProp; <argument evaluation>; CallWithThis`.
/// This is deliberately not general `CallWithThis` leaf admission. The saved
/// callable must be the nearest definition of the call's callee register, the
/// receiver and callable must survive the gap, and no branch may enter it.
/// Once that proof succeeds, a plan-local legacy-shaped body lets the existing
/// leaf admission checks and specialized emitter remain the sole authorities.
#[cfg(jit_native)]
fn captured_span_code_unit_pred_plan(
    callee: &crate::bytecode::FuncProto,
    argc: u16,
) -> Option<(crate::codegen::SpanCodeUnitPredPlan, Vec<Instr>)> {
    let term = callee
        .code
        .iter()
        .position(|ins| matches!(ins, Instr::Return { .. } | Instr::ReturnUndefined))?;
    let body = callee.code.get(..=term)?;
    if body.len() != 20 || argc != 2 || callee.param_count != 2 {
        return None;
    }

    let (saved_callee, receiver, name) = match body[14] {
        Instr::GetProp { dst, obj, name } => (dst, obj, name),
        _ => return None,
    };
    let (unit, call_callee, call_receiver, arg_base, call_argc) = match body[17] {
        Instr::CallWithThis {
            dst,
            callee,
            this_v,
            arg_base,
            argc,
            ..
        } => (dst, callee, this_v, arg_base, argc),
        _ => return None,
    };
    if call_callee != saved_callee
        || call_receiver != receiver
        || call_argc != 1
        || saved_callee == receiver
        || !matches!(body[12], Instr::JumpIfFalse { target: 19, .. })
    {
        return None;
    }
    let nearest_writer = (0..17)
        .rev()
        .find(|&at| crate::codegen::writes_reg(&body[at]) == Some(call_callee));
    if nearest_writer != Some(14)
        || body[15..17].iter().any(|ins| {
            crate::codegen::writes_reg(ins)
                .is_some_and(|reg| reg == call_callee || reg == call_receiver)
        })
        || callee.code.iter().any(|ins| {
            slot_guard_jump_targets(ins).any(|target| (15..=17).contains(&(target as usize)))
        })
    {
        return None;
    }

    // Normalize only the planner's private copy. The real bytecode (and every
    // fallback) retains capture-first evaluation order. The specialized helper
    // runs before generic body emission whenever this plan is present.
    let mut normalized = Vec::with_capacity(19);
    normalized.extend_from_slice(&body[..14]);
    normalized.extend_from_slice(&body[15..17]);
    normalized.push(Instr::CallMethod {
        dst: unit,
        obj: call_receiver,
        name,
        arg_base,
        argc: call_argc,
    });
    normalized.extend_from_slice(&body[18..=19]);
    let Instr::JumpIfFalse { target, .. } = &mut normalized[12] else {
        return None;
    };
    *target = 18;
    let plan = span_code_unit_pred_plan(callee, &normalized, argc)?;
    Some((plan, normalized))
}

/// Does every native path from the region entry to `lookup_ip` carry a live
/// result of some plain `Call` in `obj`?
///
/// This is a forward MUST analysis over the whole region, not a lexical
/// nearest-writer test: a NanoID-shaped diamond may define the same register by
/// one `Call` in each arm and converge before the pinned string access.  Entry
/// starts false, a `Call` definition of `obj` sets true, every other definition
/// sets false, and joins meet with AND.  Walking the whole `[s, e]` CFG to a
/// fixed point makes inner/outer backedges part of the proof as well.
///
/// Handler/finally control is deliberately outside this tiny model.  Those
/// regions keep the ordinary helper path rather than guessing at exceptional
/// predecessors.  Likewise, an instruction outside the closed def table makes
/// the proof fail closed.
#[cfg(jit_native)]
fn call_result_reaches_lookup_on_all_paths(
    code: &[Instr],
    s: usize,
    e: usize,
    lookup_ip: usize,
    obj: u16,
) -> bool {
    if s > lookup_ip || lookup_ip > e || e >= code.len() {
        return false;
    }
    if code[s..=e].iter().any(|ins| {
        matches!(
            ins,
            Instr::PushHandler { .. }
                | Instr::PopHandler
                | Instr::PushFinally { .. }
                | Instr::PopFinally
                | Instr::JumpFinally { .. }
                | Instr::EndFinally { .. }
                | Instr::IterCloseFinally { .. }
        )
    }) {
        return false;
    }

    // None = unreachable so far; Some(true/false) is the all-predecessor meet.
    // A state can change at most None -> true -> false, so this worklist is
    // linear in the small two-successor bytecode CFG rather than an O(n^2)
    // repeated full scan on adversarially long functions.
    let mut incoming = vec![None; e - s + 1];
    let mut work = std::collections::VecDeque::new();
    incoming[0] = Some(false);
    work.push_back(s);

    while let Some(ip) = work.pop_front() {
        let Some(mut out) = incoming[ip - s] else {
            continue;
        };
        let Some(def) = slot_guard_def(&code[ip]) else {
            return false;
        };
        if def == Some(obj) {
            out = matches!(code[ip], Instr::Call { dst, .. } if dst == obj);
        }

        let (target, falls_through) = match code[ip] {
            Instr::Jump { target } => (Some(target as usize), false),
            Instr::JumpIfFalse { target, .. }
            | Instr::JumpIfTrue { target, .. }
            | Instr::JumpIfNotLt { target, .. }
            | Instr::JumpIfNotLe { target, .. } => (Some(target as usize), true),
            Instr::Return { .. }
            | Instr::ReturnUndefined
            | Instr::Throw { .. }
            | Instr::TailCall { .. } => (None, false),
            _ => (None, true),
        };
        let mut merge = |next: usize| {
            if !(s..=e).contains(&next) {
                return;
            }
            let slot = &mut incoming[next - s];
            let merged = Some(slot.map_or(out, |prior| prior && out));
            if *slot != merged {
                *slot = merged;
                work.push_back(next);
            }
        };
        if let Some(target) = target {
            merge(target);
        }
        if falls_through && ip < e {
            merge(ip + 1);
        }
    }

    incoming[lookup_ip - s] == Some(true)
}

impl<'p> Vm<'p> {
    /// Whether the plan builders below skip `func_id`: a Python program's
    /// Python-emitted body (`codegen::py`). Its loops compile as extended
    /// memory regions, which take no typed-array pins or computed leaves (the
    /// register tiers' plans); the cross-call lanes need a frame-free callee,
    /// which a Python function (it pushes a traceback handler) is not; and
    /// the leaf and method inliners' plans, built from a scan of the whole
    /// body per call site, measured costlier than they return on the large
    /// generated bodies. A JavaScript program builds every plan as before.
    #[cfg(jit_native)]
    pub(crate) fn py_plans_skipped(&self, func_id: u32) -> bool {
        self.jit.python_program()
            && (func_id as usize) < self.main_func_count.saturating_add(self.eval_funcs.len())
            && crate::codegen::has_py_ops(&self.func(func_id as usize).code)
    }

    /// Build the TypedArray pin plan for the OSR region `[start, end]` from
    /// LIVE VM state (called right before `compile_region`, frame `base` on
    /// top): for each `GetIndex`/`SetIndex`, find the receiver's nearest
    /// preceding in-region writer — a `LoadGlobal g` with `g` never stored in
    /// the region pins via `Global(g)`; a receiver register never written in
    /// the region pins via `Reg(r)`; anything else is left to the generic
    /// helper. A source qualifies only if it holds a non-BigInt TypedArray
    /// RIGHT NOW (the emitted code is kind-specialised). The hint is purely an
    /// OPTIMISATION: every fast-path access re-checks receiver identity against
    /// the snapshot at runtime, and the snapshot helper re-validates kind /
    /// detach / bounds — a wrong or stale hint degrades to the helper path,
    /// never to a wrong answer.
    #[cfg(jit_native)]
    pub(crate) fn build_ta_pin_plan(
        &self,
        func_id: u32,
        start: u32,
        end: u32,
        base: usize,
    ) -> crate::codegen::TaPinPlan {
        // A Python program's own bodies take none of these plans (see
        // `Vm::py_plans_skipped`); they take the inline attribute plan
        // instead (`codegen::py_attr_inline`).
        if self.py_plans_skipped(func_id) {
            #[cfg(feature = "python")]
            self.py_attr_inline_plan(func_id);
            return Default::default();
        }
        use crate::codegen::{TaPin, TaPinPlan, TaPinSrc};
        let b192_log = crate::jitlog_enabled();
        // Conservative "does this instruction write register r" cover. An op
        // missing here only weakens the hint (see above) — never soundness.
        fn writes(i: &Instr, r: u16) -> bool {
            crate::codegen::writes_reg(i) == Some(r)
        }
        let mut plan = TaPinPlan::default();
        let proto = self.func(func_id as usize);
        let (s, e) = (start as usize, end as usize);
        if e <= s || e >= proto.code.len() {
            return plan;
        }
        let mut stored_globals: rustc_hash::FxHashSet<u32> = rustc_hash::FxHashSet::default();
        for ins in &proto.code[s..=e] {
            if let Instr::StoreGlobal { idx, .. }
            | Instr::StoreGlobalStrict { idx, .. }
            | Instr::StoreGlobalResolved { idx, .. } = *ins
            {
                stored_globals.insert(idx);
            }
        }
        // Per-access pin selector: a TA-or-dense-Array element access (kind
        // taken from the LIVE receiver — a TypedArray's element kind, or
        // ARR_PIN_KIND for a dense Array), a DataView `get*`, or a flat-ASCII
        // `charCodeAt` string.
        enum Recv {
            Ta,
            Dv,
            Str,
            /// A `.length` read — resolves against whatever the receiver LIVES
            /// as: a flat-ASCII string (pin `units`), a dense Array (pin `len`),
            /// or a pristine TypedArray (a distinct length-only TA marker).
            /// All snapshots carry the exact length in the same slot.
            Len,
        }
        let mut jump_prefix: Option<Vec<u32>> = None;
        for aip in s..=e {
            // `captured` is the spec-order lowering of `obj.m(args)`: the
            // property value is obtained before evaluating any argument and
            // later invoked with the saved receiver.  Pair only the exact
            // dominating GetProp and reject any branch into the open prefix.
            let mut captured = None;
            let (obj, recv, lookup_ip) = match proto.code[aip] {
                // `arr[i]` (GetIndex), `arr[i]=v` (SetIndex), and `i in arr`
                // (HasProp, brand=false) all pin their receiver the same way; the
                // LIVE heap object decides TA-kind vs ARR_PIN_KIND. SetIndex pins
                // only a TypedArray (its inline store path); a dense-Array store
                // is left to the generic helper (it can grow/realloc), but its
                // receiver is still observed here and resolves to ARR_PIN_KIND
                // only when the inline GetIndex/HasProp can use it.
                Instr::GetIndex { obj, .. } | Instr::SetIndex { obj, .. } => (obj, Recv::Ta, aip),
                Instr::HasProp {
                    obj, brand: false, ..
                } => (obj, Recv::Ta, aip),
                // A whitelisted DataView `get*` receiver pins the same way
                // (snapshot: data+byteOffset / byteLength).
                Instr::CallMethod {
                    obj, name, argc, ..
                } if (argc == 1 || argc == 2)
                    && proto
                        .string_constants
                        .get(name as usize)
                        .is_some_and(|k| crate::codegen::dv_get_kind(k).is_some()) =>
                {
                    (obj, Recv::Dv, aip)
                }
                // A `str.charCodeAt(i)` receiver pins as a flat-ASCII string
                // (snapshot: bytes ptr + units), so the access inlines to a
                // direct byte load instead of the per-op `jit_char_code_at` call.
                Instr::CallMethod {
                    obj, name, argc, ..
                } if argc == 1
                    && proto
                        .string_constants
                        .get(name as usize)
                        .is_some_and(|k| k == "charCodeAt") =>
                {
                    (obj, Recv::Str, aip)
                }
                // W20 M2: an `arr.push(x)` receiver pins as a dense Array on
                // exactly the same terms as `arr[i]` — the live receiver picks
                // the kind, and an all-Int one (`ARR_INT_PIN_KIND`) is what
                // lets the INTEGER tier host the append inline instead of
                // declining the whole region over one `CallMethod`. The pin is
                // ALSO what keeps the receiver register out of the numeric home
                // set (`ta_recv_regs`); without it a `LoadGlobal` of the array
                // would be typed Num and homed as an i64. Gated so
                // `ZIPP_NO_INT_PUSH=1` leaves every plan in the suite
                // bit-identical, this arm included.
                Instr::CallMethod {
                    obj, name, argc, ..
                } if crate::codegen::int_push_enabled()
                    && argc == 1
                    && proto
                        .string_constants
                        .get(name as usize)
                        .is_some_and(|k| k == "push") =>
                {
                    (obj, Recv::Ta, aip)
                }
                Instr::CallWithThis {
                    dst,
                    callee,
                    this_v,
                    arg_base,
                    argc,
                    ..
                } => {
                    let Some(get_ip) = (s..aip)
                        .rev()
                        .find(|&ip| crate::codegen::writes_reg(&proto.code[ip]) == Some(callee))
                    else {
                        continue;
                    };
                    let name = match proto.code[get_ip] {
                        Instr::GetProp {
                            dst: get_dst,
                            obj: get_obj,
                            name,
                        } if get_dst == callee && get_obj == this_v => name,
                        _ => continue,
                    };
                    let jp = jump_prefix.get_or_insert_with(|| jump_target_prefix(&proto.code));
                    if proto.code[get_ip + 1..aip].iter().any(|ins| {
                        crate::codegen::writes_reg(ins).is_some_and(|r| r == callee || r == this_v)
                    }) || has_jump_target_in(jp, get_ip + 1, aip)
                    {
                        continue;
                    }
                    let recv = match proto
                        .string_constants
                        .get(name as usize)
                        .map(String::as_str)
                    {
                        Some(key)
                            if (argc == 1 || argc == 2)
                                && crate::codegen::dv_get_kind(key).is_some() =>
                        {
                            Recv::Dv
                        }
                        Some("charCodeAt") if argc == 1 => Recv::Str,
                        // Capture-first lowering of the one Array mutator the
                        // INT tier implements.  This remains a pin-planner
                        // exception, not general CallWithThis admission: the
                        // exact GetProp/callee/receiver pair above is required,
                        // and the intrinsic slot is proved below and again by
                        // the entry snapshot before native execution.
                        Some("push") if crate::codegen::int_push_enabled() && argc == 1 => Recv::Ta,
                        _ => continue,
                    };
                    captured = Some(crate::codegen::CapturedPinCall {
                        get_ip,
                        call_ip: aip,
                        obj: this_v,
                        callee,
                        dst,
                        name,
                        arg_base,
                        argc,
                        callee_bits: 0,
                    });
                    (this_v, recv, get_ip)
                }
                // `.length` on the SAME receiver coalesces onto that receiver's pin
                // — the snapshot's third word IS the length for both pin families
                // (a string's `units`, a dense Array's `items.len()`). So the
                // guard of `for (i < str.length) str.charCodeAt(i)` AND of
                // `for (i < a.length) s += a[i]` each resolve via the pin instead
                // of a GetProp inline cache, which is what lets the whole loop
                // run unboxed on the integer tier rather than demoting to the
                // boxed memory path over one property read.
                Instr::GetProp { obj, name, .. }
                    if proto
                        .string_constants
                        .get(name as usize)
                        .is_some_and(|k| k == "length") =>
                {
                    (obj, Recv::Len, aip)
                }
                _ => continue,
            };
            let writer = (s..lookup_ip)
                .rev()
                .find(|&wip| writes(&proto.code[wip], obj));
            // A plain call result may feed a string `.length` /
            // `charCodeAt` scan later in the same MEM region. Calls are a
            // safepoint, so the old rule declined the receiver even though
            // every MEM call exit already re-derives every pin snapshot.
            // Admit only the immutable-string family here: the snapshot taken
            // at region entry is merely an initial value, and the ordinary /
            // cross-call post-call refresh publishes the just-written receiver
            // before its first pinned access. The allocation-free leaf-inline
            // path may retain the entry snapshot; when its return identity
            // differs, the existing per-access identity guard takes the exact
            // generic fallback. A non-string, non-ASCII result or a shadowed
            // `charCodeAt` likewise snapshots zero and takes that fallback.
            //
            // This deliberately does not admit call-written Arrays,
            // TypedArrays or DataViews. User code can mutate their backing
            // storage through aliases between the call and access; their
            // broader admission needs a separate proof. Register tiers still
            // reject the arbitrary Call itself, while the MEM tier owns the
            // post-call refresh contract used here.
            let call_result_candidate = matches!(recv, Recv::Str | Recv::Len)
                && call_result_str_pin_enabled()
                && writer.is_some_and(|wip| matches!(proto.code[wip], Instr::Call { .. }));
            let call_written = call_result_candidate
                && call_result_reaches_lookup_on_all_paths(&proto.code, s, e, lookup_ip, obj);
            if call_result_candidate && !call_written {
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[pin] fn{func_id}@{aip} decline: call result not defined on every path"
                    );
                }
                continue;
            }
            let mut prop_def_ip: Option<usize> = None;
            let src = if call_written {
                if crate::jitlog_enabled() {
                    eprintln!("[pin] fn{func_id}@{aip} call-result reaching-def all-paths");
                }
                TaPinSrc::Reg(obj)
            } else {
                match writer.map(|wip| (wip, &proto.code[wip])) {
                    Some((_, &Instr::LoadGlobal { idx, .. })) if !stored_globals.contains(&idx) => {
                        TaPinSrc::Global(idx)
                    }
                    Some((wip, &Instr::GetProp { dst, obj: holder, name }))
                        if matches!(recv, Recv::Ta)
                            && dst == obj
                            && holder != obj
                            && self.deferred_ns_state.is_empty()
                            && !proto.code[s..=e].iter().any(|i| writes(i, holder))
                            && proto.code[s..=e].iter().all(|i| {
                                matches!(
                                    i,
                                    Instr::LoadInt { .. }
                                        | Instr::LoadConst { .. }
                                        | Instr::LoadBool { .. }
                                        | Instr::LoadNull { .. }
                                        | Instr::LoadUndefined { .. }
                                        | Instr::Move { .. }
                                        | Instr::Add { .. }
                                        | Instr::Sub { .. }
                                        | Instr::Mul { .. }
                                        | Instr::Div { .. }
                                        | Instr::Mod { .. }
                                        | Instr::AddInt { .. }
                                        | Instr::Neg { .. }
                                        | Instr::Not { .. }
                                        | Instr::Bitwise { .. }
                                        | Instr::Lt { .. }
                                        | Instr::Le { .. }
                                        | Instr::Gt { .. }
                                        | Instr::Ge { .. }
                                        | Instr::Eq { .. }
                                        | Instr::Ne { .. }
                                        | Instr::Jump { .. }
                                        | Instr::JumpIfFalse { .. }
                                        | Instr::JumpIfTrue { .. }
                                        | Instr::JumpIfNotLt { .. }
                                        | Instr::JumpIfNotLe { .. }
                                        | Instr::GetIndex { .. }
                                        | Instr::SetIndex { .. }
                                        | Instr::ToPropKey { .. }
                                        | Instr::GetProp { .. }
                                        | Instr::LoadGlobal { .. }
                                        | Instr::MathOp { .. }
                                ) && !matches!(*i, Instr::SetIndex { obj: so, .. } if so == holder)
                            }) =>
                    {
                        let holder_val = self.get(base, holder);
                        let resolved = if holder_val.is_heap()
                            && self.ic_obj_ok(holder_val.heap_index())
                        {
                            let hidx = holder_val.heap_index();
                            let mir = self.heap.hot_mirror_of(hidx);
                            if mir.shape != crate::shape::DICT
                                && crate::heap::fid_mirror_plain(mir.fid)
                            {
                                proto
                                    .string_constants
                                    .get(name as usize)
                                    .filter(|k| !crate::vm::is_private_key(k) && k.as_str() != "length")
                                    .and_then(|key| match self.own_slot_probe(mir.shape, key) {
                                        crate::vm::ic::OwnSlotProbe::Data(slot, _) => {
                                            Some((mir.shape, slot))
                                        }
                                        _ => None,
                                    })
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let Some((shape, slot)) = resolved else {
                            if crate::jitlog_enabled() {
                                eprintln!(
                                    "[pin] fn{func_id}@{aip} decline: GetProp holder not settled shaped own data"
                                );
                            }
                            continue;
                        };
                        prop_def_ip = Some(wip);
                        TaPinSrc::Prop {
                            obj: holder,
                            shape,
                            slot,
                        }
                    }
                    Some((_, other)) => {
                        if crate::jitlog_enabled() {
                            eprintln!("[pin] fn{func_id}@{aip} decline: writer {other:?}");
                        }
                        continue;
                    }
                    None => {
                        // Live-in receiver: pin only if NOTHING in the region
                        // writes it (so the prologue/refetch reg read stays the
                        // value the accesses see).
                        if proto.code[s..=e].iter().any(|i| writes(i, obj)) {
                            if crate::jitlog_enabled() {
                                eprintln!(
                                "[pin] fn{func_id}@{aip} decline: live-in reg written in-region"
                            );
                            }
                            continue;
                        }
                        TaPinSrc::Reg(obj)
                    }
                }
            };
            let live = match src {
                TaPinSrc::Global(g) => self
                    .globals
                    .get(g as usize)
                    .copied()
                    .unwrap_or(Value::UNDEFINED),
                TaPinSrc::Reg(r) => self.get(base, r),
                TaPinSrc::Prop { obj: holder, slot, .. } => {
                    let hv = self.get(base, holder);
                    let mir = self.heap.hot_mirror_of(hv.heap_index());
                    // SAFETY: settled mirror shape checked immediately above proves
                    // `vals` is live and holds own data slot `slot`.
                    unsafe { *(mir.vals as *const Value).add(slot as usize) }
                }
            };
            if !live.is_heap() {
                if crate::jitlog_enabled() {
                    eprintln!("[pin] fn{func_id}@{aip} decline: live value not heap");
                }
                continue;
            }
            let kind = match (self.heap.get(live.heap_index()), &recv) {
                (HeapObj::TypedArray { kind, .. }, Recv::Ta) if *kind < 9 => *kind,
                // TypedArray `length` is an INHERITED accessor, unlike Array's
                // own exotic `length`. A direct snapshot is legal only while
                // the live instance/prototype chain still resolves to the
                // pristine intrinsic getter. Recheck the same proof in
                // `jit_ta_snapshot` at every region entry so an override after
                // OSR planning becomes an exact-ip deopt, never a stale answer.
                //
                // A local RAB (fixed or length-tracking) is safe: the INT body
                // contains no arbitrary call, and the snapshot is re-derived on
                // every entry. A length-tracking GSAB can grow concurrently,
                // however, so its length cannot be cached even for one native
                // run and is declined both here and by the snapshot helper.
                (HeapObj::TypedArray { buffer, kind, .. }, Recv::Len) => {
                    let idx = live.heap_index();
                    let Some(marker) = crate::codegen::ta_len_pin_kind(*kind) else {
                        continue;
                    };
                    if !self.ta_length_is_intrinsic(idx)
                        || self.ta_effective_len(idx).is_none()
                        || (self.ta_tracking.contains(&idx) && self.shared_buffers.contains(buffer))
                    {
                        continue;
                    }
                    marker
                }
                // A dense Array pins for inline `arr[i]` / `i in arr`. Decline
                // when it carries an `arr_props` overlay (defineProperty'd /
                // sparse-overlay index) or is a mapped-`arguments` object — both
                // need the interpreter's override-aware path, so a pin would be
                // wasted (the snapshot helper also declines at runtime → all-zero
                // → identity miss → generic helper, so this is an optimisation,
                // never a soundness gate).
                (HeapObj::Array(items), Recv::Ta | Recv::Len)
                    if !self.array_elements_overlaid(live.heap_index())
                        // A virtual sparse length is authoritative over
                        // `items.len()`. Array pins use the snapshot length for
                        // both `.length` and element bounds, so do not publish a
                        // half-valid pin for this receiver.
                        && !self.array_js_len.contains_key(&live.heap_index())
                        && !self.arguments_objs.contains_key(&live.heap_index()) =>
                {
                    // All-Int (sampled) ⇒ offer the array to the INTEGER tier, which
                    // unboxes `arr[i]` into an i64 home. Purely an admission hint —
                    // the emitted code re-checks every element's tag — so the sample
                    // may be bounded: a 200k-element array must not cost a full scan
                    // at every OSR compile. 64 from the front (the loop's first
                    // iterations, and where a mixed array usually reveals itself)
                    // plus a 64-point stride across the rest.
                    let n = items.len();
                    let head = n.min(64);
                    let all_int = items[..head].iter().all(|v| v.is_int())
                        && (n <= head || {
                            let step = (n - head).div_ceil(64).max(1);
                            items[head..].iter().step_by(step).all(|v| v.is_int())
                        });
                    if all_int {
                        crate::codegen::ARR_INT_PIN_KIND
                    } else {
                        // Not all-Int, but possibly all-NUMBER (an array of
                        // doubles). Same bounded sample; offers the array to the
                        // DOUBLE tier, which unboxes the element into an f64 home.
                        // Without this middle kind the double tier either excludes
                        // arrays of doubles or admits arrays of OBJECTS and
                        // entry-bails forever (see `ARR_NUM_PIN_KIND`).
                        let all_num = items[..head].iter().all(|v| v.is_number())
                            && (n <= head || {
                                let step = (n - head).div_ceil(64).max(1);
                                items[head..].iter().step_by(step).all(|v| v.is_number())
                            });
                        if all_num {
                            crate::codegen::ARR_NUM_PIN_KIND
                        } else {
                            // Holey Int array (`packed` after `delete`, `slice`/`concat`
                            // of holey windows): every sampled element is either an Int
                            // or a hole, with at least one Int. Offers the array to the
                            // GPR integer tier for `HasProp` + guarded `GetIndex`.
                            let mut saw_int = false;
                            let all_int_or_hole = items[..head].iter().all(|v| {
                                if v.is_int() {
                                    saw_int = true;
                                    true
                                } else {
                                    v.is_hole()
                                }
                            }) && (n <= head || {
                                let step = (n - head).div_ceil(64).max(1);
                                items[head..].iter().step_by(step).all(|v| {
                                    if v.is_int() {
                                        saw_int = true;
                                        true
                                    } else {
                                        v.is_hole()
                                    }
                                })
                            });
                            if all_int_or_hole && saw_int {
                                crate::codegen::ARR_INT_HOLEY_PIN_KIND
                            } else {
                                crate::codegen::ARR_PIN_KIND
                            }
                        }
                    }
                }
                (HeapObj::DataView { .. }, Recv::Dv) => crate::codegen::DV_PIN_KIND,
                // Pin only a FLAT ASCII string — the inline byte load needs
                // byte i == UTF-16 unit i (a rope/non-ASCII string snapshots
                // zero and falls to the generic helper, so a wrong pin is safe;
                // we just skip pinning it here when it can't help).
                (HeapObj::Str(js), Recv::Str | Recv::Len) if js.is_ascii() => {
                    crate::codegen::STR_PIN_KIND
                }
                _ => continue,
            };
            // `Recv::Len` can describe an Array or TypedArray as well as a
            // String.  Call-written backing stores are outside this feature's
            // immutable-receiver proof; keep only the String kind promised by
            // the admission arm above.  The later `charCodeAt` access then
            // coalesces onto this same source/kind snapshot.
            if call_written && kind != crate::codegen::STR_PIN_KIND {
                continue;
            }
            if prop_def_ip.is_some()
                && !(kind < 9
                    || (matches!(proto.code[aip], Instr::GetIndex { .. })
                        && matches!(
                            kind,
                            crate::codegen::ARR_NUM_PIN_KIND | crate::codegen::ARR_INT_PIN_KIND
                        )))
            {
                continue;
            }
            let key = captured
                .and_then(|site| proto.string_constants.get(site.name as usize))
                .map(String::as_str);
            let method_mask = match (&recv, key) {
                (Recv::Dv, Some(name)) => {
                    let Some(bit) = crate::vm::native::DV_PROTO_METHODS
                        .iter()
                        .position(|&candidate| candidate == name)
                    else {
                        continue;
                    };
                    1u32 << bit
                }
                (Recv::Str, Some("charCodeAt")) => 1,
                // For an Array pin bit zero licenses only the pristine
                // %Array.prototype%.push slot.  Pin kind disambiguates this
                // from string bit zero above.
                (Recv::Ta, Some("push")) => 1,
                // Legacy CallMethod sites still bypass the ordinary member
                // lookup; derive their method name directly from the op.
                (Recv::Dv, None) => {
                    let Instr::CallMethod { name, .. } = proto.code[aip] else {
                        continue;
                    };
                    let Some(bit) = proto.string_constants.get(name as usize).and_then(|name| {
                        crate::vm::native::DV_PROTO_METHODS
                            .iter()
                            .position(|&candidate| candidate == name)
                    }) else {
                        continue;
                    };
                    1u32 << bit
                }
                (Recv::Str, None) => 1,
                (Recv::Ta, None)
                    if matches!(
                        proto.code[aip],
                        Instr::CallMethod { name, argc: 1, .. }
                            if proto
                                .string_constants
                                .get(name as usize)
                                .is_some_and(|name| name == "push")
                    ) =>
                {
                    1
                }
                _ => 0,
            };
            if let Some(mut site) = captured {
                let callee = match &recv {
                    Recv::Dv => self.dataview_method_is_intrinsic(
                        live.heap_index(),
                        key.expect("captured DataView name"),
                    ),
                    Recv::Str => {
                        let name = key.expect("captured string name");
                        let expected = self.str_proto_baseline.get(name).copied();
                        if self.str_proto == 0
                            || self.active_realm_proto(self.str_proto) != self.str_proto
                        {
                            None
                        } else {
                            match (self.heap.get(self.str_proto), expected) {
                                (HeapObj::Object(map), Some(bits)) => {
                                    map.pos(name).and_then(|slot| {
                                        (!map.attr_at(slot).accessor
                                            && map.val_at(slot).bits() == bits)
                                            .then_some(map.val_at(slot))
                                    })
                                }
                                _ => None,
                            }
                        }
                    }
                    Recv::Ta if key == Some("push") => {
                        // The captured GetProp must materialise the exact value
                        // that ordinary lookup would have observed.  Named own
                        // properties and a custom receiver prototype are
                        // declined here (and independently by the runtime pin
                        // gates); the prototype data slot must still equal its
                        // boot-time intrinsic bits.
                        let idx = live.heap_index();
                        let expected = self.arr_proto_baseline.get("push").copied();
                        if self.arr_proto == 0
                            || self.active_realm_proto(self.arr_proto) != self.arr_proto
                            || self.arr_props.contains_key(&idx)
                            || self.proto_of.contains_key(&idx)
                        {
                            None
                        } else {
                            match (self.heap.get(self.arr_proto), expected) {
                                (HeapObj::Object(map), Some(bits)) => {
                                    map.pos("push").and_then(|slot| {
                                        (!map.attr_at(slot).accessor
                                            && map.val_at(slot).bits() == bits)
                                            .then_some(map.val_at(slot))
                                    })
                                }
                                _ => None,
                            }
                        }
                    }
                    _ => None,
                };
                let Some(callee) = callee else {
                    continue;
                };
                site.callee_bits = callee.bits();
                captured = Some(site);
            }
            let slot = match plan
                .pins
                .iter()
                .position(|p| p.src == src && p.kind == kind)
            {
                Some(j) => {
                    plan.pins[j].method_mask |= method_mask;
                    j
                }
                None => {
                    if plan.pins.len() >= 8 {
                        continue; // slot budget — extra accesses use the helper
                    }
                    plan.pins.push(TaPin {
                        src,
                        kind,
                        method_mask,
                    });
                    plan.pins.len() - 1
                }
            };
            if let Some(site) = captured {
                plan.access.insert(site.get_ip, slot as u8);
                plan.captured_calls.insert(site.call_ip, site);
            }
            if let Some(wip) = prop_def_ip {
                plan.prop_defs.insert(wip, slot as u8);
            }
            plan.access.insert(aip, slot as u8);
        }
        if b192_log {
            let mut ips: Vec<_> = plan.access.keys().copied().collect();
            ips.sort_unstable();
            eprintln!(
                "[pin] fn{func_id} [{start},{end}] built pins={} access={ips:?}",
                plan.pins.len()
            );
        }
        plan
    }

    /// Build the bounded dense-array plan consumed only by the INTEGER splice.
    /// This is intentionally narrower than the MEMORY computed-call helper:
    /// every covered own element must be an exact capture-free, branch-free,
    /// pure numeric leaf, and its typed lane must prove the caller arguments and
    /// result can stay in integer homes. Richer keys/callees retain the existing
    /// helper/interpreter path.
    #[cfg(jit_native)]
    pub(crate) fn build_dense_computed_leaf_plan(
        &self,
        func_id: u32,
        start: u32,
        end: u32,
        base: usize,
    ) -> rustc_hash::FxHashMap<usize, crate::codegen::DenseComputedLeafPlan> {
        // A Python program's own bodies take none of these plans (see
        // `Vm::py_plans_skipped`).
        if self.py_plans_skipped(func_id) {
            return Default::default();
        }
        use crate::codegen::{DenseComputedLeafPlan, LeafInlinePlan, TaPinSrc};
        use crate::heap::HeapObj;
        use rustc_hash::FxHashMap;

        const MAX_ARMS: usize = 4;
        let mut plans = FxHashMap::default();
        if !crate::codegen::int_computed_leaf_enabled()
            || !crate::codegen::int_splice_enabled()
            || !crate::codegen::typed_splice_enabled()
        {
            return plans;
        }
        #[cfg(feature = "instrument")]
        if self.jit.metered() {
            return plans;
        }

        // Exact subset `int_splice::map_body_instr` can flatten. Requiring every
        // operand (including destinations) to be nonzero proves the body never
        // observes or overwrites callee register 0 (`this`). That single rule
        // makes ordinary-method and lexical-arrow binding differences irrelevant
        // without pretending the receiver itself is `undefined`.
        fn pure_int_body(callee: &crate::bytecode::FuncProto, body: &[Instr]) -> bool {
            let captured_math = if body.is_empty() {
                Vec::new()
            } else {
                crate::codegen::captured_math_sites(callee, 0, body.len() - 1)
            };
            body.iter().enumerate().all(|(ip, ins)| match *ins {
                Instr::LoadInt { dst, .. } | Instr::LoadConst { dst, .. } => dst != 0,
                Instr::Move { dst, src } => dst != 0 && src != 0,
                Instr::Add { dst, a, b }
                | Instr::Sub { dst, a, b }
                | Instr::Mul { dst, a, b }
                | Instr::Mod { dst, a, b }
                | Instr::Bitwise { dst, a, b, .. }
                | Instr::Eq { dst, a, b }
                | Instr::Ne { dst, a, b }
                | Instr::Lt { dst, a, b }
                | Instr::Le { dst, a, b }
                | Instr::Gt { dst, a, b }
                | Instr::Ge { dst, a, b } => dst != 0 && a != 0 && b != 0,
                Instr::AddInt { dst, a, .. } | Instr::Neg { dst, a } => dst != 0 && a != 0,
                Instr::LoadGlobal { dst, .. } => {
                    dst != 0 && captured_math.iter().any(|site| site.load_ip == ip)
                }
                Instr::GetProp { dst, obj, .. } => {
                    dst != 0 && obj != 0 && captured_math.iter().any(|site| site.get_ip == ip)
                }
                // A BARE imul carries no captured pair: its guard is emitted
                // at the op (or hoisted to the region entry) from the global
                // index in `this_v`.
                Instr::MathOp {
                    dst,
                    op: crate::bytecode::MathFn::Imul,
                    callee: crate::bytecode::NO_REG,
                    arg_base,
                    argc: 2,
                    ..
                } => dst != 0 && arg_base != 0,
                Instr::MathOp {
                    dst,
                    op: crate::bytecode::MathFn::Imul,
                    callee,
                    this_v,
                    arg_base,
                    argc: 2,
                } => {
                    dst != 0
                        && callee != 0
                        && this_v != 0
                        && arg_base != 0
                        && captured_math.iter().any(|site| site.call_ip == ip)
                }
                Instr::Return { src } => src != 0,
                _ => false,
            })
        }

        let caller = self.func(func_id as usize);
        let (s, e) = (start as usize, end as usize);
        if e <= s || e >= caller.code.len() {
            return plans;
        }
        let log = crate::jitlog_enabled();
        let stored_globals: rustc_hash::FxHashSet<u32> = caller.code[s..=e]
            .iter()
            .filter_map(|ins| match *ins {
                Instr::StoreGlobal { idx, .. }
                | Instr::StoreGlobalStrict { idx, .. }
                | Instr::StoreGlobalResolved { idx, .. } => Some(idx),
                _ => None,
            })
            .collect();

        let mut jump_prefix: Option<Vec<u32>> = None;
        for ip in s..=e {
            let Some(site) = crate::codegen::computed_call_site(caller, s, ip) else {
                continue;
            };
            let (obj, arg_base, argc) = (site.obj, site.arg_base, site.argc);
            let lookup_ip = site.get_ip.unwrap_or(ip);

            // Resolve the receiver copied into `obj` back to a source whose
            // Value is invariant for the whole native region. Every in-region
            // link must dominate the next one; a jump into its open gap would
            // permit an old frame-slot value and therefore declines.
            let mut reg = obj;
            let mut cursor = lookup_ip;
            let mut fallback_ip = lookup_ip;
            let mut drop_obj_def = None;
            let mut seen = rustc_hash::FxHashSet::default();
            let recv_src = 'source: loop {
                if !seen.insert(reg) {
                    break 'source None;
                }
                let nearest = (s..cursor)
                    .rev()
                    .find(|&j| crate::codegen::writes_reg(&caller.code[j]) == Some(reg));
                let Some(def_ip) = nearest else {
                    // A true live-in is usable only when no later region op can
                    // replace it before a subsequent loop iteration.
                    if caller.code[s..=e]
                        .iter()
                        .any(|ins| crate::codegen::writes_reg(ins) == Some(reg))
                    {
                        break 'source None;
                    }
                    break 'source Some(TaPinSrc::Reg(reg));
                };
                if reg == obj && cursor == lookup_ip {
                    drop_obj_def = Some(def_ip);
                }
                let jp = jump_prefix.get_or_insert_with(|| jump_target_prefix(&caller.code));
                if has_jump_target_in(jp, def_ip + 1, cursor) {
                    break 'source None;
                }
                fallback_ip = fallback_ip.min(def_ip);
                match caller.code[def_ip] {
                    Instr::Move { dst, src } if dst == reg => {
                        reg = src;
                        cursor = def_ip;
                    }
                    Instr::LoadGlobal { dst, idx }
                        if dst == reg && !stored_globals.contains(&idx) =>
                    {
                        break 'source Some(TaPinSrc::Global(idx));
                    }
                    _ => break 'source None,
                }
            };
            let Some(recv_src) = recv_src else {
                if log {
                    eprintln!("[int-computed] fn{func_id}@{ip} DECLINE unstable receiver");
                }
                continue;
            };
            if let Some(def_ip) = drop_obj_def {
                // The success path omits this object-valued def (integer homes
                // cannot represent it). It must be a truly transient call temp:
                // no intervening or out-of-region read may observe the slot.
                let mut allowed_uses = vec![ip];
                if let Some(get_ip) = site.get_ip {
                    allowed_uses.push(get_ip);
                }
                if computed_drop_obj_is_observable(
                    &caller.code,
                    obj,
                    def_ip,
                    ip,
                    s,
                    e,
                    &allowed_uses,
                ) {
                    if log {
                        eprintln!(
                            "[int-computed] fn{func_id}@{ip} DECLINE receiver temp is observable"
                        );
                    }
                    continue;
                }
            }
            if let (Some(get_ip), Some(callee)) = (site.get_ip, site.callee) {
                // The captured GetIndex result is omitted beside its call. It
                // may feed that exact CallWithThis and nothing else; otherwise
                // the boxed function value remains observable.
                if computed_drop_obj_is_observable(&caller.code, callee, get_ip, ip, s, e, &[ip]) {
                    if log {
                        eprintln!(
                            "[int-computed] fn{func_id}@{ip} DECLINE captured callee temp is observable"
                        );
                    }
                    continue;
                }
            }
            let recv = match recv_src {
                TaPinSrc::Global(g) => self
                    .globals
                    .get(g as usize)
                    .copied()
                    .unwrap_or(Value::UNDEFINED),
                TaPinSrc::Reg(r) => self.get(base, r),
                TaPinSrc::Prop { .. } => Value::UNDEFINED,
            };
            if !recv.is_heap()
                || self.arguments_objs.contains_key(&recv.heap_index())
                || self.array_elements_overlaid(recv.heap_index())
            {
                continue;
            }
            let items = match self.heap.get(recv.heap_index()) {
                HeapObj::Array(items) if !items.is_empty() && items.len() <= MAX_ARMS => items,
                _ => continue,
            };
            if Value::any_hole(&items) {
                continue;
            }

            let mut variants = Vec::with_capacity(items.len());
            let mut failed = false;
            for (index, &callee_value) in items.iter().enumerate() {
                if self
                    .array_index_override(recv.heap_index(), index)
                    .is_some()
                {
                    failed = true;
                    break;
                }
                let Some((fid, _closure)) = self.ic_plain_fn(callee_value) else {
                    failed = true;
                    break;
                };
                // Dynamic/foreign program ids can share an integer fid with a
                // root function. Keep this lane to root-realm main/module funcs.
                if self.get_function_realm(callee_value) != 0
                    || !(self.is_main_func(fid) || self.loader_module_func(fid))
                {
                    failed = true;
                    break;
                }
                let callee = self.func(fid as usize);
                if !callee.upvalues.is_empty() || callee.param_count != argc {
                    failed = true;
                    break;
                }
                let Some((body, default_arg_mask)) =
                    crate::codegen::callee_leaf_ok_for_call(callee, argc)
                else {
                    failed = true;
                    break;
                };
                if default_arg_mask != 0
                    || !matches!(body.last(), Some(Instr::Return { .. }))
                    || !pure_int_body(callee, &body)
                    || body.iter().any(|ins| match *ins {
                        Instr::LoadConst { idx, .. } => !callee
                            .constants
                            .get(idx as usize)
                            .is_some_and(|v| v.is_int()),
                        _ => false,
                    })
                {
                    failed = true;
                    break;
                }
                let mut consts = FxHashMap::default();
                for ins in &body {
                    if let Instr::LoadConst { idx, .. } = *ins {
                        consts.insert(idx, callee.constants[idx as usize].bits());
                    }
                }
                let uninit_mask = crate::codegen::splice_uninit_mask(
                    &body,
                    callee.reg_count as usize,
                    callee.param_count as usize,
                );
                if uninit_mask != 0 {
                    failed = true;
                    break;
                }
                let Some(defs) = crate::codegen::splice_body_defs(&body) else {
                    failed = true;
                    break;
                };
                let mut alias_params = 0u64;
                if crate::codegen::splice_alias_enabled() {
                    for p in 0..argc.min(63) {
                        if defs & (1u64 << (1 + p)) == 0 {
                            alias_params |= 1u64 << p;
                        }
                    }
                }
                let body_has_direct_global = body.iter().any(|ins| {
                    matches!(
                        ins,
                        Instr::LoadGlobal { .. }
                            | Instr::LoadGlobalOrUndefined { .. }
                            | Instr::StoreGlobal { .. }
                            | Instr::StoreGlobalStrict { .. }
                            | Instr::StoreGlobalResolved { .. }
                    )
                });
                let direct_global_route_epoch = if body_has_direct_global {
                    let route_is_exact = self.global_route_epoch < u32::MAX
                        && self.current_realm_id().is_none()
                        && self.jit_func_eligible(fid)
                        && !self
                            .closure_eval_scope
                            .contains_key(&callee_value.heap_index())
                        && body.iter().all(|ins| match *ins {
                            Instr::LoadGlobal { idx, .. }
                            | Instr::LoadGlobalOrUndefined { idx, .. } => {
                                self.global_slot_directly_routable(idx)
                            }
                            Instr::StoreGlobal { idx, .. }
                            | Instr::StoreGlobalStrict { idx, .. } => {
                                self.global_store_slot_directly_routable(idx)
                            }
                            Instr::StoreGlobalResolved { .. } => false,
                            _ => true,
                        });
                    if !route_is_exact {
                        if log {
                            eprintln!(
                                "[int-computed] fn{func_id}@{ip} arm {index} DECLINE direct-global route is not exact"
                            );
                        }
                        failed = true;
                        break;
                    }
                    Some(self.global_route_epoch)
                } else {
                    None
                };
                let empty_upvals = FxHashMap::default();
                let empty_nested = FxHashMap::default();
                let typed_lane = match crate::codegen::build_typed_lane_guarded(
                    &body,
                    callee.param_count,
                    argc,
                    arg_base,
                    caller.reg_count,
                    callee.reg_count,
                    &empty_upvals,
                    &empty_upvals,
                    &consts,
                    &empty_nested,
                    direct_global_route_epoch,
                    self.jit_math_imul_guard(),
                ) {
                    Ok(lane) => lane,
                    Err(reason) => {
                        if log {
                            eprintln!(
                                "[int-computed] fn{func_id}@{ip} arm {index} DECLINE typed lane ({reason})"
                            );
                        }
                        failed = true;
                        break;
                    }
                };
                variants.push(LeafInlinePlan {
                    callee_bits: callee_value.bits(),
                    callee_ver: self.heap.version_of(callee_value.heap_index()),
                    same_proto_fid: None,
                    same_proto_guard: crate::vm::helpers_misc::jit_leaf_same_func_proto as *const () as usize,
                    reg_window: caller.reg_count,
                    callee_reg_count: callee.reg_count,
                    this_bits: Value::UNDEFINED.bits(), // body provably never reads r0
                    this_reg: None,
                    new_lane: None,
                    inner_new: rustc_hash::FxHashMap::default(),
                    class_values: rustc_hash::FxHashMap::default(),
                    class_epoch: 0,
                    class_guard: None,
                    own_method_guard: None,
                    prop_shapes: FxHashMap::default(),
                    prop_key_ids: FxHashMap::default(),
                    param_count: callee.param_count,
                    default_arg_mask: 0,
                    body,
                    consts,
                    string_constants: callee.string_constants.clone(),
                    upvals: FxHashMap::default(),
                    upval_vals: FxHashMap::default(),
                    cell_get: crate::vm::helpers_misc::jit_cell_get as *const () as usize,
                    cell_set: crate::vm::helpers_misc::jit_cell_set as *const () as usize,
                    prop_get: crate::vm::helpers_misc::jit_get_prop_leaf as *const () as usize,
                    callee_fid: fid,
                    nested: FxHashMap::default(),
                    uninit_mask,
                    alias_params,
                    slot_guard: None,
                    direct_global_route_epoch,
                    typed_lane: Some(typed_lane),
                    span_code_unit_pred: None,
                });
            }
            if failed || variants.len() != items.len() {
                continue;
            }
            if log {
                eprintln!(
                    "[int-computed] fn{func_id}@{ip} ELIGIBLE arms={} fallback=@{fallback_ip}",
                    variants.len()
                );
            }
            plans.insert(
                ip,
                DenseComputedLeafPlan {
                    recv_src,
                    recv_bits: recv.bits(),
                    recv_ver: self.heap.version_of(recv.heap_index()),
                    fallback_ip: fallback_ip as u32,
                    drop_obj_def: drop_obj_def.map(|v| v as u32),
                    variants,
                    guard_helper: crate::vm::helpers_misc::jit_dense_computed_leaf_guard as *const () as usize,
                },
            );
        }
        plans
    }

    /// Tier C's known-shape property lane (`codegen::PropShapePlan`): for each
    /// `GetProp`, and each `SetProp` a write proved writable, the receiver
    /// shape and own data slot the interpreter last found its key at
    /// (`Vm::ic_cell_own_pair`). Empty under `ZIPP_NO_PROP_SHAPE_LANE=1`.
    #[cfg(jit_native)]
    pub(crate) fn build_prop_shape_plan(&self, func_id: u32) -> crate::codegen::PropShapePlan {
        self.build_prop_shape_plan_for(func_id, &self.func(func_id as usize).code)
    }

    #[cfg(jit_native)]
    pub(crate) fn build_prop_shape_plan_for(
        &self,
        func_id: u32,
        code: &[Instr],
    ) -> crate::codegen::PropShapePlan {
        let mut plan = crate::codegen::PropShapePlan::default();
        if !crate::codegen::prop_shape_lane_enabled() || self.py_plans_skipped(func_id) {
            return plan;
        }
        for (ip, instr) in code.iter().enumerate() {
            let set = match instr {
                Instr::GetProp { .. } => false,
                Instr::SetProp { .. } => true,
                _ => continue,
            };
            if let Some((shape, slot, writable)) = self.ic_cell_own_pair(func_id, ip) {
                if !set || writable {
                    plan.insert(ip, (shape, slot));
                }
            }
        }
        plan
    }

    /// The accessor lanes (`codegen::AccLanePlan`) of `func_id`'s property
    /// sites whose cache's first way is an accessor (`Vm::ic_acc_lane`),
    /// leaked: the emitted code hands each lane's address to its helper.
    /// `None` for none, and under `ZIPP_NO_ACC_LANE=1`.
    #[cfg(jit_native)]
    pub(crate) fn build_acc_lane_plan(&self, func_id: u32) -> Option<&'static crate::codegen::AccLanePlan> {
        if !crate::codegen::acc_lane_enabled() || self.py_plans_skipped(func_id) {
            return None;
        }
        let mut plan = crate::codegen::AccLanePlan::default();
        for (ip, instr) in self.func(func_id as usize).code.iter().enumerate() {
            let (name, set) = match *instr {
                Instr::GetProp { name, .. } => (name, false),
                Instr::SetProp { name, .. } => (name, true),
                _ => continue,
            };
            if let Some(lane) = self.ic_acc_lane(func_id, ip, name, set) {
                plan.insert(ip, lane);
            }
        }
        if plan.is_empty() {
            return None;
        }
        Some(Box::leak(Box::new(plan)))
    }

    /// The private-field lanes (`codegen::PrivLanePlan`) of `func_id`'s
    /// private reads and writes whose cache's first way is a field
    /// (`IcEntry::Private`) of a class declaration evaluated once so far,
    /// leaked like the accessor lanes. `None` for none, without a probed
    /// layout (`priv_layout`), under a metering recorder, and under
    /// `ZIPP_NO_PRIV_LANE=1`.
    #[cfg(jit_native)]
    pub(crate) fn build_priv_lane_plan(&mut self, func_id: u32) -> Option<&'static crate::codegen::PrivLanePlan> {
        self.priv_lanes_of(func_id).map(|p| &*Box::leak(Box::new(p)))
    }

    /// [`Self::build_priv_lane_plan`]'s lanes.
    #[cfg(jit_native)]
    pub(crate) fn priv_lanes_of(&mut self, func_id: u32) -> Option<crate::codegen::PrivLanePlan> {
        if !crate::codegen::priv_lane_enabled() || self.py_plans_skipped(func_id) {
            return None;
        }
        #[cfg(feature = "instrument")]
        if self.jit.metered() {
            return None;
        }
        #[cfg(feature = "safe-sandbox")]
        {
            return None;
        }
        #[cfg(not(feature = "safe-sandbox"))]
        {
            let layout = *priv_layout()?;
            let func: &'p crate::bytecode::FuncProto = self.func(func_id as usize);
            let mut plan = crate::codegen::PrivLanePlan { layout, lanes: rustc_hash::FxHashMap::default() };
            for (ip, instr) in func.code.iter().enumerate() {
                let private = match *instr {
                    Instr::GetProp { name, .. } | Instr::SetProp { name, .. } => func
                        .string_constants
                        .get(name as usize)
                        .is_some_and(|k| crate::vm::is_private_key(k)),
                    Instr::SetPrivate { .. } | Instr::HasProp { brand: true, .. } => true,
                    _ => false,
                };
                if !private || self.priv_unfit.contains(&(func_id, ip as u32)) {
                    continue;
                }
                let mut lane = crate::codegen::PrivLane {
                    brand: 0,
                    id: 0,
                    pos: 0,
                    flag: 0,
                    ways: 0,
                    shapes: [(0, 0); 8],
                    method: 0,
                };
                let class_id = if let Some((ways, class_id, brand, id)) = self.ic_private_shape_ways(func_id, ip) {
                    (lane.brand, lane.id) = (brand, id);
                    for (at, way) in lane.shapes.iter_mut().zip(ways) {
                        *at = way;
                        lane.ways += 1;
                    }
                    class_id
                } else {
                    // An update of a listed field and a test go through the
                    // helper.
                    if matches!(instr, Instr::SetProp { .. } | Instr::HasProp { .. }) {
                        continue;
                    }
                    let Some((brand, id, pos)) = self.ic_private_field_way0_plan(func_id, ip) else {
                        continue;
                    };
                    if pos >= 4096 {
                        continue;
                    }
                    (lane.brand, lane.id, lane.pos) = (brand, id, pos);
                    let Some(&owner) = self.brand_owner.get(&brand) else {
                        continue;
                    };
                    match self.heap.get(owner) {
                        HeapObj::Class(c) => c.class_id,
                        _ => continue,
                    }
                };
                if self.class_repeated(class_id) {
                    continue;
                }
                let flag = self.jit_private_class_flags.entry(class_id).or_insert_with(|| Box::new(1));
                if **flag == 0 {
                    continue;
                }
                lane.flag = &**flag as *const u8 as usize;
                if lane.id == crate::vm::values::BRAND_ENTRY && !self.priv_lane_method(func, ip, &mut lane) {
                    continue;
                }
                plan.lanes.insert(ip, lane);
            }
            if plan.lanes.is_empty() {
                return None;
            }
            self.priv_lanes_share(func_id, &mut plan);
            Some(plan)
        }
    }

    /// Make `lane`, of the site at `ip`, the lane of the private method the
    /// site reads. `false` for a site that reads none.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn priv_lane_method(&mut self, func: &crate::bytecode::FuncProto, ip: usize, lane: &mut crate::codegen::PrivLane) -> bool {
        let Some(Instr::GetProp { name, .. }) = func.code.get(ip) else { return false };
        let Some(key) = func.string_constants.get(*name as usize) else { return false };
        let Some(&owner) = self.brand_owner.get(&lane.brand) else { return false };
        let Some(m) = self.private_member_from_owner(owner, key, 1).filter(|m| m.is_heap()) else { return false };
        // The compiled code holds it by its bits.
        if self.const_props_rooted_fns.insert(m.bits()) {
            self.jit_const_strings.push(m);
        }
        lane.method = m.bits();
        lane.shapes.iter_mut().for_each(|w| w.1 = 0);
        true
    }

    /// Give each private field site of `func_id` the layouts its other sites
    /// on the same register met, where they hold the site's field too: a
    /// method's sites all see the receivers it was called on, whichever of
    /// its branches ran.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn priv_lanes_share(&mut self, func_id: u32, plan: &mut crate::codegen::PrivLanePlan) {
        let func: &'p crate::bytecode::FuncProto = self.func(func_id as usize);
        // The sites that name a field, with the register of the object.
        let site = |ip: usize| match *func.code.get(ip)? {
            Instr::GetProp { obj, name, .. } | Instr::SetProp { obj, name, .. } | Instr::SetPrivate { obj, name, .. } => {
                let key = func.string_constants.get(name as usize)?;
                crate::vm::is_private_key(key).then_some((obj, key.as_str()))
            }
            _ => None,
        };
        let mut seen: Vec<(u16, u32)> = Vec::new();
        let mut ips: Vec<usize> = plan.lanes.keys().copied().collect();
        ips.sort_unstable();
        for ip in ips {
            let Some((obj, _)) = site(ip) else { continue };
            for &(shape, _) in plan.lanes[&ip].shapes() {
                if !seen.contains(&(obj, shape)) {
                    seen.push((obj, shape));
                }
            }
        }
        if seen.is_empty() || seen.len() > 64 {
            return;
        }
        for ip in 0..func.code.len() {
            let Some((obj, key)) = site(ip) else { continue };
            if self.priv_unfit.contains(&(func_id, ip as u32)) {
                continue;
            }
            let mut lane = match plan.lanes.get(&ip) {
                Some(l) if l.ways == 0 => continue,
                Some(l) => *l,
                // Maybe an initializer's, which adds the field and throws for
                // an object that has it.
                None if matches!(func.code[ip], Instr::SetProp { .. }) => continue,
                None => {
                    let Some((class_id, brand, id)) = self.priv_named(func_id, key) else { continue };
                    if self.class_repeated(class_id) {
                        continue;
                    }
                    let flag = self.jit_private_class_flags.entry(class_id).or_insert_with(|| Box::new(1));
                    if **flag == 0 {
                        continue;
                    }
                    let flag = &**flag as *const u8 as usize;
                    let mut lane =
                        crate::codegen::PrivLane { brand, id, pos: 0, flag, ways: 0, shapes: [(0, 0); 8], method: 0 };
                    if id == crate::vm::values::BRAND_ENTRY && !self.priv_lane_method(func, ip, &mut lane) {
                        continue;
                    }
                    lane
                }
            };
            let hidden = self.priv_key(lane.brand, lane.id);
            for &(_, shape) in seen.iter().filter(|&&(o, _)| o == obj) {
                let n = lane.ways as usize;
                if n == lane.shapes.len() {
                    break;
                }
                if lane.shapes().iter().any(|&(sh, _)| sh == shape) {
                    continue;
                }
                if let Some(slot) = crate::shape::slot_of(shape, &hidden) {
                    lane.shapes[n] = (shape, if lane.method == 0 { slot } else { 0 });
                    lane.ways += 1;
                }
            }
            if lane.ways > 0 {
                plan.lanes.insert(ip, lane);
            }
        }
    }

    /// Tier C's class-method lane (`codegen::ClassReadPlan`): for each
    /// `GetProp` or `CallMethod` whose interpreter cache's first way read a
    /// class instance's method (`Vm::ic_class_method_read`), that read and
    /// its guards. Empty under `ZIPP_NO_CLASS_READ_LANE=1`.
    #[cfg(jit_native)]
    pub(crate) fn build_class_read_plan(&self, func_id: u32) -> crate::codegen::ClassReadPlan {
        let mut plan = crate::codegen::ClassReadPlan::default();
        if !crate::codegen::class_read_lane_enabled() || self.py_plans_skipped(func_id) {
            return plan;
        }
        for (ip, instr) in self.func(func_id as usize).code.iter().enumerate() {
            if matches!(instr, Instr::GetProp { .. } | Instr::CallMethod { .. }) {
                if let Some(lane) = self.ic_class_method_read(func_id, ip) {
                    plan.insert(ip, lane);
                }
            }
        }
        plan
    }

    /// Q4 v1: build the leaf-call inline plan for a memory-path region — the set
    /// of `Call` sites in `[start, end]` whose monomorphic cached callee is a
    /// PLAIN LEAF (`callee_leaf_ok`) the region emitter can inline straight-line.
    /// Each entry carries the callee's identity bits (the runtime guard), the
    /// scratch-window offset (the caller's `reg_count`), and the body to emit.
    /// A site not in the map keeps the per-call `jit_call_ic` helper.
    ///
    /// Resolution uses the LIVE per-site IC (`ic_call_mono`, read-only): the
    /// loop has executed `OSR_THRESHOLD` times by OSR-compile, so a hot
    /// monomorphic call already has its `Callee` way filled. A polymorphic /
    /// unfilled site simply isn't inlined.
    /// B257: the `MakeFunc` ips of `func_id` licensed for the PLAIN helper
    /// lane (`jit_make_func_plain`), each mapped to its child id. Licensed
    /// means the child is a JIT-eligible, capture-free, non-arrow proto —
    /// the immutable-bytecode facts `make_func_preflight` re-derives on
    /// every call — so the emitted site can bake the child id and, when the
    /// realm and eval-scope side tables are empty (two VM bytes the emitted
    /// code guards), skip the activation lookup entirely. The plan is empty
    /// under `ZIPP_NO_THIN_ALLOC` / `ZIPP_NO_MAKEFUNC_PLAIN`, so those sites
    /// keep the general Tier-C lowering.
    /// Scan `func_id`'s bytecode for constant enum-object switch chains:
    /// runs of `>= 4` consecutive `(UpvalGet|LoadGlobal); GetProp; Eq; JumpIfTrue`
    /// groups where every case reads an own non-accessor `Int` property of the
    /// same plain object (`State.Text`, `State.DATA`, ...) spanning at most 256
    /// values. Watches each baked enum object via `mark_class_proto` +
    /// `pin_mirror_dict` + `const_watched_objs` so any future mutation steps
    /// `Heap::versions[oidx]` and invalidates the switch guard immediately.
    #[cfg(jit_native)]
    pub(crate) fn build_enum_switch_plan(
        &mut self,
        func_id: u32,
    ) -> rustc_hash::FxHashMap<usize, crate::codegen::EnumSwitchPlan> {
        let mut out = rustc_hash::FxHashMap::default();
        if self.py_plans_skipped(func_id) || self.jit.metered() {
            return out;
        }
        let func_count = self.main_func_count.saturating_add(self.eval_funcs.len());
        if func_id as usize >= func_count || !self.jit_func_eligible(func_id) {
            return out;
        }
        let proto = self.func(func_id as usize);
        let code = &proto.code;
        let n = code.len();
        if n < 17 {
            return out;
        }
        // Each case ends in JumpIfTrue and occupies four instructions. Most
        // functions have no such chain. Skip the liveness and closure work
        // unless four consecutive cases are structurally possible.
        let Some(mut ip) = code.windows(16).position(|group| {
            (3..16).step_by(4).all(|branch| matches!(group[branch], Instr::JumpIfTrue { .. }))
        }) else {
            return out;
        };
        // Build interior jump-target mask and per-register read counts so we
        // never jump over a branch landing and can skip storing dead `u_reg`s
        // (JS switch compilation allocates fresh dead temps per case for
        // `LoadGlobal(State)`).
        let mut targeted = vec![false; n];
        let mut read_count = vec![0u32; proto.reg_count as usize];
        let mut uses_buf = Vec::new();
        for instr in code.iter() {
            if let Some(t) = crate::codegen::bytecode_control_target(instr) {
                if (t as usize) < n {
                    targeted[t as usize] = true;
                }
            }
            uses_buf.clear();
            crate::codegen::instr_uses_into(instr, &mut uses_buf);
            for &r in &uses_buf {
                if let Some(cnt) = read_count.get_mut(r as usize) {
                    *cnt = cnt.saturating_add(1);
                }
            }
        }
        // Active closure upvalue table if we are compiling while executing `func_id`.
        let active_closure = self
            .frames
            .iter()
            .rev()
            .find(|f| f.func == func_id && f.closure != NO_CLOSURE)
            .map(|f| f.closure);
        let active_upvals: Option<Vec<Value>> = active_closure.and_then(|c| match self.heap.get(c) {
            HeapObj::Closure {
                upvalues: crate::heap::Upvals::Vals { len, vals },
                ..
            } => Some(vals[..*len as usize].to_vec()),
            HeapObj::Closure { upvalues, .. } => upvalues
                .as_cells()
                .map(|cells| cells.iter().map(|&cell| self.heap.cell_get(cell)).collect()),
            _ => None,
        });

        struct Cand {
            start_ip: usize,
            x: u16,
            u_reg: Option<u16>,
            c_reg: u16,
            t_reg: u16,
            upval_idx: Option<u16>,
            global_idx: u32,
            enum_obj_idx: u32,
            n_cases: usize,
            min_val: i32,
            last_val: i32,
            targets: Vec<Option<u32>>,
        }
        let mut cands: Vec<Cand> = Vec::new();
        while ip + 16 <= n {
            let (u0, up0, g0) = match code[ip] {
                Instr::UpvalGet { dst, idx } => (dst, Some(idx), 0u32),
                Instr::LoadGlobal { dst, idx } => (dst, None, idx),
                _ => {
                    ip += 1;
                    continue;
                }
            };
            // Resolve the live enum object Value before scanning the chain.
            let live_val = match up0 {
                Some(up) => active_upvals
                    .as_ref()
                    .and_then(|uv| uv.get(up as usize).copied()),
                None => self.globals.get(g0 as usize).copied(),
            };
            let Some(val) = live_val else {
                ip += 1;
                continue;
            };
            if !val.is_heap() {
                ip += 1;
                continue;
            }
            let oidx = val.heap_index();
            if (oidx == self.global_this && self.global_this != 0)
                || (!self.module_namespaces.is_empty() && self.module_namespaces.contains_key(&oidx))
                || (!self.deferred_ns_state.is_empty() && self.deferred_ns_state.contains_key(&oidx))
            {
                ip += 1;
                continue;
            }
            let HeapObj::Object(m) = self.heap.get(oidx) else {
                ip += 1;
                continue;
            };
            if m.is_ctor {
                ip += 1;
                continue;
            }

            let mut x0: Option<u16> = None;
            let mut c0: Option<u16> = None;
            let mut t0: Option<u16> = None;
            let mut all_u_dead_or_overwritten = true;
            let mut same_u = true;
            let mut cases: Vec<(i32, u32)> = Vec::new();
            let mut j = ip;
            while j + 3 < n {
                if j > ip && (targeted[j] || targeted[j + 1] || targeted[j + 2] || targeted[j + 3]) {
                    break;
                }
                if j == ip && (targeted[j + 1] || targeted[j + 2] || targeted[j + 3]) {
                    break;
                }
                let uj = match (up0, code[j]) {
                    (Some(up), Instr::UpvalGet { dst, idx }) if idx == up => dst,
                    (None, Instr::LoadGlobal { dst, idx }) if idx == g0 => dst,
                    _ => break,
                };
                let (
                    Instr::GetProp { dst: c, obj, name },
                    Instr::Eq { dst: t, a, b },
                    Instr::JumpIfTrue { cond, target },
                ) = (code[j + 1], code[j + 2], code[j + 3])
                else {
                    break;
                };
                if obj != uj || cond != t || (target as usize) >= n {
                    break;
                }
                let x = if a == c {
                    b
                } else if b == c {
                    a
                } else {
                    break;
                };
                if uj == t || uj == x || c == t || c == x || t == x {
                    break;
                }
                if x0.is_some_and(|v| v != x)
                    || c0.is_some_and(|v| v != c)
                    || t0.is_some_and(|v| v != t)
                {
                    break;
                }
                let u_dead = uj == c || read_count.get(uj as usize).copied().unwrap_or(2) == 1;
                if !u_dead && uj != u0 {
                    break;
                }
                if uj != u0 && !all_u_dead_or_overwritten {
                    break;
                }
                let Some(key_str) = proto.string_constants.get(name as usize) else {
                    break;
                };
                let Some(slot) = m.pos(key_str.as_str()) else {
                    break;
                };
                if m.is_accessor_at(slot) {
                    break;
                }
                let pv = m.val_at(slot);
                if !pv.is_int() || pv.is_uninitialized() {
                    break;
                }
                if !u_dead {
                    all_u_dead_or_overwritten = false;
                }
                if uj != u0 {
                    same_u = false;
                }
                x0 = Some(x);
                c0 = Some(c);
                t0 = Some(t);
                cases.push((pv.as_int(), target));
                j += 4;
            }
            if cases.len() >= 4 && j < n && (all_u_dead_or_overwritten || same_u) {
                let min_v = cases.iter().map(|&(v, _)| v).min().unwrap();
                let max_v = cases.iter().map(|&(v, _)| v).max().unwrap();
                let span_i64 = (max_v as i64) - (min_v as i64);
                if (0..=255).contains(&span_i64) {
                    let mut targets = vec![None; (span_i64 as usize) + 1];
                    for &(v, tgt) in &cases {
                        let slot = (v as i64 - min_v as i64) as usize;
                        if targets[slot].is_none() {
                            targets[slot] = Some(tgt);
                        }
                    }
                    let last_val = cases.last().unwrap().0;
                    cands.push(Cand {
                        start_ip: ip,
                        x: x0.unwrap(),
                        u_reg: if all_u_dead_or_overwritten { None } else { Some(u0) },
                        c_reg: c0.unwrap(),
                        t_reg: t0.unwrap(),
                        upval_idx: up0,
                        global_idx: g0,
                        enum_obj_idx: oidx,
                        n_cases: cases.len(),
                        min_val: min_v,
                        last_val,
                        targets,
                    });
                    ip = j;
                    continue;
                }
            }
            ip += 1;
        }
        // Now apply heap mutations (`mark_class_proto` + `pin_mirror_dict` +
        // `version_step`) and stamp each candidate's post-watch version.
        for cand in cands {
            let oidx = cand.enum_obj_idx;
            if !self.const_watched_objs.contains(&oidx) {
                if let HeapObj::Object(m) = self.heap.get_mut(oidx) {
                    m.mark_class_proto();
                }
                #[cfg(feature = "jit")]
                self.heap.pin_mirror_dict(oidx);
                self.heap.version_step(oidx);
                self.const_watched_objs.insert(oidx);
            }
            let ver = self.heap.version_of(oidx);
            if crate::jitlog_enabled() {
                eprintln!(
                    "[jit] fn{func_id}@{} enum-switch cases={} span={} obj={oidx} ver={ver}",
                    cand.start_ip,
                    cand.n_cases,
                    cand.targets.len()
                );
            }
            out.insert(
                cand.start_ip,
                crate::codegen::EnumSwitchPlan {
                    x: cand.x,
                    u_reg: cand.u_reg,
                    c_reg: cand.c_reg,
                    t_reg: cand.t_reg,
                    upval_idx: cand.upval_idx,
                    global_idx: cand.global_idx,
                    enum_obj_idx: oidx,
                    enum_obj_ver: ver,
                    n_cases: cand.n_cases,
                    min_val: cand.min_val,
                    last_val: cand.last_val,
                    targets: cand.targets,
                },
            );
        }
        out
    }

    /// Constant own-data primitive properties read off objects in
    /// `const_watched_objs` (including enum tables `CharCodes` / `CODE_POINTS` /
    /// `State` auto-watched on first Tier O plan and pinned to dictionary mode).
    /// Maps `GetProp` ip -> `(enum_obj_idx, enum_obj_ver, primitive_val_bits)`.
    #[cfg(jit_native)]
    pub(crate) fn build_const_prop_plan(
        &mut self,
        func_id: u32,
    ) -> rustc_hash::FxHashMap<usize, (u32, u32, u64)> {
        self.build_const_prop_plan_for(func_id, &self.func(func_id as usize).code)
    }

    /// Accept the complete body or its straight-line entry prefix. The latter
    /// is only for partial inlines that reject backedges into the prefix.
    #[cfg(jit_native)]
    pub(crate) fn build_const_prop_plan_for(
        &mut self,
        func_id: u32,
        code: &[Instr],
    ) -> rustc_hash::FxHashMap<usize, (u32, u32, u64)> {
        const MAX_CONST_WATCHED: usize = 256;
        let mut out = rustc_hash::FxHashMap::default();
        if self.py_plans_skipped(func_id) || self.jit.metered() {
            return out;
        }
        let proto = self.func(func_id as usize);
        let n = code.len();
        let nregs = proto.reg_count as usize;
        if n == 0 || nregs == 0 {
            return out;
        }
        let mut reads_prop = false;
        let mut loads_global = false;
        let mut targeted = vec![false; n];
        for instr in code {
            reads_prop |= matches!(instr, Instr::GetProp { .. } | Instr::CallMethod { .. });
            loads_global |= matches!(instr, Instr::LoadGlobal { .. });
            if let Some(t) = crate::codegen::bytecode_control_target(instr) {
                if (t as usize) < n {
                    targeted[t as usize] = true;
                }
            }
        }
        let active_frame = self
            .frames
            .iter()
            .rev()
            .find(|f| f.func == func_id);
        let active_frame_base = active_frame.map(|f| f.base);
        // Only globals, active parameters and active closure captures can
        // seed the watched-object analysis. Most nested methods have none.
        if !reads_prop || (!loads_global && active_frame.is_none()) {
            return out;
        }
        let active_upvals: Option<Vec<Value>> = self
            .frames
            .iter()
            .rev()
            .find(|f| f.func == func_id && f.closure != NO_CLOSURE)
            .and_then(|f| match self.heap.get(f.closure) {
                HeapObj::Closure {
                    upvalues: crate::heap::Upvals::Vals { len, vals },
                    ..
                } => Some(vals[..*len as usize].to_vec()),
                HeapObj::Closure { upvalues, .. } => upvalues
                    .as_cells()
                    .map(|cells| cells.iter().map(|&cell| self.heap.cell_get(cell)).collect()),
                _ => None,
            });
        let string_ctor_watch = if crate::codegen::opt_str_from_char_enabled()
            && self.realm_global_objs.is_empty()
        {
            self.global_fn_intrinsics[crate::bytecode::GlobalFn::String.index()]
        } else {
            0
        };
        let (array_ctor_watch, object_ctor_watch, number_ctor_watch) =
            if crate::codegen::opt_builtin_const_prop_enabled() && self.realm_global_objs.is_empty()
            {
                (
                    self.array_ctor,
                    self.object_ctor,
                    self.global_fn_intrinsics[crate::bytecode::GlobalFn::Number.index()],
                )
            } else {
                (0, 0, 0)
            };
        let is_builtin_ctor_watch = |oidx: u32| -> bool {
            oidx != 0
                && (oidx == array_ctor_watch
                    || oidx == object_ctor_watch
                    || oidx == number_ctor_watch)
        };
        let allow_fn_tables =
            crate::vm::opt_const_prop_func_enabled() && self.realm_global_objs.is_empty();
        let can_watch_more = self.const_watched_objs.len() < MAX_CONST_WATCHED;
        let watched_idx = |v: Value| -> Option<u32> {
            if !v.is_heap() {
                return None;
            }
            let oidx = v.heap_index();
            if self.const_watched_invalidated.contains(&oidx)
                || (!self.deferred_ns_state.is_empty()
                    && self.deferred_ns_state.contains_key(&oidx))
            {
                return None;
            }
            if self.const_watched_objs.contains(&oidx) {
                return Some(oidx);
            }
            if !can_watch_more {
                return None;
            }
            let HeapObj::Object(m) = self.heap.get(oidx) else {
                return None;
            };
            if (oidx == string_ctor_watch && string_ctor_watch != 0) || is_builtin_ctor_watch(oidx)
            {
                return (!m.class_proto).then_some(oidx);
            }
            if m.is_ctor || m.class_proto {
                return None;
            }
            let slen = m.slot_len();
            if m.extensible && !(4..=256).contains(&slen) {
                return None;
            }
            if slen == 0 || slen > 256 {
                return None;
            }
            let mut fn_slots = 0usize;
            for s in 0..slen {
                if m.is_hole(s) {
                    continue;
                }
                if m.is_accessor_at(s) {
                    return None;
                }
                let sv = m.val_at(s);
                if sv.is_uninitialized() {
                    return None;
                }
                if sv.is_heap() {
                    match self.heap.get(sv.heap_index()) {
                        HeapObj::Str(_) => {}
                        HeapObj::Func(_) | HeapObj::Closure { .. } | HeapObj::Native(_)
                            if allow_fn_tables =>
                        {
                            fn_slots += 1;
                        }
                        _ => return None,
                    }
                }
            }
            if fn_slots > 0 && m.extensible && (fn_slots < 3 || !(4..=256).contains(&slen)) {
                return None;
            }
            Some(oidx)
        };
        let const_fn_safe = |pv: Value| -> bool {
            if !allow_fn_tables || !pv.is_heap() {
                return false;
            }
            let (fid, is_closure) = match self.heap.get(pv.heap_index()) {
                HeapObj::Func(fid) => (*fid, false),
                HeapObj::Closure { func, .. } => (*func, true),
                _ => return false,
            };
            if fid >= crate::heap::FID_MIRROR_FUNC_MAX
                || !(self.is_main_func(fid) || self.loader_module_func(fid))
            {
                return false;
            }
            let ccode = &self.func(fid as usize).code;
            if ccode.iter().any(|ci| matches!(ci, Instr::LoadCallee { .. })) {
                return false;
            }
            if !is_closure {
                return true;
            }
            // For closures, require every `CalleeUpvalGet`/`CalleeUpvalSet`
            // (including nested `MakeClosure`/`MakeArrow` upvalue capture) to
            // occur before any instruction that can run JS, mutate `oidx`, or
            // trigger GC, with no back-edge from past `last` into `0..=last`,
            // so `obj` guarantees the closure stays rooted without extra GC roots.
            let Some(last) = ccode.iter().rposition(|ci| {
                matches!(
                    ci,
                    Instr::UpvalGet { .. }
                        | Instr::UpvalSet { .. }
                        | Instr::MakeClosure { .. }
                        | Instr::MakeArrow { .. }
                )
            }) else {
                return true;
            };
            let prefix_pure = ccode[..last].iter().all(|ci| {
                matches!(
                    ci,
                    Instr::Move { .. }
                        | Instr::LoadInt { .. }
                        | Instr::LoadConst { .. }
                        | Instr::LoadBool { .. }
                        | Instr::LoadNull { .. }
                        | Instr::LoadUndefined { .. }
                        | Instr::LoadGlobal { .. }
                        | Instr::LoadGlobalOrUndefined { .. }
                        | Instr::UpvalGet { .. }
                        | Instr::Eq { .. }
                        | Instr::Ne { .. }
                        | Instr::Not { .. }
                        | Instr::TypeOf { .. }
                        | Instr::Jump { .. }
                        | Instr::JumpIfFalse { .. }
                        | Instr::JumpIfTrue { .. }
                        | Instr::JumpIfNotLt { .. }
                        | Instr::JumpIfNotLe { .. }
                )
            });
            if !prefix_pure {
                return false;
            }
            !ccode[last..].iter().any(|ci| {
                crate::codegen::bytecode_control_target(ci)
                    .is_some_and(|t| (t as usize) <= last)
            })
        };
        let mut pending: Vec<(usize, u32, u64, bool)> = Vec::new();
        let mut reg_watched: Vec<Option<u32>> = vec![None; nregs];
        // Observed runtime values for straight-line registers, used only when
        // `allow_fn_tables` is set to follow 1-hop adapter properties such as
        // `options.adapter.isTag(el)` / `this.treeAdapter.xxx(el)` and
        // already-watched parameter objects. Runtime soundness is always
        // enforced by `Op::GuardConstObj(v, oidx, ver)`.
        let mut reg_val_hint: Vec<Option<Value>> = vec![None; nregs];
        let mut write_count: Vec<u16> = Vec::new();
        let mut sticky_watched: Vec<Option<u32>> = Vec::new();
        let mut sticky_hint: Vec<Option<Value>> = Vec::new();
        if allow_fn_tables {
            write_count.resize(nregs, 0);
            for ci in code {
                if let Some(d) = crate::codegen::writes_reg(ci) {
                    if (d as usize) < nregs {
                        write_count[d as usize] = write_count[d as usize].saturating_add(1);
                    }
                }
                match *ci {
                    Instr::IterNext { done_dst, idx, .. } => {
                        if (done_dst as usize) < nregs {
                            write_count[done_dst as usize] =
                                write_count[done_dst as usize].saturating_add(1);
                        }
                        if (idx as usize) < nregs {
                            write_count[idx as usize] =
                                write_count[idx as usize].saturating_add(1);
                        }
                    }
                    Instr::PushHandler { catch_reg, .. } => {
                        if (catch_reg as usize) < nregs {
                            write_count[catch_reg as usize] =
                                write_count[catch_reg as usize].saturating_add(1);
                        }
                    }
                    Instr::PushFinally {
                        kind_reg, val_reg, ..
                    } => {
                        if (kind_reg as usize) < nregs {
                            write_count[kind_reg as usize] =
                                write_count[kind_reg as usize].saturating_add(1);
                        }
                        if (val_reg as usize) < nregs {
                            write_count[val_reg as usize] =
                                write_count[val_reg as usize].saturating_add(1);
                        }
                    }
                    _ => {}
                }
            }
            sticky_watched.resize(nregs, None);
            sticky_hint.resize(nregs, None);
            if let Some(base) = active_frame_base {
                let pmax = (proto.param_count as usize).min(nregs.saturating_sub(1));
                for r in 0..=pmax {
                    if let Some(v) = self.regs.get(base + r).copied() {
                        let w = if v.is_heap()
                            && self.const_watched_objs.contains(&v.heap_index())
                        {
                            Some(v.heap_index())
                        } else {
                            None
                        };
                        reg_val_hint[r] = Some(v);
                        reg_watched[r] = w;
                        if write_count[r] == 0 {
                            sticky_hint[r] = Some(v);
                            sticky_watched[r] = w;
                        }
                    }
                }
            }
        }
        let mut in_entry = true;
        for (ip, instr) in code.iter().enumerate() {
            if targeted[ip] {
                if ip > 0 {
                    in_entry = false;
                }
                if allow_fn_tables {
                    reg_watched.copy_from_slice(&sticky_watched);
                    reg_val_hint.copy_from_slice(&sticky_hint);
                } else {
                    reg_watched.fill(None);
                    reg_val_hint.fill(None);
                }
            }
            match *instr {
                Instr::LoadGlobal { dst, idx } => {
                    let gv = self.globals.get(idx as usize).copied();
                    let w = gv.and_then(watched_idx);
                    if (dst as usize) < nregs {
                        reg_watched[dst as usize] = w;
                        reg_val_hint[dst as usize] = gv;
                        if allow_fn_tables && in_entry && write_count[dst as usize] == 1 {
                            sticky_watched[dst as usize] = w;
                            sticky_hint[dst as usize] = gv;
                        }
                    }
                }
                Instr::UpvalGet { dst, idx } => {
                    let uv = active_upvals
                        .as_ref()
                        .and_then(|u| u.get(idx as usize).copied());
                    let w = uv.and_then(watched_idx);
                    if (dst as usize) < nregs {
                        reg_watched[dst as usize] = w;
                        reg_val_hint[dst as usize] = uv;
                        if allow_fn_tables && in_entry && write_count[dst as usize] == 1 {
                            sticky_watched[dst as usize] = w;
                            sticky_hint[dst as usize] = uv;
                        }
                    }
                }
                Instr::Move { dst, src } => {
                    let w = reg_watched.get(src as usize).copied().flatten();
                    let h = reg_val_hint.get(src as usize).copied().flatten();
                    if (dst as usize) < nregs {
                        reg_watched[dst as usize] = w;
                        reg_val_hint[dst as usize] = h;
                        if allow_fn_tables && in_entry && write_count[dst as usize] == 1 {
                            sticky_watched[dst as usize] = w;
                            sticky_hint[dst as usize] = h;
                        }
                    }
                }
                Instr::GetProp { dst, obj, name } => {
                    if let Some(oidx) = reg_watched.get(obj as usize).copied().flatten() {
                        if let (Some(key_str), HeapObj::Object(m)) =
                            (proto.string_constants.get(name as usize), self.heap.get(oidx))
                        {
                            if let Some(slot) = m.pos(key_str.as_str()) {
                                if !m.is_accessor_at(slot) {
                                    let pv = m.val_at(slot);
                                    if oidx == string_ctor_watch && string_ctor_watch != 0 {
                                        if pv.is_heap()
                                            && pv.heap_index() < self.gc_floor
                                            && matches!(
                                                self.heap.get(pv.heap_index()),
                                                HeapObj::Native(
                                                    crate::vm::native::STR_FROM_CODE_POINT
                                                        | crate::vm::native::STR_FROM_CHAR_CODE
                                                )
                                            )
                                        {
                                            pending.push((ip, oidx, pv.bits(), false));
                                        }
                                    } else if is_builtin_ctor_watch(oidx) {
                                        let ok = (!pv.is_uninitialized() && !pv.is_heap())
                                            || (pv.is_heap()
                                                && pv.heap_index() < self.gc_floor
                                                && matches!(
                                                    self.heap.get(pv.heap_index()),
                                                    HeapObj::Native(_)
                                                ));
                                        if ok {
                                            pending.push((ip, oidx, pv.bits(), false));
                                        }
                                    } else if !pv.is_uninitialized()
                                        && (!pv.is_heap()
                                            || (const_atom_props_enabled()
                                                && self.heap.is_atom(pv.heap_index())))
                                    {
                                        // Unlike ordinary heap values, interned characters and
                                        // literal atoms stay rooted for the VM's lifetime. Fold
                                        // all their reads on these tables, not just comparisons:
                                        // watching the table disables its shaped load path.
                                        // GuardConstObj still checks identity and version.
                                        pending.push((ip, oidx, pv.bits(), false));
                                    } else if !m.extensible
                                        && allow_fn_tables
                                        && pv.is_heap()
                                        && matches!(
                                            self.heap.get(pv.heap_index()),
                                            HeapObj::Func(fid) | HeapObj::Closure { func: fid, .. }
                                                if *fid < crate::heap::FID_MIRROR_FUNC_MAX
                                                    && (self.is_main_func(*fid)
                                                        || self.loader_module_func(*fid))
                                        )
                                    {
                                        // Non-extensible namespace/frozen export tables (e.g.
                                        // `import * as boolbase from "boolbase"`): root the
                                        // function value in `jit_const_strings` so any read
                                        // (comparisons, value loads, calls) folds cleanly behind
                                        // `GuardConstObj`.
                                        pending.push((ip, oidx, pv.bits(), true));
                                    } else if const_fn_safe(pv) {
                                        // Fold `GetProp` of a watched function only when `dst` is
                                        // consumed exclusively as `callee` of an immediate
                                        // untargeted `CallWithThis` overwriting `dst`, with only
                                        // pure non-GC instructions in between (so `obj` roots `pv`
                                        // until entry and `dst` cannot linger in later frame states).
                                        let lim = (ip + 8).min(n.saturating_sub(1));
                                        let mut ok_call = false;
                                        for j in (ip + 1)..=lim {
                                            if targeted[j] {
                                                break;
                                            }
                                            match code[j] {
                                                Instr::CallWithThis {
                                                    callee,
                                                    this_v,
                                                    arg_base,
                                                    argc,
                                                    ..
                                                } => {
                                                    // Exact post-call deadness of `dst` (when
                                                    // `cdst != dst`) is enforced in `opt/build.rs`
                                                    // via `live_before[j + 1]`.
                                                    if callee == dst
                                                        && this_v != dst
                                                        && !(dst >= arg_base
                                                            && dst < arg_base.saturating_add(argc))
                                                    {
                                                        ok_call = true;
                                                    }
                                                    break;
                                                }
                                                Instr::Move { dst: md, src }
                                                    if md != dst && md != obj && src != dst => {}
                                                Instr::UpvalGet { dst: md, .. }
                                                | Instr::LoadInt { dst: md, .. }
                                                | Instr::LoadConst { dst: md, .. }
                                                | Instr::LoadBool { dst: md, .. }
                                                | Instr::LoadNull { dst: md }
                                                | Instr::LoadUndefined { dst: md }
                                                    if md != dst && md != obj => {}
                                                _ => break,
                                            }
                                        }
                                        if ok_call {
                                            pending.push((ip, oidx, pv.bits(), false));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let (next_w, next_h) = if allow_fn_tables {
                        if let Some(ov) = reg_val_hint.get(obj as usize).copied().flatten() {
                            if ov.is_heap() {
                                if let (Some(key_str), HeapObj::Object(om)) = (
                                    proto.string_constants.get(name as usize),
                                    self.heap.get(ov.heap_index()),
                                ) {
                                    if let Some(slot) = om.pos(key_str.as_str()) {
                                        if !om.is_accessor_at(slot) {
                                            let sv = om.val_at(slot);
                                            if sv.is_heap() {
                                                (watched_idx(sv), Some(sv))
                                            } else {
                                                (None, None)
                                            }
                                        } else {
                                            (None, None)
                                        }
                                    } else {
                                        (None, None)
                                    }
                                } else {
                                    (None, None)
                                }
                            } else {
                                (None, None)
                            }
                        } else {
                            (None, None)
                        }
                    } else {
                        (None, None)
                    };
                    if (dst as usize) < nregs {
                        reg_watched[dst as usize] = next_w;
                        reg_val_hint[dst as usize] = next_h;
                        if allow_fn_tables && in_entry && write_count[dst as usize] == 1 {
                            sticky_watched[dst as usize] = next_w;
                            sticky_hint[dst as usize] = next_h;
                        }
                    }
                }
                Instr::CallMethod { dst, obj, name, .. } => {
                    if allow_fn_tables {
                        if let Some(oidx) = reg_watched.get(obj as usize).copied().flatten() {
                            if oidx != string_ctor_watch && !is_builtin_ctor_watch(oidx) {
                                if let (Some(key_str), HeapObj::Object(m)) = (
                                    proto.string_constants.get(name as usize),
                                    self.heap.get(oidx),
                                ) {
                                    if let Some(slot) = m.pos(key_str.as_str()) {
                                        if !m.is_accessor_at(slot) {
                                            let pv = m.val_at(slot);
                                            if const_fn_safe(pv) {
                                                pending.push((ip, oidx, pv.bits(), false));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if (dst as usize) < nregs {
                        reg_watched[dst as usize] = None;
                        reg_val_hint[dst as usize] = None;
                    }
                }
                Instr::Jump { .. }
                | Instr::JumpIfFalse { .. }
                | Instr::JumpIfTrue { .. }
                | Instr::JumpIfNotLt { .. }
                | Instr::JumpIfNotLe { .. }
                | Instr::Return { .. }
                | Instr::ReturnUndefined
                | Instr::Throw { .. }
                | Instr::JumpFinally { .. } => {
                    in_entry = false;
                    if allow_fn_tables {
                        reg_watched.copy_from_slice(&sticky_watched);
                        reg_val_hint.copy_from_slice(&sticky_hint);
                    } else {
                        reg_watched.fill(None);
                        reg_val_hint.fill(None);
                    }
                }
                _ => {
                    if let Some(d) = crate::codegen::writes_reg(instr) {
                        if (d as usize) < nregs {
                            reg_watched[d as usize] = None;
                            reg_val_hint[d as usize] = None;
                        }
                    }
                    match *instr {
                        Instr::IterNext { done_dst, idx, .. } => {
                            if (done_dst as usize) < nregs {
                                reg_watched[done_dst as usize] = None;
                                reg_val_hint[done_dst as usize] = None;
                            }
                            if (idx as usize) < nregs {
                                reg_watched[idx as usize] = None;
                                reg_val_hint[idx as usize] = None;
                            }
                        }
                        Instr::PushHandler { catch_reg, .. } => {
                            if (catch_reg as usize) < nregs {
                                reg_watched[catch_reg as usize] = None;
                                reg_val_hint[catch_reg as usize] = None;
                            }
                        }
                        Instr::PushFinally { kind_reg, val_reg, .. } => {
                            if (kind_reg as usize) < nregs {
                                reg_watched[kind_reg as usize] = None;
                                reg_val_hint[kind_reg as usize] = None;
                            }
                            if (val_reg as usize) < nregs {
                                reg_watched[val_reg as usize] = None;
                                reg_val_hint[val_reg as usize] = None;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        for (ip, oidx, bits, root_fn) in pending {
            if !self.const_watched_objs.contains(&oidx) {
                if self.const_watched_objs.len() >= MAX_CONST_WATCHED {
                    continue;
                }
                if let HeapObj::Object(m) = self.heap.get_mut(oidx) {
                    m.mark_class_proto();
                }
                self.heap.pin_mirror_dict(oidx);
                self.heap.version_step(oidx);
                self.const_watched_objs.insert(oidx);
            }
            if root_fn && self.const_props_rooted_fns.insert(bits) {
                self.jit_const_strings.push(Value::from_bits(bits));
            }
            out.insert(ip, (oidx, self.heap.version_of(oidx), bits));
        }
        out
    }

    /// Check whether an already-recorded `pure_factory_info[fid]` still matches
    /// live globals, `global_route_epoch`, `Array.prototype`, and `Object.prototype`.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn pure_factory_info_matches(&self, fid: u32) -> bool {
        let Some(Some(info)) = self.pure_factory_info.get(&fid) else {
            return false;
        };
        info.route_epoch == self.global_route_epoch
            && info.arr_proto_ver == self.heap.version_of(self.arr_proto)
            && info.obj_proto_ver == self.heap.version_of(self.obj_proto)
            && info.deps.iter().all(|&(g, b)| {
                self.globals
                    .get(g as usize)
                    .is_some_and(|v| v.bits() == b)
            })
    }

    /// Check (and lazily re-verify after major GC) whether `fid` is a live pure
    /// 1-arg closure factory whose global/prototype dependencies still hold.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn pure_factory_proof_live(&mut self, fid: u32) -> bool {
        if self.pure_factory_info.contains_key(&fid) {
            if self.pure_factory_info_matches(fid) {
                return true;
            }
            // A global or prototype changed after verification: purge cached results for `fid`.
            self.pure_factory_memo.retain(|e| e.fid != fid);
            return false;
        }
        self.verify_pure_closure_factory(fid)
    }

    /// Statically verify that `root_fid` is a strict, pure 1-arg closure factory
    /// over dense primitive/`Str` arrays (Step 29A):
    /// - No mutations of globals, upvalues, object properties, or external arrays
    ///   (only `SetIndex` into freshly allocated single-def local `NewArray`s
    ///   strictly before any `MakeClosure` captures them).
    /// - Every returned/captured closure is strict, uses `Upvals::Vals` (no cells
    ///   or `UpvalSet`), has no `LoadCallee` / `arguments`, never mutates or leaks
    ///   a captured local array, and only invokes captured function values.
    #[cfg(jit_native)]
    pub(crate) fn verify_pure_closure_factory(&mut self, root_fid: u32) -> bool {
        if let Some(entry) = self.pure_factory_info.get(&root_fid) {
            return entry.is_some() && self.pure_factory_info_matches(root_fid);
        }
        let ok = self.compute_pure_closure_factory(root_fid);
        let res = ok.is_some();
        self.pure_factory_info.insert(root_fid, ok);
        res
    }

    #[cfg(jit_native)]
    fn compute_pure_closure_factory(&self, root_fid: u32) -> Option<crate::vm::PureFactoryInfo> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum ArgKind {
            ArrOrPrim,
            PrimOrStr,
            Fn,
        }
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum RegKind {
            Unknown,
            Param(ArgKind),
            Int,
            PrimOrStr,
            LocalArr(u16),
            FnVal,
            GlobalFn(u32),
            ErrorCtor,
        }
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Taint {
            None,
            Arr,
            Fn,
            CallProp,
        }

        if !self.realm_global_objs.is_empty()
            || self.arr_proto == 0
            || self.fn_proto == 0
            || self.obj_proto == 0
            || !self.fn_proto_chain_clean()
        {
            return None;
        }
        let proto_no_digit_keys = |pidx: u32| -> bool {
            if !self.arr_props.is_empty() && self.arr_props.has(pidx) {
                return false;
            }
            let HeapObj::Object(m) = self.heap.get(pidx) else {
                return false;
            };
            !m.slots().any(|s| {
                m.key_at(s)
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_digit())
            })
        };
        if !proto_no_digit_keys(self.arr_proto) || !proto_no_digit_keys(self.obj_proto) {
            return None;
        }
        if let Some(ap_parent) = self.proto_of.get_copied(self.arr_proto) {
            if ap_parent != Value::heap(self.obj_proto) {
                return None;
            }
        }
        let mut deps: Vec<(u32, u64)> = Vec::new();
        let mut record_dep = |gidx: u32, bits: u64| -> bool {
            if let Some(&(_, prev)) = deps.iter().find(|&&(g, _)| g == gidx) {
                return prev == bits;
            }
            if deps.len() >= 16 {
                return false;
            }
            deps.push((gidx, bits));
            true
        };

        let mut fac_queue: Vec<(u32, ArgKind)> = vec![(root_fid, ArgKind::ArrOrPrim)];
        let mut fac_seen: Vec<(u32, ArgKind)> = Vec::new();
        let mut pred_queue: Vec<(u32, u32, u32)> = Vec::new();
        let mut pred_seen: Vec<(u32, u32, u32)> = Vec::new();

        while let Some((fid, arg_kind)) = fac_queue.pop() {
            if fac_seen.contains(&(fid, arg_kind)) {
                continue;
            }
            if fac_seen.len() >= 12
                || fid >= crate::heap::FID_MIRROR_FUNC_MAX
                || !(self.is_main_func(fid) || self.loader_module_func(fid))
            {
                return None;
            }
            fac_seen.push((fid, arg_kind));
            let sf = self.func(fid as usize);
            let code = &sf.code;
            let n = code.len();
            let nregs = sf.reg_count as usize;
            if !sf.is_strict
                || sf.is_generator
                || sf.is_async
                || sf.param_count == 0
                || sf.param_count > 2
                || sf.rest_reg.is_some()
                || sf.arguments_reg.is_some()
                || !sf.eval_sites.is_empty()
                || !sf.upvalues.is_empty()
                || n == 0
                || n > 128
                || nregs < 2
            {
                return None;
            }
            let mut targeted = vec![false; n];
            let mut write_count = vec![0u16; nregs];
            let mut last_set_idx: Vec<Option<usize>> = vec![None; nregs];
            let mut has_only_int_writes = vec![true; nregs];
            let mut ever_written_int = vec![false; nregs];
            let dst_of = |ci: &Instr| -> Option<u16> {
                crate::codegen::writes_reg(ci).or(match *ci {
                    Instr::NewArray { dst, .. }
                    | Instr::MakeClosure { dst, .. }
                    | Instr::MakeArrow { dst, .. }
                    | Instr::New { dst, .. }
                    | Instr::LoadBool { dst, .. }
                    | Instr::LoadNull { dst }
                    | Instr::LoadUndefined { dst }
                    | Instr::LoadGlobalOrUndefined { dst, .. }
                    | Instr::TypeOf { dst, .. }
                    | Instr::TypeOfIs { dst, .. }
                    | Instr::Not { dst, .. }
                    | Instr::UpvalGet { dst, .. } => Some(dst),
                    _ => None,
                })
            };
            for (ip, ci) in code.iter().enumerate() {
                if let Some(t) = crate::codegen::bytecode_control_target(ci) {
                    if (t as usize) < n {
                        targeted[t as usize] = true;
                    }
                }
                if let Some(d) = dst_of(ci) {
                    let du = d as usize;
                    if du < nregs {
                        write_count[du] = write_count[du].saturating_add(1);
                        match *ci {
                            Instr::LoadInt { .. } => ever_written_int[du] = true,
                            Instr::AddInt { a, .. } if a == d => ever_written_int[du] = true,
                            _ => has_only_int_writes[du] = false,
                        }
                    }
                }
                if let Instr::SetIndex { obj, .. } = *ci {
                    if (obj as usize) < nregs {
                        last_set_idx[obj as usize] = Some(ip);
                    }
                }
            }
            if write_count[1] != 0 {
                return None;
            }
            let int_only_reg: Vec<bool> = (0..nregs)
                .map(|r| r != 0 && r != 1 && ever_written_int[r] && has_only_int_writes[r])
                .collect();
            let mut arr_def_once = vec![false; nregs];
            for (ip, ci) in code.iter().enumerate() {
                if ip > 0 && targeted[ip] {
                    break;
                }
                if let Instr::NewArray { dst, argc: 0, .. } = *ci {
                    if (dst as usize) < nregs && write_count[dst as usize] == 1 {
                        arr_def_once[dst as usize] = true;
                    }
                }
                if matches!(
                    ci,
                    Instr::Jump { .. }
                        | Instr::JumpIfFalse { .. }
                        | Instr::JumpIfTrue { .. }
                        | Instr::JumpIfNotLt { .. }
                        | Instr::JumpIfNotLe { .. }
                        | Instr::Return { .. }
                        | Instr::ReturnUndefined
                        | Instr::Throw { .. }
                ) {
                    break;
                }
            }
            let mut sticky = vec![RegKind::Unknown; nregs];
            sticky[1] = RegKind::Param(arg_kind);
            for r in 0..nregs {
                if int_only_reg[r] {
                    sticky[r] = RegKind::Int;
                }
            }
            let mut rk = sticky.clone();
            let mut in_entry = true;
            // Tracks `typeof reg === "string" | "function"` straight-line narrowing
            // right after `TypeOfIs { dst: c, a: reg, code, neg: false }; JumpIfFalse { cond: c, target }`.
            let mut last_typeof: Option<(u16, u16, ArgKind)> = None;
            let mut narrow_until: Option<(usize, u16, ArgKind)> = None;
            let eff_kind = |r: u16, rk: &[RegKind], narrow: Option<(usize, u16, ArgKind)>, ip: usize| -> RegKind {
                if let Some((end, nr, ak)) = narrow {
                    if ip < end && r == nr {
                        return RegKind::Param(ak);
                    }
                }
                rk.get(r as usize).copied().unwrap_or(RegKind::Unknown)
            };

            for (ip, ci) in code.iter().enumerate() {
                if targeted[ip] {
                    if ip > 0 {
                        in_entry = false;
                    }
                    rk.copy_from_slice(&sticky);
                    last_typeof = None;
                    if narrow_until.is_some_and(|(end, _, _)| ip >= end) {
                        narrow_until = None;
                    }
                }
                let prev_typeof = last_typeof.take();
                let set_rk = |d: u16, k: RegKind, rk: &mut [RegKind], sticky: &mut [RegKind]| {
                    let du = d as usize;
                    if du < nregs {
                        rk[du] = k;
                        if in_entry && write_count[du] == 1 {
                            sticky[du] = k;
                        }
                    }
                };
                match *ci {
                    Instr::Move { dst, src } => {
                        let k = eff_kind(src, &rk, narrow_until, ip);
                        set_rk(dst, k, &mut rk, &mut sticky);
                    }
                    Instr::LoadInt { dst, .. } => set_rk(dst, RegKind::Int, &mut rk, &mut sticky),
                    Instr::LoadConst { dst, .. }
                    | Instr::LoadBool { dst, .. }
                    | Instr::LoadNull { dst }
                    | Instr::LoadUndefined { dst }
                    | Instr::TypeOf { dst, .. }
                    | Instr::Not { dst, .. }
                    | Instr::Eq { dst, .. }
                    | Instr::Ne { dst, .. } => {
                        set_rk(dst, RegKind::PrimOrStr, &mut rk, &mut sticky);
                    }
                    Instr::TypeOfIs { dst, a, code: tc, neg } => {
                        set_rk(dst, RegKind::PrimOrStr, &mut rk, &mut sticky);
                        if !neg {
                            match crate::bytecode::TYPEOF_NAMES.get(tc as usize).copied() {
                                Some("string") => last_typeof = Some((dst, a, ArgKind::PrimOrStr)),
                                Some("object") => last_typeof = Some((dst, a, ArgKind::ArrOrPrim)),
                                Some("function") => last_typeof = Some((dst, a, ArgKind::Fn)),
                                _ => {}
                            }
                        }
                    }
                    Instr::Lt { dst, a, b }
                    | Instr::Le { dst, a, b }
                    | Instr::Gt { dst, a, b }
                    | Instr::Ge { dst, a, b } => {
                        let ok = |r: u16| {
                            int_only_reg.get(r as usize).copied().unwrap_or(false)
                                || matches!(
                                    eff_kind(r, &rk, narrow_until, ip),
                                    RegKind::Int | RegKind::PrimOrStr | RegKind::Param(ArgKind::PrimOrStr)
                                )
                        };
                        if !ok(a) || !ok(b) {
                            return None;
                        }
                        set_rk(dst, RegKind::PrimOrStr, &mut rk, &mut sticky);
                    }
                    Instr::AddInt { dst, a, .. } => {
                        let a_int = int_only_reg.get(a as usize).copied().unwrap_or(false)
                            || rk.get(a as usize).copied() == Some(RegKind::Int);
                        if !a_int {
                            return None;
                        }
                        set_rk(dst, RegKind::Int, &mut rk, &mut sticky);
                    }
                    Instr::Add { dst, a, b } => {
                        let is_i = |r: u16| {
                            int_only_reg.get(r as usize).copied().unwrap_or(false)
                                || rk.get(r as usize).copied() == Some(RegKind::Int)
                        };
                        if !is_i(a) || !is_i(b) {
                            return None;
                        }
                        set_rk(dst, RegKind::Int, &mut rk, &mut sticky);
                    }
                    Instr::JumpIfFalse { cond, target } => {
                        in_entry = false;
                        let tu = target as usize;
                        if let Some((cd, ar, ak)) = prev_typeof {
                            if cd == cond && tu > ip + 1 {
                                narrow_until = Some((tu, ar, ak));
                            }
                        }
                    }
                    Instr::Jump { .. } | Instr::JumpIfTrue { .. } => {
                        in_entry = false;
                        narrow_until = None;
                    }
                    Instr::JumpIfNotLt { a, b, .. } | Instr::JumpIfNotLe { a, b, .. } => {
                        let is_i = |r: u16| {
                            int_only_reg.get(r as usize).copied().unwrap_or(false)
                                || rk.get(r as usize).copied() == Some(RegKind::Int)
                        };
                        if !is_i(a) || !is_i(b) {
                            return None;
                        }
                        in_entry = false;
                        narrow_until = None;
                    }
                    Instr::NewArray { dst, argc: 0, .. } => {
                        if !arr_def_once.get(dst as usize).copied().unwrap_or(false) {
                            return None;
                        }
                        set_rk(dst, RegKind::LocalArr(dst), &mut rk, &mut sticky);
                    }
                    Instr::GetProp { dst, obj, name } => {
                        if sf.string_constants.get(name as usize).map(|s| s.as_str()) != Some("length") {
                            return None;
                        }
                        if !matches!(
                            rk.get(obj as usize).copied(),
                            Some(RegKind::Param(ArgKind::ArrOrPrim) | RegKind::LocalArr(_))
                        ) {
                            return None;
                        }
                        set_rk(dst, RegKind::Int, &mut rk, &mut sticky);
                    }
                    Instr::GetIndex { dst, obj, key } => {
                        let key_int = int_only_reg.get(key as usize).copied().unwrap_or(false)
                            || rk.get(key as usize).copied() == Some(RegKind::Int);
                        if !key_int
                            || !matches!(
                                rk.get(obj as usize).copied(),
                                Some(RegKind::Param(ArgKind::ArrOrPrim))
                            )
                        {
                            return None;
                        }
                        // At runtime only dense prim/Str arrays enter the memo cache.
                        set_rk(dst, RegKind::PrimOrStr, &mut rk, &mut sticky);
                    }
                    Instr::SetIndex { obj, key, val } => {
                        let key_int = int_only_reg.get(key as usize).copied().unwrap_or(false)
                            || rk.get(key as usize).copied() == Some(RegKind::Int);
                        if !key_int || !arr_def_once.get(obj as usize).copied().unwrap_or(false) {
                            return None;
                        }
                        match eff_kind(val, &rk, narrow_until, ip) {
                            RegKind::FnVal | RegKind::PrimOrStr | RegKind::Int => {}
                            RegKind::GlobalFn(tf) => pred_queue.push((tf, 0, 0)),
                            _ => return None,
                        }
                    }
                    Instr::LoadGlobal { dst, idx } | Instr::LoadGlobalOrUndefined { dst, idx } => {
                        if !self.global_slot_directly_routable(idx) {
                            return None;
                        }
                        let v = *self.globals.get(idx as usize)?;
                        if v.is_uninitialized() || !record_dep(idx, v.bits()) {
                            return None;
                        }
                        let k = if !v.is_heap() {
                            RegKind::PrimOrStr
                        } else {
                            match *self.heap.get(v.heap_index()) {
                                HeapObj::Str(_) => RegKind::PrimOrStr,
                                HeapObj::Func(tf)
                                    if tf < crate::heap::FID_MIRROR_FUNC_MAX
                                        && (self.is_main_func(tf) || self.loader_module_func(tf)) =>
                                {
                                    RegKind::GlobalFn(tf)
                                }
                                _ => {
                                    // Allow constructor global used solely in `throw new Error(...)`.
                                    let is_err_throw = code.get(ip + 1..=(ip + 4).min(n - 1)).is_some_and(|w| {
                                        w.windows(2).any(|pair| matches!(
                                            pair,
                                            [Instr::New { dst: nd, callee, .. }, Instr::Throw { src }]
                                                if *callee == dst && *src == *nd
                                        ))
                                    });
                                    if is_err_throw {
                                        RegKind::ErrorCtor
                                    } else {
                                        return None;
                                    }
                                }
                            }
                        };
                        set_rk(dst, k, &mut rk, &mut sticky);
                    }
                    Instr::New { dst, callee, .. } => {
                        if rk.get(callee as usize).copied() != Some(RegKind::ErrorCtor)
                            || !matches!(code.get(ip + 1), Some(Instr::Throw { src }) if *src == dst)
                        {
                            return None;
                        }
                        set_rk(dst, RegKind::Unknown, &mut rk, &mut sticky);
                    }
                    Instr::Throw { .. } => {
                        in_entry = false;
                        narrow_until = None;
                    }
                    Instr::Call {
                        dst,
                        callee,
                        arg_base,
                        argc: 1,
                        ..
                    } => {
                        let Some(RegKind::GlobalFn(tf)) = rk.get(callee as usize).copied() else {
                            return None;
                        };
                        let child_ak = match eff_kind(arg_base, &rk, narrow_until, ip) {
                            RegKind::Param(ak) => ak,
                            RegKind::PrimOrStr | RegKind::Int => ArgKind::PrimOrStr,
                            RegKind::FnVal => ArgKind::Fn,
                            RegKind::GlobalFn(gf) => {
                                pred_queue.push((gf, 0, 0));
                                ArgKind::Fn
                            }
                            _ => return None,
                        };
                        fac_queue.push((tf, child_ak));
                        set_rk(dst, RegKind::FnVal, &mut rk, &mut sticky);
                    }
                    Instr::TailCall {
                        callee,
                        arg_base,
                        argc: 1,
                        ..
                    } => {
                        let Some(RegKind::GlobalFn(tf)) = rk.get(callee as usize).copied() else {
                            return None;
                        };
                        let child_ak = match eff_kind(arg_base, &rk, narrow_until, ip) {
                            RegKind::Param(ak) => ak,
                            RegKind::PrimOrStr | RegKind::Int => ArgKind::PrimOrStr,
                            RegKind::FnVal => ArgKind::Fn,
                            RegKind::GlobalFn(gf) => {
                                pred_queue.push((gf, 0, 0));
                                ArgKind::Fn
                            }
                            _ => return None,
                        };
                        fac_queue.push((tf, child_ak));
                        in_entry = false;
                        // Keep `narrow_until` live when followed by the compiler's paired
                        // fallback `Call` right after `TailCall`.
                        if !matches!(code.get(ip + 1), Some(Instr::Call { .. })) {
                            narrow_until = None;
                        }
                    }
                    Instr::MakeClosure { dst, func_id: cfid }
                    | Instr::MakeArrow { dst, func_id: cfid, .. } => {
                        if cfid >= crate::heap::FID_MIRROR_FUNC_MAX
                            || !(self.is_main_func(cfid) || self.loader_module_func(cfid))
                        {
                            return None;
                        }
                        let cf = self.func(cfid as usize);
                        if (!cf.upvalues.is_empty() && !cf.upvalues_are_vals())
                            || cf.upvalues.len() > 32
                        {
                            return None;
                        }
                        let mut arr_mask = 0u32;
                        let mut fn_mask = 0u32;
                        for (u, src) in cf.upvalues.iter().enumerate() {
                            let crate::bytecode::UpvalSource::ParentLocalVal(r) = *src else {
                                return None;
                            };
                            if arr_def_once.get(r as usize).copied().unwrap_or(false) {
                                if let Some(ls) = last_set_idx[r as usize] {
                                    if ls >= ip
                                        || code[ip..].iter().any(|ji| {
                                            crate::codegen::bytecode_control_target(ji)
                                                .is_some_and(|t| (t as usize) <= ls)
                                        })
                                    {
                                        return None;
                                    }
                                }
                                arr_mask |= 1u32 << u;
                            } else {
                                match eff_kind(r, &rk, narrow_until, ip) {
                                    RegKind::FnVal | RegKind::Param(ArgKind::Fn) => {
                                        fn_mask |= 1u32 << u;
                                    }
                                    RegKind::GlobalFn(gf) => {
                                        pred_queue.push((gf, 0, 0));
                                        fn_mask |= 1u32 << u;
                                    }
                                    RegKind::PrimOrStr
                                    | RegKind::Int
                                    | RegKind::Param(ArgKind::PrimOrStr) => {}
                                    _ => return None,
                                }
                            }
                        }
                        pred_queue.push((cfid, arr_mask, fn_mask));
                        set_rk(dst, RegKind::FnVal, &mut rk, &mut sticky);
                    }
                    Instr::Return { src } => {
                        match eff_kind(src, &rk, narrow_until, ip) {
                            RegKind::FnVal => {}
                            RegKind::GlobalFn(tf) => pred_queue.push((tf, 0, 0)),
                            _ => return None,
                        }
                        in_entry = false;
                        narrow_until = None;
                    }
                    Instr::ReturnUndefined => {
                        let unreachable_tail = ip + 1 == n
                            && !targeted[ip]
                            && ip > 0
                            && matches!(
                                code[ip - 1],
                                Instr::Return { .. } | Instr::Throw { .. } | Instr::Jump { .. }
                            );
                        if !unreachable_tail {
                            return None;
                        }
                    }
                    _ => return None,
                }
            }
        }

        // Verify every captured/returned predicate closure is stateless w.r.t.
        // its captured values and never exposes closure/local-array identity.
        while let Some((pfid, arr_mask, fn_mask)) = pred_queue.pop() {
            if pred_seen.contains(&(pfid, arr_mask, fn_mask)) {
                continue;
            }
            if pred_seen.len() >= 16
                || pfid >= crate::heap::FID_MIRROR_FUNC_MAX
                || !(self.is_main_func(pfid) || self.loader_module_func(pfid))
            {
                return None;
            }
            pred_seen.push((pfid, arr_mask, fn_mask));
            let pf = self.func(pfid as usize);
            if !pf.is_strict
                || pf.is_generator
                || pf.is_async
                || pf.arguments_reg.is_some()
                || !pf.eval_sites.is_empty()
                || (!pf.upvalues.is_empty() && !pf.upvalues_are_vals())
                || pf.code.len() > 128
            {
                return None;
            }
            if pf.code.iter().any(|ci| {
                matches!(
                    ci,
                    Instr::LoadCallee { .. }
                        | Instr::UpvalSet { .. }
                        | Instr::MakeCell { .. }
                        | Instr::MakeClosure { .. }
                        | Instr::MakeArrow { .. }
                        | Instr::PushHandler { .. }
                        | Instr::PushFinally { .. }
                )
            }) {
                return None;
            }
            if arr_mask == 0 && fn_mask == 0 {
                continue;
            }
            let nregs = pf.reg_count as usize;
            let mut taint = vec![Taint::None; nregs];
            let join = |slot: &mut Taint, t: Taint, changed: &mut bool| -> bool {
                if t == Taint::None || *slot == t {
                    true
                } else if *slot == Taint::None {
                    *slot = t;
                    *changed = true;
                    true
                } else {
                    false
                }
            };
            let range_clean = |taint: &[Taint], base: u16, argc: u16| -> bool {
                (0..argc).all(|k| {
                    taint
                        .get(base.saturating_add(k) as usize)
                        .copied()
                        .unwrap_or(Taint::None)
                        == Taint::None
                })
            };
            let is_clean = |taint: &[Taint], r: u16| -> bool {
                taint.get(r as usize).copied().unwrap_or(Taint::None) == Taint::None
            };
            let mut changed = true;
            while changed {
                changed = false;
                for ci in &pf.code {
                    match *ci {
                        Instr::UpvalGet { dst, idx } => {
                            let u = idx as u32;
                            let t = if u < 32 && (arr_mask & (1u32 << u)) != 0 {
                                Taint::Arr
                            } else if u < 32 && (fn_mask & (1u32 << u)) != 0 {
                                Taint::Fn
                            } else {
                                Taint::None
                            };
                            if (dst as usize) < nregs && !join(&mut taint[dst as usize], t, &mut changed) {
                                return None;
                            }
                        }
                        Instr::Move { dst, src } => {
                            let t = taint.get(src as usize).copied().unwrap_or(Taint::None);
                            if (dst as usize) < nregs && !join(&mut taint[dst as usize], t, &mut changed) {
                                return None;
                            }
                        }
                        Instr::GetProp { dst, obj, name } => {
                            let ot = taint.get(obj as usize).copied().unwrap_or(Taint::None);
                            let k = pf.string_constants.get(name as usize).map(|s| s.as_str());
                            match ot {
                                Taint::None => {}
                                Taint::Arr if k == Some("length") => {}
                                Taint::Fn if matches!(k, Some("call" | "apply")) => {
                                    if (dst as usize) < nregs
                                        && !join(&mut taint[dst as usize], Taint::CallProp, &mut changed)
                                    {
                                        return None;
                                    }
                                }
                                _ => return None,
                            }
                        }
                        Instr::GetIndex { dst, obj, key } => {
                            if !is_clean(&taint, key) {
                                return None;
                            }
                            match taint.get(obj as usize).copied().unwrap_or(Taint::None) {
                                Taint::None => {}
                                Taint::Arr => {
                                    if (dst as usize) < nregs
                                        && !join(&mut taint[dst as usize], Taint::Fn, &mut changed)
                                    {
                                        return None;
                                    }
                                }
                                _ => return None,
                            }
                        }
                        Instr::Call {
                            callee,
                            arg_base,
                            argc,
                            ..
                        }
                        | Instr::TailCall {
                            callee,
                            arg_base,
                            argc,
                            ..
                        } => {
                            let ct = taint.get(callee as usize).copied().unwrap_or(Taint::None);
                            if !matches!(ct, Taint::None | Taint::Fn)
                                || !range_clean(&taint, arg_base, argc)
                            {
                                return None;
                            }
                        }
                        Instr::CallMethod {
                            obj,
                            name,
                            arg_base,
                            argc,
                            ..
                        } => {
                            let ot = taint.get(obj as usize).copied().unwrap_or(Taint::None);
                            let k = pf.string_constants.get(name as usize).map(|s| s.as_str());
                            let ok_obj = ot == Taint::None
                                || (ot == Taint::Fn && matches!(k, Some("call" | "apply")));
                            if !ok_obj || !range_clean(&taint, arg_base, argc) {
                                return None;
                            }
                        }
                        Instr::CallWithThis {
                            callee,
                            this_v,
                            arg_base,
                            argc,
                            ..
                        } => {
                            let ct = taint.get(callee as usize).copied().unwrap_or(Taint::None);
                            let tt = taint.get(this_v as usize).copied().unwrap_or(Taint::None);
                            let ok_pair = (ct == Taint::None && tt == Taint::None)
                                || (ct == Taint::CallProp && tt == Taint::Fn)
                                || (ct == Taint::Fn && tt == Taint::None);
                            if !ok_pair || !range_clean(&taint, arg_base, argc) {
                                return None;
                            }
                        }
                        Instr::LoadInt { .. }
                        | Instr::LoadConst { .. }
                        | Instr::LoadBool { .. }
                        | Instr::LoadNull { .. }
                        | Instr::LoadUndefined { .. }
                        | Instr::LoadGlobal { .. }
                        | Instr::LoadGlobalOrUndefined { .. }
                        | Instr::Jump { .. }
                        | Instr::ReturnUndefined => {}
                        Instr::JumpIfFalse { cond, .. } | Instr::JumpIfTrue { cond, .. } => {
                            if !is_clean(&taint, cond) {
                                return None;
                            }
                        }
                        Instr::Return { src } | Instr::Throw { src } => {
                            if !is_clean(&taint, src) {
                                return None;
                            }
                        }
                        Instr::AddInt { a, .. }
                        | Instr::Not { a, .. }
                        | Instr::TypeOf { a, .. }
                        | Instr::TypeOfIs { a, .. } => {
                            if !is_clean(&taint, a) {
                                return None;
                            }
                        }
                        Instr::Eq { a, b, .. }
                        | Instr::Ne { a, b, .. }
                        | Instr::LooseEq { a, b, .. }
                        | Instr::LooseNe { a, b, .. }
                        | Instr::Lt { a, b, .. }
                        | Instr::Le { a, b, .. }
                        | Instr::Gt { a, b, .. }
                        | Instr::Ge { a, b, .. }
                        | Instr::JumpIfNotLt { a, b, .. }
                        | Instr::JumpIfNotLe { a, b, .. }
                        | Instr::Add { a, b, .. } => {
                            if !is_clean(&taint, a) || !is_clean(&taint, b) {
                                return None;
                            }
                        }
                        Instr::HasProp { key, obj, .. } => {
                            if !is_clean(&taint, key) || !is_clean(&taint, obj) {
                                return None;
                            }
                        }
                        Instr::GlobalFn {
                            callee,
                            arg_base,
                            argc,
                            ..
                        } => {
                            if !is_clean(&taint, callee) || !range_clean(&taint, arg_base, argc) {
                                return None;
                            }
                        }
                        _ => return None,
                    }
                }
            }
        }

        Some(crate::vm::PureFactoryInfo {
            deps: deps.into_boxed_slice(),
            route_epoch: self.global_route_epoch,
            arr_proto_ver: self.heap.version_of(self.arr_proto),
            obj_proto_ver: self.heap.version_of(self.obj_proto),
        })
    }

    #[cfg(jit_native)]
    pub(crate) fn build_callable_make_plan(
        &mut self,
        func_id: u32,
    ) -> crate::codegen::CallableMakePlan {
        // A Python program's own bodies take none of these plans (see
        // `Vm::py_plans_skipped`).
        if self.py_plans_skipped(func_id) {
            return Default::default();
        }
        let mut out = crate::codegen::CallableMakePlan::default();
        let func_count = self.main_func_count.saturating_add(self.eval_funcs.len());
        if func_id as usize >= func_count || !self.jit_func_eligible(func_id) {
            return out;
        }
        let plain_mf_ok =
            crate::heap::thin_alloc_enabled() && crate::codegen::makefunc_plain_enabled();
        let ready_clo_ok = crate::heap::ready_objects_enabled()
            && crate::heap::closure_layout().is_some();
        let caller_reg_count = self.func(func_id as usize).reg_count;
        let caller_upval_len = self.func(func_id as usize).upvalues.len();
        // Collect candidate sites first so we can call `&mut self`
        // `func_needs_private_brands` without borrowing `self.funcs`.
        let mut candidates: Vec<(usize, u32, Option<u16>)> = Vec::new();
        let mut plain: Vec<(usize, u32)> = Vec::new();
        for (ip, instr) in self.func(func_id as usize).code.iter().enumerate() {
            match *instr {
                Instr::MakeFunc { func_id: child, .. } if plain_mf_ok => {
                    if (child as usize) < func_count && self.jit_func_eligible(child) {
                        let cp = self.func(child as usize);
                        if !cp.lexical_this && cp.upvalues.is_empty() {
                            plain.push((ip, child));
                        }
                    }
                }
                Instr::MakeClosure { func_id: child, .. } if ready_clo_ok => {
                    if (child as usize) < func_count {
                        candidates.push((ip, child, None));
                    }
                }
                Instr::MakeArrow {
                    func_id: child,
                    this_reg,
                    ..
                } if ready_clo_ok => {
                    if (child as usize) < func_count && this_reg < caller_reg_count {
                        candidates.push((ip, child, Some(this_reg)));
                    }
                }
                _ => {}
            }
        }
        // A child that may use a private name takes its class's brands from the
        // function making it, which only the full helper copies.
        for (ip, child) in plain {
            if !self.func_needs_private_brands(child) {
                out.plain_makefunc.insert(ip, child);
            }
        }
        let parent_is_vals = self.func(func_id as usize).upvalues_are_vals();
        for (ip, child, this_reg) in candidates {
            let (upvals_ok, is_vals) = {
                let cp = self.func(child as usize);
                let is_vals = cp.upvalues_are_vals();
                let ok = if is_vals {
                    cp.upvalues.len() <= crate::heap::INLINE_VAL_UPVALS_CAP
                        && cp.upvalues.iter().all(|src| match *src {
                            crate::bytecode::UpvalSource::ParentLocalVal(r) => r < caller_reg_count,
                            crate::bytecode::UpvalSource::ParentUpvalVal(u) => {
                                parent_is_vals && (u as usize) < caller_upval_len
                            }
                            _ => false,
                        })
                } else {
                    let max_cells = if crate::heap::inline_upvals_wide_enabled() {
                        crate::heap::READY_CLOSURE_UPVALS
                    } else {
                        3
                    };
                    cp.upvalues.len() <= max_cells
                        && cp.upvalues.iter().all(|src| match *src {
                            crate::bytecode::UpvalSource::ParentLocal(r) => r < caller_reg_count,
                            crate::bytecode::UpvalSource::ParentUpval(u) => {
                                !parent_is_vals && (u as usize) < caller_upval_len
                            }
                            _ => false,
                        })
                };
                (ok, is_vals)
            };
            if !upvals_ok {
                continue;
            }
            if self.func_needs_private_brands(child) {
                continue;
            }
            if this_reg.is_some() && self.func_needs_new_target(child) {
                continue;
            }
            let upvalues = self.func(child as usize).upvalues.clone();
            out.plain_closures.insert(
                ip,
                crate::codegen::PlainClosurePlan {
                    child,
                    this_reg,
                    parent_upval_count: caller_upval_len as u16,
                    is_vals,
                    upvalues,
                },
            );
        }
        out
    }

    /// Tier C cross-call plan (B83): the `Call` ips worth emitting the native
    /// cross-call attempt at. The emitted attempt is CORRECT at any Call site
    /// (the helper re-resolves the live callee Value every call and deopts for
    /// anything but a Tier-C-compiled plain function); the plan exists only to
    /// avoid planting a useless extra helper round trip at sites whose live IC
    /// says the callee is a native/bound/exotic (or is still unfilled). Off
    /// switch: `ZIPP_NO_CROSSCALL=1` (empty plan ⇒ byte-identical Tier C code).
    /// B205: recognize `Math.random() * k | 0` windows whose live `random`
    /// binding is a seeded global-xorshift override (the exact 24-op shape:
    /// three `g ^= g SHIFT c` steps then `(g >>> 0) / 4294967296`), and bake
    /// the fully-inline fused plan. Everything baked is revalidated by the
    /// emitted guards; a decline here just keeps the ordinary ops.
    #[cfg(jit_native)]
    pub(crate) fn build_random_fuse_plan(
        &mut self,
        func_id: u32,
        exemplar_base: Option<usize>,
    ) -> rustc_hash::FxHashMap<usize, crate::codegen::RandomScaleFusePlan> {
        // A Python program's own bodies take none of these plans (see
        // `Vm::py_plans_skipped`).
        if self.py_plans_skipped(func_id) {
            return Default::default();
        }
        let mut out = rustc_hash::FxHashMap::default();
        if !crate::codegen::random_fuse_enabled() || self.global_route_epoch != 0 {
            return out;
        }
        #[cfg(feature = "instrument")]
        if self.instr_rec.is_some() {
            return out;
        }
        let caller = self.func(func_id as usize);
        let n = caller.code.len();
        let mut ip = 0usize;
        while ip + 6 <= n {
            let window = &caller.code[ip..ip + 6];
            let (math_slot, dst_math, dst_random, name, dst_k, k, dst_prod, dst_zero, dst_res) =
                match (
                    &window[0], &window[1], &window[2], &window[3], &window[4], &window[5],
                ) {
                    (
                        Instr::LoadGlobal { dst: dm, idx: ms },
                        Instr::CallMethod {
                            dst: dr,
                            obj,
                            name,
                            argc: 0,
                            ..
                        },
                        Instr::LoadInt { dst: dk, val: k },
                        Instr::Mul { dst: dp, a, b },
                        Instr::LoadInt { dst: dz, val: 0 },
                        Instr::Bitwise {
                            dst: dres,
                            a: oa,
                            b: ob,
                            op: crate::bytecode::BitwiseOp::Or,
                        },
                    ) if obj == dm
                        && ((*a == *dr && *b == *dk) || (*b == *dr && *a == *dk))
                        && ((*oa == *dp && *ob == *dz) || (*ob == *dp && *oa == *dz))
                        && (2..=65536).contains(k) =>
                    {
                        (*ms, *dm, *dr, *name, *dk, *k, *dp, *dz, *dres)
                    }
                    _ => {
                        ip += 1;
                        continue;
                    }
                };
            if caller
                .string_constants
                .get(name as usize)
                .map(|s| s.as_str())
                != Some("random")
                || !self.global_slot_directly_routable(math_slot)
            {
                ip += 1;
                continue;
            }
            let mv = self.globals[math_slot as usize];
            if !mv.is_heap() || !self.ic_obj_ok(mv.heap_index()) {
                ip += 1;
                continue;
            }
            let math_idx = mv.heap_index();
            let crate::heap::HeapObj::Object(map) = self.heap.get(math_idx) else {
                ip += 1;
                continue;
            };
            if map.shape() == crate::shape::DICT {
                ip += 1;
                continue;
            }
            let Some(slot) = map.pos("random") else {
                ip += 1;
                continue;
            };
            if map.attr_at(slot).accessor {
                ip += 1;
                continue;
            }
            let rv = map.val_at(slot);
            if !rv.is_heap() {
                ip += 1;
                continue;
            }
            let fid = match self.heap.get(rv.heap_index()) {
                crate::heap::HeapObj::Func(id) => *id,
                crate::heap::HeapObj::Closure { func, upvalues, .. } if upvalues.is_empty() => {
                    *func
                }
                _ => {
                    ip += 1;
                    continue;
                }
            };
            if (fid as usize)
                >= self
                    .main_func_count
                    .checked_add(self.eval_funcs.len())
                    .unwrap_or(usize::MAX)
            {
                ip += 1;
                continue;
            }
            let callee = self.func(fid as usize);
            let Some((state_slot, shifts)) = recognize_seeded_xorshift(callee) else {
                ip += 1;
                continue;
            };
            if !self.global_store_slot_directly_routable(state_slot)
                || !self.global_slot_directly_routable(state_slot)
            {
                ip += 1;
                continue;
            }
            // Settle the Math mirror NOW (a 4th settle event beside
            // alloc/replace/miss-repair: the map is read at this same
            // moment, so the refresh captures the settled state) so the
            // emitted shape guard can ever match.
            let sh = map.shape();
            self.heap.refresh_mirror(math_idx);
            out.insert(
                ip,
                crate::codegen::RandomScaleFusePlan {
                    math_slot,
                    math_bits: mv.bits(),
                    math_shape: sh,
                    math_ver: self.heap.version_of(math_idx),
                    random_ver: self.heap.version_of(rv.heap_index()),
                    random_slot: slot as u32,
                    random_bits: rv.bits(),
                    state_slot,
                    shifts,
                    k,
                    dst_math,
                    dst_random,
                    dst_k,
                    dst_prod,
                    dst_zero,
                    dst_res,
                    upval_alph: None,
                },
            );
            if crate::jitlog_enabled() {
                eprintln!(
                    "[fuse] fn{func_id}@{ip} RANDOM*{k}|0 fused (state g{state_slot}, callee fn{fid})"
                );
            }
            ip += 6;
        }
        // -- stage 2: the dynamic-length window over a CAPTURED alphabet --
        //   UpvalGet A(alph) . LoadGlobal Math . CallMethod random(0) .
        //   UpvalGet B(alph) . GetProp length . Mul . LoadInt 0 . Or
        // The alphabet is resolved from the LIVE exemplar frame (the B193
        // pattern) and identity-guarded per call through the cell mirror;
        // its immutable string length becomes the baked k.
        let Some(base) = exemplar_base else {
            return out;
        };
        let mut ip = 0usize;
        while ip + 8 <= n {
            let w = &caller.code[ip..ip + 8];
            let parsed = match (&w[0], &w[1], &w[2], &w[3], &w[4], &w[5], &w[6], &w[7]) {
                (
                    Instr::UpvalGet { dst: da, idx: ua },
                    Instr::LoadGlobal { dst: dm, idx: ms },
                    Instr::CallMethod {
                        dst: dr,
                        obj,
                        name,
                        argc: 0,
                        ..
                    },
                    Instr::UpvalGet { dst: db, idx: ub },
                    Instr::GetProp {
                        dst: dl,
                        obj: lo,
                        name: ln,
                    },
                    Instr::Mul { dst: dp, a, b },
                    Instr::LoadInt { dst: dz, val: 0 },
                    Instr::Bitwise {
                        dst: dres,
                        a: oa,
                        b: ob,
                        op: crate::bytecode::BitwiseOp::Or,
                    },
                ) if obj == dm
                    && ub == ua
                    && lo == db
                    && ((*a == *dr && *b == *dl) || (*b == *dr && *a == *dl))
                    && ((*oa == *dp && *ob == *dz) || (*ob == *dp && *oa == *dz)) =>
                {
                    Some((
                        *ua, *da, *ms, *dm, *dr, *name, *db, *dl, *ln, *dp, *dz, *dres,
                    ))
                }
                _ => None,
            };
            let Some((ua, _da, math_slot, dst_math, dst_random, name, db, dl, ln, dp, dz, dres)) =
                parsed
            else {
                ip += 1;
                continue;
            };
            if out.contains_key(&ip) {
                ip += 1;
                continue;
            }
            if caller
                .string_constants
                .get(name as usize)
                .map(|s| s.as_str())
                != Some("random")
                || caller.string_constants.get(ln as usize).map(|s| s.as_str()) != Some("length")
                || !self.global_slot_directly_routable(math_slot)
            {
                ip += 1;
                continue;
            }
            let mv = self.globals[math_slot as usize];
            if !mv.is_heap() || !self.ic_obj_ok(mv.heap_index()) {
                ip += 1;
                continue;
            }
            let math_idx = mv.heap_index();
            let crate::heap::HeapObj::Object(map) = self.heap.get(math_idx) else {
                ip += 1;
                continue;
            };
            if map.shape() == crate::shape::DICT {
                ip += 1;
                continue;
            }
            let Some(slot) = map.pos("random") else {
                ip += 1;
                continue;
            };
            if map.attr_at(slot).accessor {
                ip += 1;
                continue;
            }
            let rv = map.val_at(slot);
            if !rv.is_heap() {
                ip += 1;
                continue;
            }
            let fid = match self.heap.get(rv.heap_index()) {
                crate::heap::HeapObj::Func(id) => *id,
                crate::heap::HeapObj::Closure { func, upvalues, .. } if upvalues.is_empty() => {
                    *func
                }
                _ => {
                    ip += 1;
                    continue;
                }
            };
            if (fid as usize)
                >= self
                    .main_func_count
                    .checked_add(self.eval_funcs.len())
                    .unwrap_or(usize::MAX)
            {
                ip += 1;
                continue;
            }
            let Some((state_slot, shifts)) = recognize_seeded_xorshift(self.func(fid as usize))
            else {
                ip += 1;
                continue;
            };
            if !self.global_store_slot_directly_routable(state_slot)
                || !self.global_slot_directly_routable(state_slot)
            {
                ip += 1;
                continue;
            }
            // The live exemplar's captured alphabet: an immutable flat Str
            // whose length becomes the baked k.
            let Some(frame) = self.frames.last() else {
                return out;
            };
            let closure = frame.closure;
            let _ = base;
            let Some((_, Some(upvals))) = self.heap.as_callable(closure) else {
                ip += 1;
                continue;
            };
            let av = match upvals {
                crate::heap::Upvals::Vals { len, vals } => {
                    if (ua as usize) >= *len as usize {
                        ip += 1;
                        continue;
                    }
                    vals[ua as usize]
                }
                _ => {
                    let Some(&cell) = upvals.as_cells().and_then(|s| s.get(ua as usize)) else {
                        ip += 1;
                        continue;
                    };
                    self.heap.cell_get(cell)
                }
            };
            if !av.is_heap() {
                ip += 1;
                continue;
            }
            let k = match self.heap.get(av.heap_index()) {
                crate::heap::HeapObj::Str(js) => js.units() as i64,
                _ => {
                    ip += 1;
                    continue;
                }
            };
            if !(2..=65536).contains(&k) {
                ip += 1;
                continue;
            }
            let sh = map.shape();
            self.heap.refresh_mirror(math_idx);
            out.insert(
                ip + 1,
                crate::codegen::RandomScaleFusePlan {
                    math_slot,
                    math_bits: mv.bits(),
                    math_shape: sh,
                    math_ver: self.heap.version_of(math_idx),
                    random_ver: self.heap.version_of(rv.heap_index()),
                    random_slot: slot as u32,
                    random_bits: rv.bits(),
                    state_slot,
                    shifts,
                    k: k as i32,
                    dst_math,
                    dst_random,
                    dst_k: dl,
                    dst_prod: dp,
                    dst_zero: dz,
                    dst_res: dres,
                    upval_alph: Some(crate::codegen::UpvalAlphabet {
                        upval_idx: ua,
                        alph_bits: av.bits(),
                        alph_ver: self.heap.version_of(av.heap_index()),
                        dst_alph_b: db,
                    }),
                },
            );
            if crate::jitlog_enabled() {
                eprintln!(
                    "[fuse] fn{func_id}@{} RANDOM*len({k})|0 fused (upval alphabet, state g{state_slot}, callee fn{fid})",
                    ip + 1
                );
            }
            ip += 8;
        }
        out
    }

    /// Build one emitted plain-call arm using the complete incumbent CROSS3
    /// admission proof. Different-fid sites call this once per distinct IC
    /// witness so no representative can accidentally license a weaker arm.
    #[cfg(jit_native)]
    fn build_cross3_call_arm(
        &self,
        caller_fid: u32,
        call_ip: usize,
        fid: u32,
        argc: u16,
        whole_body: bool,
        // A plain `Call`, whose sloppy callee's `this` is the global object.
        // A method call's receiver would need boxing for a sloppy callee, so
        // its lanes keep to strict and arrow callees.
        sloppy_ok: bool,
        pending: &mut Vec<u32>,
        baked: &mut Vec<(u32, u32)>,
    ) -> Option<crate::codegen::SameProtoCross3Plan> {
        if !cross3_finish_fid_fits(fid) {
            return None;
        }
        if (fid as usize)
            >= self
                .main_func_count
                .checked_add(self.eval_funcs.len())
                .unwrap_or(usize::MAX)
        {
            return None;
        }
        let callee = self.func(fid as usize);
        if matches!(callee.code.first(), Some(Instr::LazyCompile)) {
            pending.push(fid);
            return None;
        }
        if callee.is_generator
            || callee.is_async
            || callee.rest_reg.is_some()
            || callee.arguments_reg.is_some()
            || self.jit.needs_live_frame(callee)
            || (crate::codegen::handler_callee_skip_enabled()
                && crate::codegen::proto_has_handler_ops(callee)
                && !(self.jit.cross_lazy_ff(fid)
                    || (whole_body && crate::codegen::lazy_frame_free(callee))))
            || callee.param_count > 8
            || argc > 8
        {
            return None;
        }
        // A sloppy function's `this` at a plain call is its realm's global
        // object (OrdinaryCallBindThis), bound as a constant: the lane runs
        // only while no second realm exists. At a method call (`!sloppy_ok`),
        // a sloppy callee still takes the lane when the emitted guard proves
        // the receiver is a shaped `HeapObj::Object` (`sloppy_obj_this`), which
        // passes verbatim without `ToObject` boxing.
        let (sloppy_this, sloppy_obj_this) = if callee.lexical_this || callee.is_strict {
            (None, false)
        } else if sloppy_ok && crate::codegen::cross3_sloppy_enabled() {
            (
                Some(if self.global_this == 0 {
                    Value::UNDEFINED.bits()
                } else {
                    Value::heap(self.global_this).bits()
                }),
                false,
            )
        } else if !sloppy_ok && crate::codegen::cross3_sloppy_enabled() {
            (None, true)
        } else {
            return None;
        };
        let reg_count = callee.reg_count.max(1);
        let (cached_small_mask, callee_wide_mask) = self.jit.cached_cross_uninit(fid, callee);
        let self_wide_mask = if fid == caller_fid { callee_wide_mask } else { None };
        let self_arm = fid == caller_fid
            && whole_body
            && crate::codegen::cross3_self_enabled()
            && (reg_count <= 64 || self_wide_mask.is_some())
            && crate::codegen::markdown_inline_plan(callee).is_none()
            && (crate::codegen::cross3_self_global_enabled() || callee.name_global.is_none_or(|own| {
                !callee
                    .code
                    .iter()
                    .any(|i| matches!(i, Instr::LoadGlobal { idx, .. } if *idx == own))
            }));
        // Speculative CROSS3 arm for a not-yet-compiled non-self callee: the
        // emitted lane reads `cross_table[fid].entry` dynamically per call and
        // falls through to the helper while null, then activates automatically
        // the instant `fid` compiles without evicting or recompiling callers.
        let spec_arm = fid != caller_fid
            && self.jit_func_eligible(fid)
            && self.jit.fn_state(fid) != crate::codegen::FN_DEAD
            && (reg_count <= 64 || callee_wide_mask.is_some())
            && crate::codegen::markdown_inline_plan(callee).is_none()
            && !(callee.reg_count == 43 && callee.code.len() == 64);
        let parked = self.jit.cross_parked_mask(fid);
        let mut self_wide: Option<[u64; 2]> = None;
        let (uninit_mask, json_walk, markdown_inline, mask_gen) = match self.jit.cross_entry_lane(fid)
        {
            Some((_entry, mask, json, markdown)) => {
                (mask, json, markdown, self.jit.cross_mask_gen(fid))
            }
            None if self_arm && self_wide_mask.is_some() => {
                // The install records the inline mask as MAX (a wide body's
                // always is) and, with no live entry before it, does not bump
                // for the wide words: the generation it leaves is this one.
                self_wide = self_wide_mask;
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[cross] fn{caller_fid}@{call_ip} CROSS3 wide self arm (regs={reg_count}, mask={:#x}:{:#x})",
                        self_wide_mask.unwrap_or([0, 0])[1],
                        self_wide_mask.unwrap_or([0, 0])[0]
                    );
                }
                (0, None, None, self.jit.cross_mask_gen_after_set(fid, u64::MAX))
            }
            None if self_arm => {
                let mask = cached_small_mask;
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[cross] fn{caller_fid}@{call_ip} CROSS3 self arm against the entry this compile installs (mask={mask:#x})"
                    );
                }
                (mask, None, None, self.jit.cross_mask_gen_after_set(fid, mask))
            }
            // Evicted for its own retry: its entry returns at its recompile,
            // and the null entry routes to the helper until then.
            None if parked.is_some() => {
                (parked.unwrap_or(u64::MAX), None, None, self.jit.cross_mask_gen(fid))
            }
            None if spec_arm && callee_wide_mask.is_some() => {
                self_wide = callee_wide_mask;
                (0, None, None, self.jit.cross_mask_gen_after_set(fid, u64::MAX))
            }
            None if spec_arm => {
                let mask = cached_small_mask;
                if mask == u64::MAX {
                    pending.push(fid);
                    return None;
                }
                (mask, None, None, self.jit.cross_mask_gen_after_set(fid, mask))
            }
            None => {
                if crate::jitlog_enabled() {
                    eprintln!(
                        "[cross] fn{caller_fid}@{call_ip} CROSS3 decline: no entry yet for callee fn{fid} (regs={}, params={}, argc={argc})",
                        callee.reg_count, callee.param_count
                    );
                }
                pending.push(fid);
                return None;
            }
        };
        // B228+: a wide callee (> 64 registers) always reports the inline mask
        // as MAX. Whenever its wide mask has no marked bits past register 127
        // (including an all-zero wide mask for any window size), the 2-word
        // inline mask `[w0, w1]` describes the exact fill set.
        let wide_mask = if let Some(wm) = self_wide {
            Some(wm)
        } else if uninit_mask == u64::MAX && crate::codegen::cross3_wide_enabled() {
            self.jit.cross_wide_uninit_mask(fid).and_then(|m| {
                if m.len() == (reg_count as usize).div_ceil(64)
                    && m.iter().skip(2).all(|&w| w == 0)
                {
                    Some([m.first().copied().unwrap_or(0), m.get(1).copied().unwrap_or(0)])
                } else {
                    None
                }
            })
        } else {
            None
        };
        let uninit_mask_words = if let Some(wm) = wide_mask {
            wm
        } else {
            [uninit_mask, 0]
        };
        if json_walk.is_some()
            || markdown_inline.is_some()
            || (wide_mask.is_none() && (uninit_mask == u64::MAX || reg_count > 64))
        {
            if crate::jitlog_enabled() {
                eprintln!(
                    "[cross] fn{caller_fid}@{call_ip} CROSS3 decline: plans={} mask_max={} regs={}",
                    json_walk.is_some() || markdown_inline.is_some(),
                    wide_mask.is_none() && uninit_mask == u64::MAX,
                    reg_count
                );
            }
            return None;
        }
        baked.push((fid, mask_gen));
        Some(crate::codegen::SameProtoCross3Plan {
            fid,
            callee_regs: reg_count,
            argc,
            param_count: callee.param_count,
            arrow_this: callee.lexical_this,
            sloppy_this,
            sloppy_obj_this,
            mask_gen,
            uninit_mask: uninit_mask_words,
            act_free: crate::codegen::cross3_act_free_enabled() && crate::codegen::activation_free(callee),
        })
    }

    /// B270: the callee a `Call` site resolves to when its IC is empty, read
    /// from the callee register's nearest preceding definition in the live
    /// exemplar frame: an `UpvalGet` names a cell of the running closure, a
    /// `LoadGlobal` a global slot. Anything else, an unfilled cell, a frame
    /// that is not the one being compiled, or a value that is not a plain user
    /// function yields `None`. A compile-time hint only — no IC fill, no side
    /// effect — so an unsound choice of writer costs a guard miss, never
    /// correctness.
    ///
    /// `writer` is the definition `call_callee_writers` found for the site.
    #[cfg(jit_native)]
    fn cross_callee_from_definition(
        &self,
        func_id: u32,
        ip: usize,
        writer: Option<usize>,
        exemplar_base: Option<usize>,
    ) -> Option<(u64, u32, u32, u32)> {
        let code = &self.func(func_id as usize).code;
        let writer = writer?;
        let value = match code[writer] {
            Instr::UpvalGet { idx, .. } => {
                let frame = self.frames.last()?;
                if frame.func != func_id
                    || Some(frame.base) != exemplar_base
                    || frame.closure == NO_CLOSURE
                {
                    return None;
                }
                match self.heap.get(frame.closure) {
                    crate::heap::HeapObj::Closure {
                        upvalues: crate::heap::Upvals::Vals { len, vals },
                        ..
                    } => {
                        let i = idx as usize;
                        if i >= *len as usize {
                            return None;
                        }
                        vals[i]
                    }
                    crate::heap::HeapObj::Closure { upvalues, .. } => {
                        let cell = *upvalues.as_cells()?.get(idx as usize)?;
                        self.heap.cell_get(cell)
                    }
                    _ => return None,
                }
            }
            Instr::LoadGlobal { idx, .. } => *self.globals.get(idx as usize)?,
            _ => return None,
        };
        if !value.is_heap() {
            return None;
        }
        let (fid, closure) = self.ic_plain_fn(value)?;
        if crate::jitlog_enabled() {
            eprintln!(
                "[cross] fn{func_id}@{ip} callee resolved from its definition: fn{fid} (IC empty)"
            );
        }
        Some((
            value.bits(),
            self.heap.version_of(value.heap_index()),
            fid,
            closure,
        ))
    }

    #[cfg(jit_native)]
    /// `whole_body`: the plan is for a whole-function (Tier C) compile, the
    /// one that installs the function's own cross entry. Only such a compile
    /// may bake a CROSS3 arm against itself (B270): a loop region's compile
    /// installs no entry, and a region that called its own function through
    /// that lane crashed once the function's body was later compiled (a
    /// recursive arrow concatenating arrays in a loop, `ZIPP_NO_CROSS3_SELF=1`
    /// avoided it). A region's self call keeps the helper.
    pub(crate) fn build_cross_call_plan(
        &self,
        func_id: u32,
        exemplar_base: Option<usize>,
        whole_body: bool,
    ) -> (crate::codegen::CrossCallPlan, Vec<u32>, Vec<(u32, u32)>) {
        self.build_cross_call_plan_inner(func_id, exemplar_base, whole_body, false)
    }

    #[cfg(jit_native)]
    pub(crate) fn build_nested_cross_call_plan(&self, func_id: u32) -> crate::codegen::CrossCallPlan {
        self.build_cross_call_plan_inner(func_id, None, false, true).0
    }

    #[cfg(jit_native)]
    fn build_cross_call_plan_inner(
        &self,
        func_id: u32,
        exemplar_base: Option<usize>,
        whole_body: bool,
        nested: bool,
    ) -> (crate::codegen::CrossCallPlan, Vec<u32>, Vec<(u32, u32)>) {
        // A Python program's own bodies take none of these plans (see
        // `Vm::py_plans_skipped`).
        if self.py_plans_skipped(func_id) {
            return Default::default();
        }
        let mut plan = crate::codegen::CrossCallPlan::default();
        // B199: callee fids whose entry was missing at plan time.
        let mut pending: Vec<u32> = Vec::new();
        // B229: `(callee_fid, expected_mask_gen)` lanes baked by this plan.
        let mut baked: Vec<(u32, u32)> = Vec::new();
        if !crosscall_enabled() {
            return (plan, pending, baked);
        }
        let caller = self.func(func_id as usize);
        let mut writers = None;
        for (ip, instr) in caller.code.iter().enumerate() {
            let Instr::Call { argc, .. } = *instr else {
                continue;
            };
            // A filled plain-user-function way is the signal; the helper's own
            // live resolution is what correctness rests on. The first bounded
            // polymorphic extension accepts multiple identities sharing one
            // FuncProto (the rotating-closure shape). The second accepts a
            // fully-filled plain-function set containing different FuncProto
            // ids. Its fixed-size witnesses can now seed one independently
            // guarded CROSS3 arm per eligible fid; the generic helper remains
            // the final live-resolution miss path.
            let (live, same_proto, poly_fids) = if let Some(live) = self.ic_call_mono(func_id, ip) {
                (Some(live), false, None)
            } else {
                let same = crate::codegen::poly_crosscall_enabled()
                    .then(|| self.ic_call_same_proto(func_id, ip))
                    .flatten();
                if same.is_some() {
                    (same, true, None)
                } else {
                    #[cfg(feature = "instrument")]
                    let unmetered = self.instr_rec.is_none();
                    #[cfg(not(feature = "instrument"))]
                    let unmetered = true;
                    let mixed = (unmetered && poly_fid_crosscall_enabled())
                        .then(|| self.ic_call_poly_fids(func_id, ip))
                        .flatten();
                    let live = mixed.as_ref().and_then(|ways| ways.first().copied());
                    (live, false, mixed)
                }
            };
            let poly_fid = poly_fids.is_some();
            // B270: a site whose IC is still EMPTY at compile time used to get
            // no cross plan at all, so every call it ever made took the framed
            // interpreter route. The classic case is the second recursive
            // call of a function that compiles during its first descent (the
            // descent only ever executes the first). Resolve the callee from
            // the register's definition instead — a captured cell or a global
            // slot read in the live exemplar frame. The plan only needs a fid
            // to bake against; every lane it produces revalidates the live
            // callee per call and falls through to the helper on a mismatch.
            let live = live.or_else(|| {
                if !crate::codegen::cross_def_callee_enabled() {
                    return None;
                }
                let writer = writers
                    .get_or_insert_with(|| call_callee_writers(&caller.code))
                    .get(&ip)
                    .copied();
                self.cross_callee_from_definition(func_id, ip, writer, exemplar_base)
            });
            let Some((_bits, _ver, fid, _closure)) = live else {
                continue;
            };
            if (fid as usize)
                >= self
                    .main_func_count
                    .checked_add(self.eval_funcs.len())
                    .unwrap_or(usize::MAX)
            {
                continue;
            }
            let callee = self.func(fid as usize);
            if callee.is_generator
                || callee.is_async
                // A rest body's generic cross call builds its array
                // (`jit_cross_call_impl`); the same-prototype arrow lane
                // below and the CROSS3 arms do not, and exclude it.
                || (callee.rest_reg.is_some()
                    && !crate::codegen::tierc_rest_enabled())
                || callee.arguments_reg.is_some()
            || self.jit.needs_live_frame(callee)
                // B213: handler-op bodies never received a cross entry, so a
                // specialized attempt would decline on every call and the
                // pend below would never resolve — take the framed path.
                // B272: they now receive a FRAME-BACKED entry the generic
                // helper enters, so the site is planned (the CROSS3 arm
                // builder still excludes them — emitted lanes are frame-free).
                || (!crate::codegen::cross_framed_entry_enabled()
                    && crate::codegen::handler_callee_skip_enabled()
                    && crate::codegen::proto_has_handler_ops(callee))
            {
                continue; // could never hold a cross entry / needs setup_call
            }
            let same_proto2 = (same_proto
                && crate::codegen::same_proto_cross2_enabled()
                && argc == 2
                && callee.lexical_this
                && callee.param_count == 2
                && callee.rest_reg.is_none())
                .then_some(crate::codegen::SameProtoCross2Plan {
                    fid,
                    callee_regs: callee.reg_count.max(1),
                });
            if same_proto2.is_some() && crate::jitlog_enabled() {
                eprintln!(
                    "[cross] fn{func_id}@{ip} SAME-PROTO-ARROW2 fn{fid} callee_regs={}",
                    callee.reg_count.max(1)
                );
            }
            if poly_fid && crate::jitlog_enabled() {
                eprintln!("[cross] fn{func_id}@{ip} POLY-FID generic live-resolution");
            }
            // B189b: the fully-emitted lane. Admitted only for the exactly
            // guardable shape — same-proto site, argc == params, arrow or
            // strict-plain `this`, a live cross entry with an inline (≤64
            // reg) fill mask and no reducer plans, unmetered VM. Everything
            // baked here is revalidated per call by the epoch/fid/env/GC
            // guards; any mismatch takes the helper.
            #[cfg(feature = "instrument")]
            let cross3_unmetered = self.instr_rec.is_none();
            #[cfg(not(feature = "instrument"))]
            let cross3_unmetered = true;
            if same_proto && crate::jitlog_enabled() {
                eprintln!(
                    "[cross] fn{func_id}@{ip} CROSS3 gate: en={} unmet={} params={} argc={} lex={} strict={}",
                    crate::codegen::cross3_enabled(),
                    cross3_unmetered,
                    callee.param_count,
                    argc,
                    callee.lexical_this,
                    callee.is_strict
                );
            }
            // B227: a MONOMORPHIC site is admitted on the same terms as the
            // same-proto (rotating-closure) one. `same_proto` is set only by
            // the `ic_call_same_proto` arm, so a plain monomorphic site — the
            // MOST predictable call shape there is, one filled way naming one
            // callee — was excluded from the fully-emitted lane and left on
            // the ~19ns helper route. Nothing in the lane depends on which arm
            // supplied the exemplar: it bakes the callee's FID and revalidates
            // it per call against the hot mirror, exactly as it does for a
            // same-proto site, so a mono exemplar is strictly the easier case.
            // `ZIPP_NO_CROSS3_MONO=1` restores the same-proto-only admission.
            let mono_ok = !same_proto && !poly_fid && crate::codegen::cross3_mono_enabled();
            let mut cross3 = crate::codegen::Cross3CallPlan::default();
            if (same_proto || mono_ok) && crate::codegen::cross3_enabled() && cross3_unmetered {
                if let Some(arm) =
                    self.build_cross3_call_arm(func_id, ip, fid, argc, whole_body, true, &mut pending, &mut baked)
                {
                    let inserted = cross3.push(arm);
                    debug_assert!(inserted);
                    if crate::jitlog_enabled() {
                        eprintln!("[cross] fn{func_id}@{ip} CROSS3 fn{fid} native-emitted lane");
                    }
                }
            }
            // Different-FuncProto sites retain the generic helper selected
            // above, but prepend one complete incumbent guard/invoke arm per
            // eligible distinct fid. Eight filled IC ways is the hard code-size
            // bound. Each arm is licensed independently by the same admission
            // routine used for mono/same-proto CROSS3.
            if poly_fid
                && crate::codegen::cross3_enabled()
                && crate::codegen::cross3_poly_fid_enabled()
                && cross3_unmetered
            {
                for &(_bits, _ver, poly_arm_fid, _closure) in
                    poly_fids.as_deref().unwrap_or_default()
                {
                    if let Some(arm) = self.build_cross3_call_arm(
                        func_id,
                        ip,
                        poly_arm_fid,
                        argc,
                        whole_body,
                        true,
                        &mut pending,
                        &mut baked,
                    ) {
                        let inserted = cross3.push(arm);
                        debug_assert!(inserted, "poly-FID CROSS3 exceeded IC ways");
                    }
                }
                if !cross3.is_empty() && crate::jitlog_enabled() {
                    eprintln!(
                        "[cross] fn{func_id}@{ip} CROSS3-POLY-FID arms={} native-emitted lane",
                        cross3.len()
                    );
                }
            }
            plan.insert(
                ip,
                crate::codegen::CrossCallSitePlan {
                    same_proto2,
                    cross3,
                    cross3m: None,
                    class_method: false,
                    proto_read: None,
                    class_getter: false,
                    new_lane: None,
                },
            );
        }
        // -- the CallWithThis lane -- `o.m(args)` lowered as `GetProp`, the
        // arguments, `CallWithThis` (spec order: `ray.origin.sub(this.center)`)
        // holds its callee in a register, as a plain call does, so a site the
        // interpreter has only seen call one user function gets the plain
        // call's emitted lane, with the receiver as `this`. A class method's
        // call went through the generic helper on every call: a third of the
        // ray tracer. Admission is the plain call's (`build_cross3_call_arm`:
        // strict or arrow callee, argc == params, a frame-free entry), and
        // the lane revalidates the callee's fid per call.
        #[cfg(feature = "instrument")]
        let cwt_unmetered = self.instr_rec.is_none();
        #[cfg(not(feature = "instrument"))]
        let cwt_unmetered = true;
        if cwt_unmetered && crate::codegen::cross3_enabled() && crate::codegen::cross3_cwt_enabled() {
            for (ip, instr) in caller.code.iter().enumerate() {
                let Instr::CallWithThis { argc, .. } = *instr else {
                    continue;
                };
                // A monomorphic site's one callee, or one arm per distinct
                // function a polymorphic site has called (a comparator that
                // changed with the program's phase: the site is recompiled
                // with both once its fallback has seen enough calls,
                // `Jit::note_call_fallback`).
                let fids: Vec<u32> = match self.ic_call_mono(func_id, ip) {
                    Some((_bits, _ver, fid, _closure)) => vec![fid],
                    None if crate::codegen::cwt_poly_enabled() => {
                        let mut fids = Vec::new();
                        for (_bits, _ver, fid, _closure) in self.ic_call_poly_fids(func_id, ip).unwrap_or_default() {
                            if !fids.contains(&fid) {
                                fids.push(fid);
                            }
                        }
                        fids
                    }
                    None => Vec::new(),
                };
                let mut cross3 = crate::codegen::Cross3CallPlan::default();
                for fid in fids {
                    let Some(arm) =
                        self.build_cross3_call_arm(func_id, ip, fid, argc, whole_body, false, &mut pending, &mut baked)
                    else {
                        continue;
                    };
                    if !cross3.push(arm) {
                        break;
                    }
                    if crate::jitlog_enabled() {
                        eprintln!("[cross] fn{func_id}@{ip} CROSS3-CWT fn{fid} native-emitted lane");
                    }
                }
                if cross3.is_empty() {
                    continue;
                }
                plan.entry(ip)
                    .or_insert_with(crate::codegen::CrossCallSitePlan::default)
                    .cross3 = cross3;
            }
        }
        // Nested Tier O sites have no live receiver exemplar. They consume
        // register calls above and use the separate class-read IC for methods.
        if nested {
            return (plan, pending, baked);
        }
        // -- B193: the CallMethod lane -- admitted only with a LIVE receiver
        // exemplar (an in-flight frame at `exemplar_base`): a settled
        // non-DICT shape whose `name` slot holds plain own DATA -- a user
        // Func/Closure with a live cross entry -- under the same callee
        // conditions as the Call lane. Everything baked is revalidated per
        // call (shape mirror, fid mirror, epoch, env bytes, GC/depth/route);
        // any miss takes the unchanged method-IC helper as a pure prefix.
        #[cfg(feature = "instrument")]
        let c3m_unmetered = self.instr_rec.is_none();
        #[cfg(not(feature = "instrument"))]
        let c3m_unmetered = true;
        if let Some(base) = exemplar_base {
            if c3m_unmetered
                && crate::codegen::cross3_enabled()
                && crate::codegen::cross3m_enabled()
            {
                for (ip, instr) in caller.code.iter().enumerate() {
                    let Instr::CallMethod {
                        obj, name, argc, ..
                    } = *instr
                    else {
                        continue;
                    };
                    if argc > 6 {
                        continue;
                    }
                    // Exemplar receiver: live register first, then recorded
                    // `mi_recv` hits at this site, then dense elements of an
                    // `arr[idx]` receiver source (e.g. `survivors[i].apply()`
                    // whose temporary `obj` reg is stale at compile time).
                    // Every CROSS3M arm guards `shape` + `fid` at runtime.
                    let mut cand_recv: Option<Value> = self
                        .regs
                        .get(base + obj as usize)
                        .copied()
                        .filter(|v| v.is_heap() && self.ic_obj_ok(v.heap_index()) && matches!(self.heap.get(v.heap_index()), crate::heap::HeapObj::Object(m) if m.shape() != crate::shape::DICT));
                    if cand_recv.is_none() {
                        if let Some(rset) = self
                            .mi_recv
                            .get(&(((func_id as u64) << 32) | ip as u64))
                        {
                            cand_recv = rset.iter().copied().map(Value::from_bits).find(|v| {
                                v.is_heap()
                                    && (v.heap_index() as usize) < self.heap.len()
                                    && self.ic_obj_ok(v.heap_index())
                                    && matches!(self.heap.get(v.heap_index()), crate::heap::HeapObj::Object(m) if m.shape() != crate::shape::DICT)
                            });
                        }
                    }
                    if cand_recv.is_none() {
                        if let Some(arr_reg) =
                            Self::mi_last_getindex_array(&caller.code, 0, ip, obj)
                        {
                            if let Some(&av) = self.regs.get(base + arr_reg as usize) {
                                if av.is_heap() {
                                    if let crate::heap::HeapObj::Array(items) =
                                        self.heap.get(av.heap_index())
                                    {
                                        cand_recv = items.iter().copied().take(16).find(|v| {
                                            v.is_heap()
                                                && self.ic_obj_ok(v.heap_index())
                                                && matches!(self.heap.get(v.heap_index()), crate::heap::HeapObj::Object(m) if m.shape() != crate::shape::DICT)
                                        });
                                    }
                                }
                            }
                        }
                    }
                    let Some(recv) = cand_recv else {
                        continue;
                    };
                    let crate::heap::HeapObj::Object(map) = self.heap.get(recv.heap_index()) else {
                        continue;
                    };
                    let sh = map.shape();
                    let Some(key) = caller.string_constants.get(name as usize) else {
                        continue;
                    };
                    let Some(slot) = map.pos(key) else {
                        continue;
                    };
                    if map.attr_at(slot).accessor {
                        continue;
                    }
                    let fnv = map.val_at(slot);
                    if !fnv.is_heap() {
                        continue;
                    }
                    let fid = match self.heap.get(fnv.heap_index()) {
                        crate::heap::HeapObj::Func(id) => *id,
                        crate::heap::HeapObj::Closure { func, .. } => *func,
                        _ => continue,
                    };
                    if !cross3_finish_fid_fits(fid) {
                        continue;
                    }
                    if (fid as usize)
                        >= self
                            .main_func_count
                            .checked_add(self.eval_funcs.len())
                            .unwrap_or(usize::MAX)
                    {
                        continue;
                    }
                    let callee = self.func(fid as usize);
                    if callee.is_generator
                        || callee.is_async
                        || callee.rest_reg.is_some()
                        || callee.arguments_reg.is_some()
            || self.jit.needs_live_frame(callee)
                        || usize::from(callee.param_count) != usize::from(argc)
                        // B213: see the call arm — no entry can ever exist.
                        || (crate::codegen::handler_callee_skip_enabled()
                            && crate::codegen::proto_has_handler_ops(callee)
                            && !self.jit.cross_lazy_ff(fid))
                    {
                        continue;
                    }
                    let Some((_entry, uninit_mask, json_walk, markdown_inline)) =
                        self.jit.cross_entry_lane(fid)
                    else {
                        pending.push(fid);
                        continue;
                    };
                    let reg_count = callee.reg_count.max(1);
                    if json_walk.is_some()
                        || markdown_inline.is_some()
                        || uninit_mask == u64::MAX
                        || reg_count > 64
                    {
                        continue;
                    }
                    let c3m = crate::codegen::Cross3MethodPlan {
                        shape: sh,
                        slot: slot as u32,
                        fid,
                        callee_regs: reg_count,
                        argc,
                        arrow_this: callee.lexical_this,
                        mask_gen: self.jit.cross_mask_gen(fid),
                        uninit_mask: [uninit_mask, 0],
                    };
                    if crate::jitlog_enabled() {
                        eprintln!(
                            "[cross] fn{func_id}@{ip} CROSS3M fn{fid} shape={sh} slot={slot}"
                        );
                    }
                    plan.entry(ip)
                        .or_insert_with(crate::codegen::CrossCallSitePlan::default)
                        .cross3m = Some(c3m);
                }
            }
        }
        // CallMethod sites that have only ever resolved to class methods. Each
        // gets, beside the flag, the emitted lane of the methods it has called
        // (`this.peek()`, `a.dot(b)`): the method is looked up by the cache's
        // own helper and called natively, one arm per method, each admitted
        // and revalidated as the plain call's is. The general method route
        // made the call itself: two thirds of a class method call's cost.
        let class_lane = cwt_unmetered
            && crate::codegen::cross3_enabled()
            && crate::codegen::cross3_class_enabled();
        for (ip, instr) in caller.code.iter().enumerate() {
            let Instr::CallMethod { argc, .. } = *instr else {
                continue;
            };
            if !self.ic_site_only_class_or_proto_methods(func_id, ip) {
                continue;
            }
            let mut cross3 = crate::codegen::Cross3CallPlan::default();
            if class_lane {
                for fid in self.ic_method_lane_fids(func_id, ip) {
                    if let Some(arm) =
                        self.build_cross3_call_arm(func_id, ip, fid, argc, whole_body, false, &mut pending, &mut baked)
                    {
                        if !cross3.push(arm) {
                            break;
                        }
                        if crate::jitlog_enabled() {
                            eprintln!("[cross] fn{func_id}@{ip} CROSS3-CLASS fn{fid} native-emitted lane");
                        }
                    }
                }
            }
            let proto_read =
                if class_lane && (!cross3.is_empty() || crate::codegen::cross3_dyn_enabled()) {
                    self.ic_proto_method_read(func_id, ip)
                } else {
                    None
                };
            let site = plan
                .entry(ip)
                .or_insert_with(crate::codegen::CrossCallSitePlan::default);
            site.class_method = true;
            site.cross3 = cross3;
            site.proto_read = proto_read;
        }
        // GetProp sites that have only ever resolved to class getters
        // (`while (q.size > 0)`): the getter is looked up through the class
        // lane's memo (`jit_getter_callee`) and called natively with the
        // receiver as `this`, one arm per getter, as a class method is.
        // The general route read it through the miss helper, the slow helper
        // and the cache's walk, over a thousand instructions a read.
        if class_lane && crate::codegen::cross3_getter_enabled() {
            for (ip, instr) in caller.code.iter().enumerate() {
                if !matches!(instr, Instr::GetProp { .. }) {
                    continue;
                }
                let fids = self.ic_class_getter_fids(func_id, ip);
                if fids.is_empty() {
                    continue;
                }
                let mut cross3 = crate::codegen::Cross3CallPlan::default();
                for fid in fids {
                    if let Some(arm) =
                        self.build_cross3_call_arm(func_id, ip, fid, 0, whole_body, false, &mut pending, &mut baked)
                    {
                        if !cross3.push(arm) {
                            break;
                        }
                        if crate::jitlog_enabled() {
                            eprintln!("[cross] fn{func_id}@{ip} CROSS3-GETTER fn{fid} native-emitted lane");
                        }
                    }
                }
                if cross3.is_empty() {
                    continue;
                }
                let site = plan
                    .entry(ip)
                    .or_insert_with(crate::codegen::CrossCallSitePlan::default);
                site.class_getter = true;
                site.cross3 = cross3;
            }
        }

        (plan, pending, baked)
    }

    /// Recognise the caller half of an adjacent
    /// `span_pred(i, a) || span_pred(i, b)` chain.  The callee recognizer has
    /// already proved the predicate body.  This proof additionally pins the
    /// two literal arguments, both live-global loads, both call ICs, and the
    /// exact shared branch.  A fast helper is effect-free; on any runtime shape
    /// miss the first call is replayed normally, so the skipped second load and
    /// call are never elided after an observable action.
    #[cfg(jit_native)]
    fn span_code_unit_pair_plan(
        &self,
        func_id: u32,
        caller: &crate::bytecode::FuncProto,
        range_start: usize,
        range_end: usize,
        call_ip: usize,
        callee_bits: u64,
        callee_ver: u32,
        callee_fid: u32,
    ) -> Option<crate::codegen::SpanCodeUnitPairPlan> {
        if !crate::codegen::span_code_unit_pair_enabled()
            || call_ip < range_start.checked_add(3)?
            || call_ip.checked_add(6)? > range_end
        {
            return None;
        }
        let code = &caller.code;
        let Instr::LoadGlobal {
            dst: first_callee_reg,
            idx: first_callee_global,
        } = &code[call_ip - 3]
        else {
            return None;
        };
        let Instr::LoadGlobal {
            dst: first_i_reg,
            idx: first_i_global,
        } = &code[call_ip - 2]
        else {
            return None;
        };
        let Instr::LoadInt {
            dst: first_ch_reg,
            val: first_ch,
        } = &code[call_ip - 1]
        else {
            return None;
        };
        let Instr::Call {
            dst: first_dst,
            callee: first_callee,
            arg_base: first_args,
            argc: first_argc,
        } = &code[call_ip]
        else {
            return None;
        };
        let Instr::JumpIfTrue {
            cond: first_cond,
            target: join,
        } = &code[call_ip + 1]
        else {
            return None;
        };
        let Instr::LoadGlobal {
            dst: second_callee_reg,
            idx: second_callee_global,
        } = &code[call_ip + 2]
        else {
            return None;
        };
        let Instr::LoadGlobal {
            dst: second_i_reg,
            idx: second_i_global,
        } = &code[call_ip + 3]
        else {
            return None;
        };
        let Instr::LoadInt {
            dst: second_ch_reg,
            val: second_ch,
        } = &code[call_ip + 4]
        else {
            return None;
        };
        let Instr::Call {
            dst: second_dst,
            callee: second_callee,
            arg_base: second_args,
            argc: second_argc,
        } = &code[call_ip + 5]
        else {
            return None;
        };
        let Instr::JumpIfFalse {
            cond: second_cond, ..
        } = &code[call_ip + 6]
        else {
            return None;
        };

        if *first_argc != 2
            || *second_argc != 2
            || *first_callee_reg != *first_callee
            || *first_i_reg != *first_args
            || first_args.checked_add(1) != Some(*first_ch_reg)
            || *first_cond != *first_dst
            || *join as usize != call_ip + 6
            || *second_callee_global != *first_callee_global
            || *second_i_global != *first_i_global
            || *second_callee_reg != *second_callee
            || *second_i_reg != *second_args
            || second_args.checked_add(1) != Some(*second_ch_reg)
            || *second_dst != *first_dst
            || *second_cond != *second_dst
            || !self.global_slot_directly_routable(*first_callee_global)
            || !self.global_slot_directly_routable(*first_i_global)
        {
            return None;
        }

        // The three setup destinations skipped on the fused route are compiler
        // temporaries.  Prove that syntactically instead of relying on today's
        // allocator convention: they must be distinct from the observable bool
        // result and never be read again anywhere after the shared branch.
        // `instr_uses` is exhaustive over the bytecode enum; scanning beyond
        // later redefinitions is intentionally conservative and fail-closed.
        let skipped = [*second_callee_reg, *second_i_reg, *second_ch_reg];
        if skipped.iter().any(|&r| r == *second_dst)
            || skipped[0] == skipped[1]
            || skipped[0] == skipped[2]
            || skipped[1] == skipped[2]
            || code[call_ip + 6..].iter().any(|instr| {
                crate::codegen::instr_uses(instr)
                    .iter()
                    .any(|r| skipped.contains(r))
            })
        {
            return None;
        }

        // No control edge may enter after either of the first call's literal
        // setup ops; otherwise the baked first code unit need not be live.
        if code
            .iter()
            .flat_map(slot_guard_jump_targets)
            .any(|target| {
                let target = target as usize;
                target > call_ip - 3 && target <= call_ip
            })
        {
            return None;
        }

        // The second call must resolve to the identical live closure/version.
        // This guard is a compile-time witness only; the first emitted identity
        // guard is sufficient at runtime because the fast helper invokes no
        // user code between the two direct global reads.
        let (bits2, ver2, fid2, _) = self.ic_call_mono(func_id, call_ip + 5)?;
        if bits2 != callee_bits || ver2 != callee_ver || fid2 != callee_fid {
            return None;
        }

        let packed_units = (*first_ch as u32 as u64) | ((*second_ch as u32 as u64) << 32);
        Some(crate::codegen::SpanCodeUnitPairPlan {
            packed_units,
            resume_ip: (call_ip + 6) as u32,
            helper: crate::vm::helpers_misc::jit_span_code_unit_pair as *const () as usize,
        })
    }

    /// Resolve a call register whose nearest textual definition is an
    /// `UpvalGet` from the currently compiling activation. This is only a
    /// compile-time representative: the emitted same-proto guard validates the
    /// live register on every call, so a different control path/cell value can
    /// only miss to the normal helper, never run the selected body unchecked.
    #[cfg(jit_native)]
    fn leaf_upval_callee_representative(
        &self,
        func_id: u32,
        start: usize,
        call_ip: usize,
        callee_reg: u16,
    ) -> Option<(u64, u32, u32, u32)> {
        let caller = self.func(func_id as usize);
        let mut upval_idx = None;
        for at in (start..call_ip).rev() {
            match caller.code[at] {
                Instr::UpvalGet { dst, idx } if dst == callee_reg => {
                    upval_idx = Some(idx);
                    break;
                }
                _ if crate::codegen::writes_reg(&caller.code[at]) == Some(callee_reg) => {
                    return None;
                }
                _ => {}
            }
        }
        let idx = upval_idx?;
        let closure = self
            .frames
            .last()
            .filter(|frame| frame.func == func_id)
            .map(|frame| frame.closure)?;
        if closure == NO_CLOSURE || closure as usize >= self.heap.len() {
            return None;
        }
        let value = match self.heap.get(closure) {
            crate::heap::HeapObj::Closure {
                upvalues: crate::heap::Upvals::Vals { len, vals },
                ..
            } => {
                let i = idx as usize;
                (i < *len as usize).then_some(vals[i])?
            }
            crate::heap::HeapObj::Closure { upvalues, .. } => {
                let cell = upvalues.as_cells()?.get(idx as usize).copied()?;
                if cell as usize >= self.heap.len() {
                    return None;
                }
                match self.heap.get(cell) {
                    crate::heap::HeapObj::Cell => match self.heap.cell_get(cell) {
                        value if !value.is_uninitialized() => value,
                        _ => return None,
                    },
                    _ => return None,
                }
            }
            _ => return None,
        };
        if !value.is_heap() || value.heap_index() as usize >= self.heap.len() {
            return None;
        }
        let (fid, callee_closure) = self.ic_plain_fn(value)?;
        Some((
            value.bits(),
            self.heap.version_of(value.heap_index()),
            fid,
            callee_closure,
        ))
    }

    #[cfg(jit_native)]
    pub(crate) fn build_leaf_inline_plan(
        &mut self,
        func_id: u32,
        start: u32,
        end: u32,
    ) -> rustc_hash::FxHashMap<usize, crate::codegen::LeafInlinePlan> {
        // A Python program's own bodies take none of these plans (see
        // `Vm::py_plans_skipped`).
        if self.py_plans_skipped(func_id) {
            return Default::default();
        }
        use crate::codegen::{callee_leaf_ok_for_call, callee_leaf_ok_one_call, LeafInlinePlan};
        let mut plan = rustc_hash::FxHashMap::default();
        let mut pending_str_consts: Vec<(usize, u32, u32)> = Vec::new();
        // A leaf splice executes callee bytecodes inside the caller's native
        // block, while the meter's block map contains only caller bytecodes.
        // Until a splice carries an exact callee charge map, decline every
        // leaf plan for an instrumented VM. This also keeps specialized
        // default-parameter prologues from becoming an uncharged path.
        #[cfg(feature = "instrument")]
        if self.jit.metered() {
            return plan;
        }
        let caller = self.func(func_id as usize);
        let reg_window = caller.reg_count;
        let log = crate::jitlog_enabled();
        let mut jump_prefix: Option<Vec<u32>> = None;
        for ip in start as usize..=end as usize {
            // A `CallWithThis` site (`o.f(x)` with its callee read before the
            // arguments, as `this.cmp(h[i], h[p])` is) inlines a callee whose
            // body never reads `this`, so the receiver it would bind is
            // unobservable; its callee is guarded by FuncProto whenever it
            // captures nothing (a callback field is a fresh closure per owner).
            //
            // A `CallMethod` site (`a.dot(b)`) has no callee register: the
            // method is the one its class-method lane's guards name
            // (`ic_class_method_read`), and those guards stand in for the
            // callee check (`LeafInlinePlan::class_guard`).
            let mut class_guard = None;
            let mut own_method_guard: Option<(u32, u32)> = None;
            let mut own_method_val: Option<Value> = None;
            let (argc, arg_base, callee_reg, with_this, this_v) = match caller.code[ip] {
                Instr::Call {
                    argc,
                    arg_base,
                    callee,
                    ..
                } => (argc, arg_base, callee, false, 0),
                Instr::CallWithThis {
                    argc,
                    arg_base,
                    callee,
                    this_v,
                    ..
                } if crate::codegen::cwt_leaf_enabled() => (argc, arg_base, callee, true, this_v),
                Instr::CallMethod {
                    argc,
                    arg_base,
                    obj,
                    name,
                    ..
                } if crate::codegen::class_leaf_enabled() => {
                    if let Some(lane) = self.ic_class_method_read(func_id, ip) {
                        class_guard = Some(lane);
                        (argc, arg_base, u16::MAX, true, obj)
                    } else {
                        // Own data property holding a plain leaf function on a shaped
                        // object (e.g. css-select `adapter.isTag(el)`, `adapter.getName(el)`).
                        let site_key = ((func_id as u64) << 32) | ip as u64;
                        let cand_recv = self
                            .mi_recv
                            .get(&site_key)
                            .and_then(|rset| {
                                rset.iter().copied().map(Value::from_bits).find(|v| {
                                    v.is_heap()
                                        && (v.heap_index() as usize) < self.heap.len()
                                        && self.ic_obj_ok(v.heap_index())
                                        && matches!(self.heap.get(v.heap_index()), crate::heap::HeapObj::Object(m) if m.shape() != crate::shape::DICT)
                                })
                            })
                            .or_else(|| {
                                self.frames
                                    .last()
                                    .filter(|f| f.func == func_id)
                                    .and_then(|f| self.regs.get(f.base + obj as usize).copied())
                                    .filter(|v| {
                                        v.is_heap()
                                            && self.ic_obj_ok(v.heap_index())
                                            && matches!(self.heap.get(v.heap_index()), crate::heap::HeapObj::Object(m) if m.shape() != crate::shape::DICT)
                                    })
                            });
                        let Some(recv) = cand_recv else {
                            continue;
                        };
                        let crate::heap::HeapObj::Object(map) = self.heap.get(recv.heap_index()) else {
                            continue;
                        };
                        let Some(key) = caller
                            .string_constants
                            .get(name as usize)
                            .filter(|k| !crate::vm::is_private_key(k))
                        else {
                            continue;
                        };
                        let Some(slot) = map.pos(key) else {
                            continue;
                        };
                        if map.attr_at(slot).accessor {
                            continue;
                        }
                        let fnv = map.val_at(slot);
                        if self.ic_plain_fn(fnv).is_none() {
                            continue;
                        }
                        own_method_guard = Some((map.shape(), slot as u32));
                        own_method_val = Some(fnv);
                        (argc, arg_base, u16::MAX, true, obj)
                    }
                }
                _ => continue,
            };
            // Prefer the exact monomorphic entry. A bounded extension accepts a
            // polymorphic site only when every filled way names the same
            // FuncProto; later gates require that proto to be capture-free and
            // non-arrow, and emitted code re-checks the LIVE callee's proto.
            let poly_on = poly_leaf_inline_enabled();
            let upval_rep = (poly_on && !with_this)
                .then(|| {
                    self.leaf_upval_callee_representative(func_id, start as usize, ip, callee_reg)
                })
                .flatten()
                .filter(|&(_, _, fid, _)| {
                    let proto = self.func(fid as usize);
                    !proto.lexical_this && proto.upvalues.is_empty()
                });
            let mono = self.ic_call_mono(func_id, ip);
            let (resolved, same_proto) = if let Some(lane) = class_guard {
                // The lane's method, exactly: the guard pins it.
                let value = Value::from_bits(lane.value);
                let exact = self.ic_plain_fn(value).map(|(fid, closure)| {
                    (lane.value, self.heap.version_of(value.heap_index()), fid, closure)
                });
                (exact, false)
            } else if let Some(value) = own_method_val {
                // Own data slot method on a shaped object: exact identity+version guard.
                let exact = self.ic_plain_fn(value).map(|(fid, closure)| {
                    (value.bits(), self.heap.version_of(value.heap_index()), fid, closure)
                });
                (exact, false)
            } else if let Some(dynamic) = upval_rep {
                (Some(dynamic), true)
            } else if let Some(exact) = mono {
                (Some(exact), false)
            } else if poly_on {
                // Ways naming different protos: the latest one, unless
                // `ZIPP_NO_LATEST_LEAF=1`.
                let same = self.ic_call_same_proto(func_id, ip).or_else(|| {
                    crate::codegen::latest_leaf_enabled()
                        .then(|| self.ic_call_latest(func_id, ip))
                        .flatten()
                });
                (same, true)
            } else {
                (None, false)
            };
            let Some((callee_bits, callee_ver, fid, closure)) = resolved else {
                if log {
                    eprintln!("[leaf] fn{func_id}@{ip} NOT-MONO (no single Callee IC way)");
                }
                continue;
            };
            let callee = self.func(fid as usize);
            let same_proto = if with_this && class_guard.is_none() && own_method_guard.is_none() {
                poly_on && callee.upvalues.is_empty()
            } else if own_method_guard.is_some() {
                // Rotating capture-free own method (e.g. object-literal method
                // minted per factory call): guard shape+slot then hot_mirror.fid
                // instead of pinning one single Func heap instance.
                poly_on
                    && !callee.lexical_this
                    && callee.upvalues.is_empty()
                    && self.get_function_realm(Value::from_bits(callee_bits)) == 0
                    && (self.is_main_func(fid) || self.loader_module_func(fid))
            } else {
                same_proto
            };
            if same_proto
                && (self.get_function_realm(Value::from_bits(callee_bits)) != 0
                    || !(self.is_main_func(fid) || self.loader_module_func(fid)))
            {
                // A sloppy ordinary call substitutes the CALLEE realm's global
                // object for undefined `this`. The splice bakes main-realm
                // `global_this`, so a child-realm representative is not an
                // interchangeable instance even when its FuncProto matches.
                // Eval/loader-only fids also stay on the real-call path because
                // the tiny runtime guard intentionally indexes the root program
                // table and fail-closes outside it.
                if log {
                    eprintln!(
                        "[leaf] fn{func_id}@{ip} callee fn{fid} DECLINE \
                         (same-proto representative is non-main-realm or dynamic)"
                    );
                }
                continue;
            }
            if same_proto && ((callee.lexical_this && !with_this) || !callee.upvalues.is_empty()) {
                if log {
                    eprintln!(
                        "[leaf] fn{func_id}@{ip} callee fn{fid} DECLINE \
                         (same-proto leaf has captures or lexical this)"
                    );
                }
                continue;
            }
            // A closure that captures upvalues is inlinable as long as its body
            // only READS them (`callee_leaf_ok` admits `UpvalGet` and nothing
            // else upvalue-shaped). Each cell is resolved HERE, from the exact
            // closure the identity guard pins — the inlined body has no frame, so
            // the frame-walking `jit_upval_get` would read the caller's closure.
            //
            // Before this, every captured-variable closure fell back to a real
            // call: `function mk(){ var u=3; return function(x){ return (x*u)|0; }; }`
            // ran 88ms/3M against 14ms for the identical closure with no capture,
            // which is the same 14ms a plain inlined leaf costs. The gate, not
            // closure dispatch, was the whole 6.3x.
            let mut upvals = rustc_hash::FxHashMap::default();
            let mut upval_vals = rustc_hash::FxHashMap::default();
            if closure != NO_CLOSURE && !callee.upvalues.is_empty() {
                let cidx = Value::from_bits(callee_bits).heap_index();
                if callee.upvalues_are_vals() {
                    let vals_ok = match self.heap.get(cidx) {
                        crate::heap::HeapObj::Closure {
                            upvalues: crate::heap::Upvals::Vals { len, vals },
                            ..
                        } if (*len as usize) >= callee.upvalues.len() => {
                            let mut ok = true;
                            for i in 0..callee.upvalues.len() {
                                let v = vals[i];
                                if v.is_uninitialized() {
                                    ok = false;
                                    break;
                                }
                                upval_vals.insert(i as u16, v.bits());
                            }
                            ok
                        }
                        _ => false,
                    };
                    if !vals_ok {
                        continue;
                    }
                } else {
                    let n_up = match self.heap.get(cidx) {
                        crate::heap::HeapObj::Closure { upvalues, .. } => {
                            upvalues.as_cells().map_or(0, |s| s.len())
                        }
                        // Not actually a closure object — the guard would fail anyway.
                        _ => 0,
                    };
                    if n_up < callee.upvalues.len() {
                        if log {
                            eprintln!(
                                "[leaf] fn{func_id}@{ip} callee fn{fid} DECLINE (closure has {n_up} \
                                 upvalues, body expects {})",
                                callee.upvalues.len()
                            );
                        }
                        continue;
                    }
                    for i in 0..callee.upvalues.len() as u16 {
                        upvals.insert(i, Value::heap(self.closure_upvalue(cidx, i)).bits());
                    }
                }
            }
            // What `this` is in the callee window. The site is a plain `Call`,
            // so `thisArg` is undefined and `OrdinaryCallBindThis` decides:
            // undefined for a STRICT callee, the realm's global object for a
            // SLOPPY one. Both are compile-time constants, so both inline.
            //
            // An exact-identity arrow is also bakeable: its Closure stores the
            // immutable lexical-this Value and the bits+slot-version guard pins
            // that exact closure instance. This is distinct from rotating-proto
            // cross-calls, which load each live closure's this dynamically.
            let this_bits = if with_this {
                // Never read (checked once the body is known).
                Value::UNDEFINED.bits()
            } else if callee.lexical_this {
                if closure == NO_CLOSURE {
                    continue;
                }
                match self.heap.get(closure) {
                    crate::heap::HeapObj::Closure { func, this_val, .. } if *func == fid => {
                        this_val.bits()
                    }
                    _ => continue,
                }
            } else if callee.is_strict {
                Value::UNDEFINED.bits()
            } else if self.global_this != 0 {
                Value::heap(self.global_this).bits()
            } else {
                // No realm global yet (setup); nothing sound to bake.
                if log {
                    eprintln!("[leaf] fn{func_id}@{ip} callee fn{fid} DECLINE (no realm global)");
                }
                continue;
            };
            // The carved scratch window must hold the callee's whole register
            // file; the headroom (vs MAX_FRAMES recursion) is checked at the
            // region entry by `jit_regs_fits`.
            // A plain leaf inlines directly. Otherwise try the WRAPPER shape: a
            // body whose only disqualifier is one `Call`, whose own callee is a
            // leaf. `function ri(n){ return (rnd()*n)|0; }` is the motivating case
            // — 3.75M calls per run of the log-scan benchmark, and inlining `rnd`
            // into `ri` did nothing on its own because the hot loop still called
            // `ri` for real.
            let mut nested = rustc_hash::FxHashMap::default();
            let mut extra_regs = 0u16;
            let mut nested_upvals: rustc_hash::FxHashMap<u16, u64> =
                rustc_hash::FxHashMap::default();
            let mut nested_consts: rustc_hash::FxHashMap<u32, u64> =
                rustc_hash::FxHashMap::default();
            let mut default_arg_mask = 0u64;
            // The capture-first scanner predicate is recognized before the
            // generic leaf gate rejects its CallWithThis. Run the normalized
            // plan-local body through that SAME gate, preserving every normal
            // function/register/parameter constraint without admitting any
            // other CallWithThis shape.
            let captured_span = if same_proto || with_this {
                None
            } else {
                captured_span_code_unit_pred_plan(callee, argc).and_then(
                    |(pred, normalized_code)| {
                        let mut normalized_callee = callee.clone();
                        normalized_callee.code = normalized_code;
                        callee_leaf_ok_for_call(&normalized_callee, argc)
                            .map(|(body, mask)| (pred, body, mask))
                    },
                )
            };
            let mut span_code_unit_pred = None;
            // An allocating leaf's lanes and class constants (`plan_alloc_leaf`).
            let mut inner_new = rustc_hash::FxHashMap::default();
            let mut class_values = rustc_hash::FxHashMap::default();
            let alloc_leaf = if captured_span.is_none() && callee_leaf_ok_for_call(callee, argc).is_none() {
                self.plan_alloc_leaf(fid, argc)
            } else {
                None
            };
            let body = if let Some((pred, body, mask)) = captured_span {
                default_arg_mask = mask;
                span_code_unit_pred = Some(pred);
                body
            } else {
                match callee_leaf_ok_for_call(callee, argc) {
                    Some((b, mask)) => {
                        default_arg_mask = mask;
                        b
                    }
                    None if alloc_leaf.is_some() => {
                        // A body whose `new`s all have store-only lanes
                        // (`sub(o) { return new Vec(…) }`): inlined with each
                        // instance made in place.
                        let Some((b, mask, inner, classes)) = alloc_leaf else {
                            continue;
                        };
                        default_arg_mask = mask;
                        inner_new = inner;
                        class_values = classes;
                        if log {
                            eprintln!(
                                "[leaf] fn{func_id}@{ip} callee fn{fid} ALLOC-LEAF ({} new)",
                                inner_new.len()
                            );
                        }
                        b
                    }
                    None => {
                        // Same-proto inlining deliberately stops at a direct leaf:
                        // a wrapper splice adds an independently identity-guarded
                        // inner call and has no rotating-identity evidence yet.
                        if same_proto || with_this {
                            if log {
                                eprintln!(
                                    "[leaf] fn{func_id}@{ip} callee fn{fid} DECLINE \
                                 (same-proto target is not a direct leaf)"
                                );
                            }
                            continue;
                        }
                        let Some((outer, call_at)) = callee_leaf_ok_one_call(callee) else {
                            if log {
                                eprintln!("[leaf] fn{func_id}@{ip} callee fn{fid} DECLINE (not leaf-eligible)");
                            }
                            continue;
                        };
                        match self.splice_nested_leaf(fid, callee, &outer, call_at) {
                            Some((flat, guard, inner_regs, inner_upvals, inner_consts)) => {
                                nested.insert(call_at, guard);
                                extra_regs = inner_regs;
                                nested_upvals = inner_upvals;
                                nested_consts = inner_consts;
                                if log {
                                    eprintln!(
                                        "[leaf] fn{func_id}@{ip} callee fn{fid} NESTED-INLINE \
                                     (spliced at body ip {call_at}, +{inner_regs} regs)"
                                    );
                                }
                                flat
                            }
                            None => {
                                if log {
                                    eprintln!(
                                        "[leaf] fn{func_id}@{ip} callee fn{fid} DECLINE \
                                     (wrapper's inner call not inlinable)"
                                    );
                                }
                                continue;
                            }
                        }
                    }
                }
            };
            // A body that can bail after a global write is a leaf only because
            // the emitter buffers its writes; it decides that on this very body,
            // so the two must agree (the span helper's path buffers nothing).
            if crate::codegen::leaf_store_then_bail(&body)
                && (span_code_unit_pred.is_some() || !crate::codegen::leaf_global_stores_buffered(&body))
            {
                if log {
                    eprintln!("[leaf] fn{func_id}@{ip} callee fn{fid} DECLINE (unbuffered global write before a bail)");
                }
                continue;
            }
            // A flattened wrapper owns no captures (enforced by
            // `splice_nested_leaf`), so the nested callee's biased body indices
            // exclusively address this returned map. Merge it before the write
            // preflight below; checking only the outer map would classify every
            // valid nested UpvalSet as "unresolved" and silently disable the
            // long-standing typed splice for `ri(n) { return rnd() * n | 0; }`.
            upvals.extend(nested_upvals);
            // An inline UpvalSet commits through `jit_cell_set`, intentionally
            // the unconditional declaring-scope primitive. Preflight every
            // written capture here so an immutable / TDZ PutValue stays on the
            // interpreter path instead of silently writing through it. The
            // exact-identity + heap-version guard pins these cell identities for
            // the lifetime of the plan; mutable contents are still loaded live.
            let mut invalid_upval_write = false;
            for instr in &body {
                let Instr::UpvalSet { idx, .. } = *instr else {
                    continue;
                };
                let Some(cell_bits) = upvals.get(&idx).copied() else {
                    invalid_upval_write = true;
                    break;
                };
                let cell = Value::from_bits(cell_bits).heap_index();
                if (!self.const_cells.is_empty() && self.const_cells.contains(&cell))
                    || (!self.fn_name_cells.is_empty() && self.fn_name_cells.contains(&cell))
                    || self.heap.cell_get(cell).is_uninitialized()
                {
                    invalid_upval_write = true;
                    break;
                }
            }
            if invalid_upval_write {
                if log {
                    eprintln!(
                        "[leaf] fn{func_id}@{ip} callee fn{fid} DECLINE \
                         (captured write is immutable, TDZ, or unresolved)"
                    );
                }
                continue;
            }
            // ── globals that are NOT slot bindings ──
            // An UNINITIALIZED slot is not an empty binding: a script
            // GlobalDeclarationInstantiation ($262.evalScript, and the test262
            // harness prelude) parks its var/function bindings as OWN PROPERTIES
            // of the global object and leaves the slot UNINITIALIZED by design,
            // so the interpreter's Load/StoreGlobal own-prop fallbacks govern
            // them. The inlined body emits LoadGlobal as a bare
            // `mov rax,[r12+idx*8]` (codegen/inline.rs) with no fallback, so it
            // reads the sentinel and the inlined callee sees `undefined`.
            //
            // That is a TIER DIVERGENCE — the failure mode this engine gates
            // hardest against. A harness function called from a loop worked for
            // the interpreted iterations and became "undefined is not a function"
            // the instant the leaf inline kicked in, always at the same
            // iteration, which reads like a scoping bug and is not one.
            // One shared predicate with the region and Tier A/C gates — see
            // `global_slot_directly_routable`. It also rejects a STORE to a slot the
            // global object now shadows with a real descriptor, which this copy of the
            // scan did not check.
            if !body.iter().all(|ins| match *ins {
                Instr::LoadGlobal { idx, .. } | Instr::LoadGlobalOrUndefined { idx, .. } => {
                    self.global_slot_directly_routable(idx)
                }
                Instr::StoreGlobal { idx, .. }
                | Instr::StoreGlobalStrict { idx, .. }
                | Instr::StoreGlobalResolved { idx, .. } => {
                    self.global_store_slot_directly_routable(idx)
                }
                _ => true,
            }) {
                if log {
                    eprintln!(
                        "[leaf] fn{func_id}@{ip} callee fn{fid} DECLINE \
                         (reads a global whose binding is an own property, not a slot)"
                    );
                }
                continue;
            }
            // A method body that reads `this` (`dot(o) { return this.x * o.x
            // + … }`) binds the receiver: for a STRICT callee (every class
            // method), OrdinaryCallBindThis binds it as given, so the emitter
            // copies the caller's receiver register into reg 0. A sloppy
            // callee would box or substitute it, and an arrow's `this` is
            // lexical: both keep the real call.
            // A class-method site always binds it: its guard reads the
            // receiver from `this_reg`.
            let this_reg = if with_this
                && (class_guard.is_some()
                    || body
                        .iter()
                        .any(|ins| crate::codegen::instr_uses(ins).contains(&0)))
            {
                if !crate::codegen::leaf_this_enabled() || !callee.is_strict || callee.lexical_this {
                    if log {
                        eprintln!("[leaf] fn{func_id}@{ip} callee fn{fid} DECLINE (reads `this`)");
                    }
                    continue;
                }
                Some(this_v)
            } else {
                None
            };
            // The callee's own cache's shape for each body `GetProp`, tried
            // inline before the generic leaf read. Only for a body that IS the
            // callee's code prefix, so a body index is the callee's ip.
            // Also decline leaf-inlining if any body `GetProp` IC already
            // observed an accessor: `jit_get_prop_leaf` always declines
            // accessors, whereas `CROSS3` runs the callee with its full
            // native accessor arms.
            let mut prop_shapes = rustc_hash::FxHashMap::default();
            let mut has_accessor_prop = false;
            for (i, ins) in body.iter().enumerate() {
                let Instr::GetProp { dst, obj, name } = *ins else {
                    continue;
                };
                let same_op = matches!(callee.code.get(i),
                    Some(&Instr::GetProp { dst: d, obj: o, name: n })
                        if d == dst && o == obj && n == name);
                if !same_op {
                    continue;
                }
                if self.ic_site_has_accessor(fid, i) {
                    has_accessor_prop = true;
                    break;
                }
                if crate::codegen::leaf_prop_shape_enabled()
                    && default_arg_mask == 0
                    && span_code_unit_pred.is_none()
                    && nested.is_empty()
                    && !callee.args_count_only
                {
                    if let Some((shape, slot, _)) = self.ic_cell_own_pair(fid, i) {
                        prop_shapes.insert(i, (shape, slot));
                    }
                }
            }
            if has_accessor_prop {
                if log {
                    eprintln!(
                        "[leaf] fn{func_id}@{ip} callee fn{fid} DECLINE (body GetProp IC saw accessor)"
                    );
                }
                continue;
            }
            // Pre-resolve constants the body's `LoadConst` ops read: numeric
            // constants directly, and string literals via `const_string_cache`
            // (permanently GC-rooted by `Vm::mark_roots`). Uncached string
            // slots are resolved right after the loop and dropped if unshareable.
            let mut consts = rustc_hash::FxHashMap::default();
            let mut bad_const = false;
            for instr in &body {
                if let Instr::LoadConst { idx, .. } = *instr {
                    // Biased inner-callee constants are already validated and
                    // supplied by `nested_consts` below.
                    if nested_consts.contains_key(&idx) {
                        continue;
                    }
                    if let Some(c) = callee.constants.get(idx as usize) {
                        if c.is_number() {
                            consts.insert(idx, c.bits());
                        } else if c.is_heap()
                            && (c.heap_index() & crate::vm::STRING_CONST_BIT) != 0
                        {
                            if let Some(v) = self.const_slot_cached(fid, idx) {
                                consts.insert(idx, v.bits());
                            } else {
                                pending_str_consts.push((ip, fid, idx));
                            }
                        } else {
                            bad_const = true;
                            break;
                        }
                    } else {
                        bad_const = true;
                        break;
                    }
                }
            }
            if bad_const {
                continue;
            }
            if log {
                eprintln!(
                    "[leaf] fn{func_id}@{ip} callee fn{fid} INLINE-ELIGIBLE \
                     (argc={argc} callee_regs={} params={} body_ops={})",
                    callee.reg_count,
                    callee.param_count,
                    body.len()
                );
            }
            consts.extend(nested_consts);
            // W11 (B124): the may-read-before-write fill mask over the FINAL
            // (possibly nested-flattened) body — the emitter zero-fills only
            // these locals per execution. u64::MAX (switch off / unmodelled
            // op) keeps the full fill, byte-identical to pre-W11.
            let uninit_mask = if crate::codegen::splice_fill_enabled() {
                crate::codegen::splice_uninit_mask(
                    &body,
                    (callee.reg_count + extra_regs) as usize,
                    callee.param_count as usize,
                )
            } else {
                u64::MAX
            };
            // W11 (B124): params provably never written by any body op may
            // ALIAS the caller's arg slots (no copy). Fail-closed on unknown
            // defs; belt-and-braces: decline if a nested guard's callee reg
            // could itself be a param (the remap would misroute its read).
            let alias_params = if crate::codegen::splice_alias_enabled() {
                match crate::codegen::splice_body_defs(&body) {
                    Some(defs) if nested.values().all(|g| g.callee_reg > callee.param_count) => {
                        let mut m = 0u64;
                        let n_alias = (argc.min(callee.param_count) as u64).min(63);
                        for i in 0..n_alias {
                            if defs & (1u64 << (1 + i)) == 0 {
                                m |= 1u64 << i;
                            }
                        }
                        m
                    }
                    _ => 0,
                }
            } else {
                0
            };
            // W12: slot-generation guard — key the site to (addr of
            // global_gens[g], baked gen) when the callee register provably
            // holds global slot g's value at the call and every write to g
            // bumps the generation (conditions (a)-(g), `slot_guard_key`).
            // `None` keeps today's per-execution bits+version guard.
            let slot_guard = if same_proto || with_this || !crate::codegen::splice_slotgen_enabled()
            {
                None
            } else {
                match self.slot_guard_key(
                    func_id,
                    start as usize,
                    ip,
                    callee_bits,
                    callee_ver,
                    &mut jump_prefix,
                ) {
                    Ok((g, addr, gen)) => {
                        if log {
                            eprintln!("[leaf] fn{func_id}@{ip} slot_guard=g{g}@gen{gen}");
                        }
                        Some((addr, gen))
                    }
                    Err(reason) => {
                        if log {
                            eprintln!("[leaf] fn{func_id}@{ip} slot_guard=DECLINED({reason})");
                        }
                        None
                    }
                }
            };
            let body_has_direct_global = body.iter().any(|ins| {
                matches!(
                    ins,
                    Instr::LoadGlobal { .. }
                        | Instr::LoadGlobalOrUndefined { .. }
                        | Instr::StoreGlobal { .. }
                        | Instr::StoreGlobalStrict { .. }
                        | Instr::StoreGlobalResolved { .. }
                )
            });
            // A raw-global leaf body is shared by two emitters which do not
            // execute the same schedule: the typed lane carries its own guard,
            // while the generic MEM splice expands the bytecode directly and
            // the INT splice hoists that expansion into a region. Keep their
            // route authority independent of `typed_lane`: prove the exact
            // slots/realm here once and carry only the VM-relative epoch.
            //
            // Epoch zero is intentionally the sole admitted value. A later
            // delete/redefinition bumps it and both emitters fall back; even a
            // saturated epoch can therefore never equal this baked proof.
            // `StoreGlobalResolved` remains on the real-call path: its dynamic
            // binding resolution is not equivalent to an unconditional r12
            // store merely because its current slot happens to be routable.
            let direct_global_route_epoch = if body_has_direct_global {
                let callee_value = Value::from_bits(callee_bits);
                let nested_routes_are_root = nested.values().all(|guard| {
                    let value = Value::from_bits(guard.bits);
                    value.is_heap()
                        && self.get_function_realm(value) == 0
                        && self.ic_plain_fn(value).is_some_and(|(nested_fid, _)| {
                            self.jit_func_eligible(nested_fid)
                                && !self.closure_eval_scope.contains_key(&value.heap_index())
                        })
                });
                let route_is_exact = callee_value.is_heap()
                    && self.global_route_epoch < u32::MAX
                    && self.current_realm_id().is_none()
                    && self.get_function_realm(callee_value) == 0
                    && self.jit_func_eligible(fid)
                    && !self
                        .closure_eval_scope
                        .contains_key(&callee_value.heap_index())
                    && nested_routes_are_root
                    && body.iter().all(|ins| match *ins {
                        Instr::LoadGlobal { idx, .. }
                        | Instr::LoadGlobalOrUndefined { idx, .. } => {
                            self.global_slot_directly_routable(idx)
                        }
                        Instr::StoreGlobal { idx, .. } | Instr::StoreGlobalStrict { idx, .. } => {
                            self.global_store_slot_directly_routable(idx)
                        }
                        Instr::StoreGlobalResolved { .. } => false,
                        _ => true,
                    });
                if !route_is_exact {
                    if log {
                        eprintln!(
                            "[leaf] fn{func_id}@{ip} callee fn{fid} DECLINE \
                             (direct-global route is not exact)"
                        );
                    }
                    continue;
                }
                Some(self.global_route_epoch)
            } else {
                None
            };
            // Typed splice lane: schedule a register-resident emission for a
            // proven-numeric body (fail-closed — any Err keeps the generic
            // boxed loop, byte-identical). Computed over the FINAL (possibly
            // nested-flattened) body with the merged upvals/consts/nested
            // maps, so the schedule sees exactly what the emitter would. A
            // raw global access additionally gets the VM-wide route-epoch
            // guard. Only epoch zero is admitted: after any observable global
            // delete/redefinition, saturation cannot make a stale baked epoch
            // look current and the real call remains authoritative.
            // The typed lane models reg 0 as the baked `this_bits`, so a body
            // with a bound receiver keeps the boxed per-op expansion.
            let typed_lane = if !crate::codegen::typed_splice_enabled()
                || this_reg.is_some()
                || own_method_guard.is_some()
                || !inner_new.is_empty()
            {
                // (A class-method or own-method site uses an external fallback
                // around the method route, so it never takes the lane, whose
                // miss is a plain call's helper.)
                None
            } else {
                match crate::codegen::build_typed_lane_guarded(
                    &body,
                    callee.param_count,
                    argc,
                    arg_base,
                    reg_window,
                    callee.reg_count + extra_regs,
                    &upvals,
                    &upval_vals,
                    &consts,
                    &nested,
                    direct_global_route_epoch,
                    self.jit_math_imul_guard(),
                ) {
                    Ok(lane) => {
                        if log {
                            eprintln!(
                                "[leaf] fn{func_id}@{ip} TYPED-LANE (ops={} guards={})",
                                lane.n_ops, lane.n_guards
                            );
                        }
                        Some(lane)
                    }
                    Err(reason) => {
                        if log {
                            eprintln!("[leaf] fn{func_id}@{ip} typed-lane=DECLINED({reason})");
                        }
                        None
                    }
                }
            };
            if log && same_proto {
                eprintln!(
                    "[leaf] fn{func_id}@{ip} callee fn{fid} SAME-PROTO-INLINE \
                     (default_mask={default_arg_mask:#x})"
                );
            }
            if log && class_guard.is_some() {
                eprintln!("[leaf] fn{func_id}@{ip} callee fn{fid} CLASS-LEAF");
            }
            if span_code_unit_pred.is_none()
                && !same_proto
                && class_guard.is_none()
                && own_method_guard.is_none()
            {
                span_code_unit_pred = span_code_unit_pred_plan(callee, &body, argc);
            }
            if let Some(pred) = span_code_unit_pred.as_mut() {
                pred.pair = self.span_code_unit_pair_plan(
                    func_id,
                    caller,
                    start as usize,
                    end as usize,
                    ip,
                    callee_bits,
                    callee_ver,
                    fid,
                );
            }
            if log && span_code_unit_pred.is_some() {
                eprintln!("[leaf] fn{func_id}@{ip} callee fn{fid} SPAN-CODEUNIT-PRED");
                if span_code_unit_pred.is_some_and(|p| p.pair.is_some()) {
                    eprintln!("[leaf] fn{func_id}@{ip} callee fn{fid} SPAN-CODEUNIT-PAIR");
                }
            }
            if log {
                // W11 mechanism proof: the fill mask must come out ~0 on the
                // hot bodies (tokIs/mix) or the cut silently no-ops.
                eprintln!(
                    "[leaf] fn{func_id}@{ip} splice-lite uninit_mask={uninit_mask:#x} alias_params={alias_params:#x}"
                );
            }
            plan.insert(
                ip,
                LeafInlinePlan {
                    callee_bits,
                    callee_ver,
                    same_proto_fid: same_proto.then_some(fid),
                    same_proto_guard: crate::vm::helpers_misc::jit_leaf_same_func_proto as *const () as usize,
                    this_bits,
                    this_reg,
                    new_lane: None,
                    inner_new,
                    class_values,
                    class_epoch: self.mi_class_epoch,
                    class_guard,
                    own_method_guard,
                    prop_shapes,
                    prop_key_ids: rustc_hash::FxHashMap::default(),
                    reg_window,
                    callee_reg_count: callee.reg_count + extra_regs,
                    param_count: callee.param_count,
                    default_arg_mask,
                    body,
                    consts,
                    string_constants: callee.string_constants.clone(),
                    nested,
                    upvals,
                    upval_vals,
                    cell_get: crate::vm::helpers_misc::jit_cell_get as *const () as usize,
                    cell_set: crate::vm::helpers_misc::jit_cell_set as *const () as usize,
                    prop_get: crate::vm::helpers_misc::jit_get_prop_leaf as *const () as usize,
                    callee_fid: fid,
                    uninit_mask,
                    alias_params,
                    slot_guard,
                    direct_global_route_epoch,
                    typed_lane,
                    span_code_unit_pred,
                },
            );
        }
        // Resolve any string constants that were not yet in `const_string_cache`.
        // Only keep plans whose string constants are confirmed permanently rooted
        // in `const_string_cache` (`const_slot_cached` returns `Some`).
        for (ip, fid, idx) in pending_str_consts {
            if !plan.contains_key(&ip) {
                continue;
            }
            let _ = self.resolve_const_slot(fid, idx);
            if let Some(v) = self.const_slot_cached(fid, idx) {
                if let Some(lp) = plan.get_mut(&ip) {
                    lp.consts.insert(idx, v.bits());
                }
            } else {
                plan.remove(&ip);
            }
        }
        // Populate canonical VM `prop_key_ids` for inline polymorphic
        // `mega_prop_full(r8d = -1)` inside leaf bodies (`nested.is_empty()`).
        for lp in plan.values_mut() {
            if !lp.nested.is_empty() {
                continue;
            }
            let fid = lp.callee_fid;
            for (bi, ins) in lp.body.iter().enumerate() {
                if let Instr::GetProp { name, .. } = *ins {
                    let ok = lp
                        .string_constants
                        .get(name as usize)
                        .is_some_and(|k| !crate::vm::is_private_key(k) && k.as_str() != "length");
                    if ok {
                        let kid = self.prop_key_id(fid, name);
                        if kid != 0 {
                            lp.prop_key_ids.insert(bi, kid);
                        }
                    }
                }
            }
        }
        plan
    }

    /// W12: prove the `Call` at `call_ip`'s callee register holds global slot
    /// g's value on every execution that reaches the call within the compiled
    /// range, and key the site to `(g, &global_gens[g] as u64, baked gen)`.
    /// `Err` carries the JITLOG decline reason. The conditions, each
    /// load-bearing:
    ///
    /// * (b) the NEAREST preceding def of the callee register — scanning
    ///   backwards from the call but never past `range_start` (a def outside
    ///   the compiled range is unknowable at OSR entry) — is exactly
    ///   `LoadGlobal { idx: g }` (NOT `LoadGlobalOrUndefined`, whose sentinel
    ///   rewrite diverges from the raw slot read), with no other def of that
    ///   register in between (nearest-def gives this by construction; any op
    ///   the def model cannot classify declines, fail-closed).
    /// * (c) no jump target anywhere in the proto lands in `(def_ip, call_ip]`
    ///   — the gap is straight-line, so the def dominates the call and the
    ///   register cannot be observed with any other value there.
    /// * (d) a real program slot: field-pool/eval-pool slots are synced by
    ///   Rust paths outside the bump audit (e.g. the SROA field sync).
    /// * (e) no bytecode store op anywhere targets g (fail-closed set, kept
    ///   current by the eval registration hook) — so every possible write to
    ///   `globals[g]` is an enumerated `bump_global_gen` caller.
    /// * (f) the slot is a live, plain, directly-routable binding (shared
    ///   predicate with every other JIT global gate).
    /// * (g) the LIVE slot holds the IC's callee NOW, same (bits, version) —
    ///   the baked generation then WITNESSES exactly that tuple: while
    ///   `gens[g]` is unchanged, `globals[g]` still holds F (every write
    ///   bumps), and a rooted, non-moving F keeps its index; a same-bits
    ///   reuse would require F to die first — impossible while rooted — so
    ///   the version re-check's ABA job transfers to rooting.
    #[cfg(jit_native)]
    fn slot_guard_key(
        &self,
        func_id: u32,
        range_start: usize,
        call_ip: usize,
        callee_bits: u64,
        callee_ver: u32,
        jump_prefix: &mut Option<Vec<u32>>,
    ) -> Result<(u32, u64, u32), &'static str> {
        let caller = self.func(func_id as usize);
        let Instr::Call { callee, .. } = caller.code[call_ip] else {
            return Err("not-a-call");
        };
        let mut def: Option<(usize, u32)> = None;
        for j in (range_start..call_ip).rev() {
            match slot_guard_def(&caller.code[j]) {
                None => return Err("unmodelled-op-in-scan"),
                Some(Some(d)) if d == callee => {
                    if let Instr::LoadGlobal { idx, .. } = caller.code[j] {
                        def = Some((j, idx));
                    }
                    break;
                }
                Some(_) => {}
            }
        }
        let Some((def_ip, g)) = def else {
            return Err("nearest-def-not-loadglobal");
        };
        let jp = jump_prefix.get_or_insert_with(|| jump_target_prefix(&caller.code));
        if has_jump_target_in(jp, def_ip + 1, call_ip) {
            return Err("jump-target-in-gap");
        }
        if g >= self.program.global_count {
            return Err("pool-slot");
        }
        if self.bytecode_stored_slots.contains(&g) {
            return Err("bytecode-stored");
        }
        if !self.global_slot_directly_routable(g) {
            return Err("not-directly-routable");
        }
        if self.globals[g as usize].bits() != callee_bits {
            return Err("live-slot-differs-from-ic");
        }
        if self
            .heap
            .version_of(Value::from_bits(callee_bits).heap_index())
            != callee_ver
        {
            return Err("callee-version-stale");
        }
        // `global_gens` owns a separately allocated, never-reallocated buffer,
        // so this element address remains stable even if an embedded Vm moves.
        // (d) bounds the index: gens was sized past global_count at boot.
        debug_assert!((g as usize) < self.global_gens.len());
        let addr = unsafe { self.global_gens.as_ptr().add(g as usize) } as u64;
        Ok((g, addr, self.global_gens[g as usize]))
    }

    /// Q7 method-inline plan: in-region `CallMethod` sites whose LIVE receiver is
    /// a class instance with a trivial NO-`super` method body (own-`this` field
    /// reads + numeric arithmetic). Read-only — built (like the leaf plan) BEFORE
    /// the `&proto` borrow at the OSR-compile site. `base` is the caller frame
    /// base, used to read the live receiver exemplar from `self.regs` (the
    /// class-keyed IC doesn't record receiver instances). The emitted code guards
    /// the receiver identity+version and falls to the helper on ANY miss, so a
    /// stale/partial/wrong-shape plan is always safe (just slower). v1 is
    /// monomorphic per site (one exemplar receiver baked); other receivers /
    /// shapes miss to the helper. See [`crate::codegen::MethodInlinePlan`].
    #[cfg(jit_native)]
    pub(crate) fn build_method_inline_plan(
        &self,
        func_id: u32,
        start: u32,
        end: u32,
        base: usize,
        allow_global_methods: bool,
    ) -> rustc_hash::FxHashMap<usize, crate::codegen::MethodInlinePlan> {
        // A Python program's own bodies take none of these plans (see
        // `Vm::py_plans_skipped`).
        if self.py_plans_skipped(func_id) {
            return Default::default();
        }
        use crate::codegen::MethodInlinePlan;
        use crate::heap::HeapObj;
        const MAX_ARMS: usize = crate::codegen::JIT_IC_WAYS; // = 8
        // Elements of an `arr[i]` receiver's array looked at for candidates.
        const MI_ARRAY_CAND_SCAN: usize = 256;
        let mut plan = rustc_hash::FxHashMap::default();
        if !method_inline_enabled() {
            return plan; // kill-switch (live through all stages)
        }
        #[cfg(feature = "instrument")]
        if self.jit.metered() {
            // A splice executes callee bytecodes inside a caller block. Until
            // it carries an exact nested charge map, sandbox accounting keeps
            // the real CallMethod activation.
            return plan;
        }
        let log = crate::jitlog_enabled();
        let caller = self.func(func_id as usize);
        let reg_window = caller.reg_count;
        // The op at `ip` selects how the receiver's resolved member is inlined:
        // CallMethod -> class method; GetProp -> trivial class getter; SetProp ->
        // trivial class setter (Stage 5); and the spec-order lowering
        // GetProp{dst=callee} + CallWithThis{callee,this=obj} -> class method at
        // the CALL ip. All share receiver enumeration + the guard tree; only the
        // per-shape resolve/body/binding differ.
        #[derive(Clone, Copy)]
        enum MiKind {
            Method,
            Getter,
            Setter,
        }
        // Spec-order member calls capture their callable before evaluating the
        // argument list, so the defining GetProp and consuming CallWithThis are
        // no longer necessarily adjacent. Pair only a straight-line dominated
        // capture: the Get is the nearest callee writer, the saved receiver and
        // callee survive the gap, and no control-flow edge can enter after the
        // Get. The later emitter already guards the captured callee Value before
        // running an inline body, preserving argument-side property replacement.
        #[derive(Clone, Copy)]
        struct CapturedMethodSite {
            get_ip: usize,
            call_ip: usize,
            obj: u16,
            callee: u16,
            name: u32,
            arg_base: u16,
            argc: u16,
        }
        let mut captured_methods = Vec::new();
        let mut jump_prefix: Option<Vec<u32>> = None;
        for call_ip in start as usize..=end as usize {
            let (callee, this_v, arg_base, argc) = match caller.code[call_ip] {
                Instr::CallWithThis {
                    callee,
                    this_v,
                    arg_base,
                    argc,
                    ..
                } => (callee, this_v, arg_base, argc),
                _ => continue,
            };
            let Some(get_ip) = (start as usize..call_ip)
                .rev()
                .find(|&at| crate::codegen::writes_reg(&caller.code[at]) == Some(callee))
            else {
                continue;
            };
            let name = match caller.code[get_ip] {
                Instr::GetProp { dst, obj, name }
                    if dst == callee && obj == this_v && callee != this_v =>
                {
                    name
                }
                _ => continue,
            };
            let jp = jump_prefix.get_or_insert_with(|| jump_target_prefix(&caller.code));
            if caller.code[get_ip + 1..call_ip].iter().any(|ins| {
                crate::codegen::writes_reg(ins).is_some_and(|r| r == callee || r == this_v)
            }) || has_jump_target_in(jp, get_ip + 1, call_ip)
            {
                continue;
            }
            captured_methods.push(CapturedMethodSite {
                get_ip,
                call_ip,
                obj: this_v,
                callee,
                name,
                arg_base,
                argc,
            });
        }
        for ip in start as usize..=end as usize {
            // W19 (MI-LANE): a method site's `(arg_base, argc)` travels with the
            // arm so a lane can read formals from the caller's argument slots —
            // the SAME pair `emit_inline_method_call` binds from, taken from the
            // same instruction, so the two cannot disagree.
            let (obj, name, kind, arg_base, argc, lookup_ip, captured_callee) =
                match caller.code[ip] {
                    Instr::CallMethod {
                        obj,
                        name,
                        arg_base,
                        argc,
                        ..
                    } => (obj, name, MiKind::Method, arg_base, argc, ip, None),
                    Instr::GetProp { obj, name, .. } => {
                        // A later paired CallWithThis owns this method plan. Do
                        // not also misclassify the captured data-method read as
                        // a getter merely because arguments separate the pair.
                        if captured_methods.iter().any(|site| site.get_ip == ip) {
                            continue;
                        }
                        (obj, name, MiKind::Getter, 0, 0, ip, None)
                    }
                    Instr::SetProp { obj, name, .. } => (obj, name, MiKind::Setter, 0, 0, ip, None),
                    Instr::CallWithThis { .. } => match captured_methods
                        .iter()
                        .find(|site| site.call_ip == ip)
                        .copied()
                    {
                        Some(site) => (
                            site.obj,
                            site.name,
                            MiKind::Method,
                            site.arg_base,
                            site.argc,
                            site.get_ip,
                            Some(site.callee),
                        ),
                        None => continue,
                    },
                    _ => continue,
                };
            let key = &caller.string_constants[name as usize];
            // ── enumerate candidate receivers ── the live exemplar at the obj reg
            // (last iteration's value) PLUS, when `obj` was `arr[idx]`, the array's
            // dense elements (the `objs[i&3]` polymorphic shape). Every candidate
            // is independently identity+version-guarded, so an extra/wrong guess
            // just yields a dead arm — never a correctness risk.
            let mut cand_bits: Vec<u64> = Vec::new();
            let push_cand = |v: Value, cands: &mut Vec<Value>, bits: &mut Vec<u64>| {
                if v.is_heap() && !bits.contains(&v.bits()) && cands.len() < MAX_ARMS {
                    bits.push(v.bits());
                    cands.push(v);
                }
            };
            let mut cands: Vec<Value> = Vec::new();
            // PRIMARY source: receiver instances RECORDED at this site's Class*
            // IC fills during warmup — robust for `var o = arr[i]; o.m()` (where
            // `o` is loaded indirectly, defeating the obj-reg/array trace below).
            // Each is identity+version-guarded, so extras/stale are safe.
            if let Some(rset) = self
                .mi_recv
                .get(&(((func_id as u64) << 32) | lookup_ip as u64))
            {
                for &b in rset {
                    push_cand(Value::from_bits(b), &mut cands, &mut cand_bits);
                }
            }
            // The live exemplar at the obj reg (always reliable — it's the op's
            // receiver, live at the op).
            if let Some(&v) = self.regs.get(base + obj as usize) {
                push_cand(v, &mut cands, &mut cand_bits);
            }
            // Best-effort: the dense elements of the array a `arr[idx]` receiver
            // came from (supplements recording; the temp may be reused).
            if let Some(arr_reg) =
                Self::mi_last_getindex_array(&caller.code, start as usize, lookup_ip, obj)
            {
                if let Some(&av) = self.regs.get(base + arr_reg as usize) {
                    if av.is_heap() {
                        if let HeapObj::Array(items) = self.heap.get(av.heap_index()) {
                            // Its first few distinct objects are the guesses: the
                            // whole array was copied and walked, for at most eight
                            // arms, at every such site of every compile (4% of a
                            // row holding 100K-element arrays).
                            for &el in items.iter().take(MI_ARRAY_CAND_SCAN) {
                                if cands.len() >= MAX_ARMS {
                                    break;
                                }
                                push_cand(el, &mut cands, &mut cand_bits);
                            }
                        }
                    }
                }
            }
            // Build a guarded arm per candidate (any that declines is skipped).
            let n_cands = cands.len();
            let mut shapes = Vec::new();
            let mut win_top = 0u16;
            for recv in cands {
                let built = match kind {
                    MiKind::Method => self.build_method_shape(
                        func_id,
                        lookup_ip,
                        recv,
                        key,
                        reg_window,
                        arg_base,
                        argc,
                        allow_global_methods,
                    ),
                    MiKind::Getter => {
                        self.build_accessor_shape(func_id, ip, recv, key, reg_window, false)
                    }
                    MiKind::Setter => {
                        self.build_accessor_shape(func_id, ip, recv, key, reg_window, true)
                    }
                };
                if let Some((shape, shape_top)) = built {
                    win_top = win_top.max(shape_top);
                    shapes.push(shape);
                }
            }
            let k = match kind {
                MiKind::Method => "method",
                MiKind::Getter => "getter",
                MiKind::Setter => "setter",
            };
            if shapes.is_empty() {
                // Say so. This `continue` used to be silent, which is how B59
                // stayed hidden for an unknown number of commits: every
                // super-using body declined `build_method_shape`, no INLINE line
                // appeared, and an absent line is indistinguishable from a site
                // that was never a candidate. `ZIPP_NO_METHOD_INLINE=1` was no
                // help either — killing a mechanism that is already declining
                // everywhere measures 0ms. A DECLINE line paired with the INLINE
                // line turns that 6x regression into one grep.
                if log && n_cands != 0 {
                    eprintln!(
                        "[mi] fn{func_id}@{ip} DECLINE {k} key={key} \
                         ({n_cands} candidate receivers, every arm declined)"
                    );
                }
                continue;
            }
            if log {
                eprintln!(
                    "[mi] fn{func_id}@{ip} INLINE {k} arms={} win_top={win_top}",
                    shapes.len()
                );
            }
            plan.insert(
                ip,
                MethodInlinePlan {
                    reg_window,
                    win_top,
                    captured_callee,
                    shapes,
                },
            );
        }
        plan
    }

    /// Tier-C's transactional own-method lane. Reuse the ordinary method
    /// planner, then retain only exact own-data arms whose body contains a
    /// direct global access and scheduled successfully. Every retained lane is
    /// register-only and therefore needs no scratch window.
    #[cfg(jit_native)]
    pub(crate) fn build_tierc_method_global_plan(
        &self,
        func_id: u32,
        start: u32,
        end: u32,
        base: usize,
    ) -> rustc_hash::FxHashMap<usize, crate::codegen::MethodInlinePlan> {
        let mut plan = self.build_method_inline_plan(func_id, start, end, base, true);
        plan.retain(|_, p| {
            p.shapes.retain(|s| {
                s.method_slot.is_some()
                    && s.typed_lane.is_some()
                    && s.body.iter().any(|i| {
                        matches!(
                            i,
                            Instr::LoadGlobal { .. }
                                | Instr::LoadGlobalOrUndefined { .. }
                                | Instr::StoreGlobal { .. }
                                | Instr::StoreGlobalStrict { .. }
                        )
                    })
            });
            if p.shapes.is_empty() {
                false
            } else {
                // A typed lane holds no value in a carved callee window.
                p.win_top = p.reg_window;
                true
            }
        });
        plan
    }

    /// Splice a wrapper's single inner call into a FLAT body: the inner callee's
    /// ops replace the `Call`, with every inner register shifted above the outer
    /// window so the two never alias, and the inner `Return` rewritten as a `Move`
    /// into the call's `dst`.
    ///
    /// Returns `(flat_body, guard, inner_reg_count)`. `None` declines.
    ///
    /// v1 restrictions, all checked here: the inner call passes NO arguments (so
    /// there is no argument binding to emit mid-body — the prologue's zero-fill
    /// already leaves the whole inner window `undefined`, which is also the right
    /// `this` for the strict callees inlining admits); the wrapper captures no
    /// upvalues (the plan's `upvals` map is keyed by index, so two functions'
    /// upvalues would collide); and the inner body is branch-free (its ops are
    /// renumbered by the splice and v1 does not remap branch targets).
    #[cfg(jit_native)]
    fn splice_nested_leaf(
        &self,
        outer_fid: u32,
        outer: &crate::bytecode::FuncProto,
        outer_body: &[Instr],
        call_at: usize,
    ) -> Option<(
        Vec<Instr>,
        crate::codegen::NestedGuard,
        u16,
        rustc_hash::FxHashMap<u16, u64>,
        rustc_hash::FxHashMap<u32, u64>,
    )> {
        use crate::codegen::{callee_leaf_ok, NestedGuard};
        if !outer.upvalues.is_empty() {
            nested_reject("outer-has-upvalues");
            return None;
        }
        let (callee_reg, dst) = match outer_body[call_at] {
            Instr::Call { callee, dst, .. } => (callee, dst),
            _ => return None,
        };
        // Any argc is admitted (B76). The emitter zero-fills every register past
        // the OUTER window to undefined — which covers the inner's `this` (strict,
        // plain call ⇒ undefined) and any params the call leaves unfilled — so the
        // splice only has to SEED the params that are passed, with plain `Move`s
        // inserted after the guard marker. The seeds are pure ops; whether a later
        // bail commits nothing depends on the inner body, which is checked below.
        // The B75/B76 surveys showed `inner-call-has-args` was EVERY remaining
        // nested reject on the call-heavy rows (13 sites in parse-large-js alone).
        // Resolve the wrapper's own call site from ITS live IC.
        let Some((bits, ver, inner_fid, inner_closure)) = self.ic_call_mono(outer_fid, call_at)
        else {
            nested_reject("inner-call-site-not-monomorphic");
            return None;
        };
        let inner = self.func(inner_fid as usize);
        if inner.lexical_this || !inner.is_strict {
            nested_reject("inner-lexical-this-or-sloppy");
            return None;
        }
        let Some(inner_body) = callee_leaf_ok(inner) else {
            nested_reject("inner-not-leaf");
            return None;
        };
        // A body that bails after a global write is a leaf only because the
        // emitter buffers its writes, which it does not do in a wrapper's
        // flat body (it holds the wrapper's `Call`).
        if crate::codegen::leaf_store_then_bail(&inner_body) {
            nested_reject("inner-buffered-global-write");
            return None;
        }
        // `splice_uninit_mask`, parameter aliasing and the typed-lane planner
        // encode register sets in u64. The historical 32+32 leaf caps made
        // this bound implicit; the guarded wider leaf cap needs it explicit.
        if outer.reg_count.checked_add(inner.reg_count)? > 64 {
            nested_reject("combined-register-window");
            return None;
        }
        if inner_body.iter().any(|i| {
            matches!(
                i,
                Instr::Jump { .. }
                    | Instr::JumpIfFalse { .. }
                    | Instr::JumpIfTrue { .. }
                    | Instr::JumpIfNotLt { .. }
                    | Instr::JumpIfNotLe { .. }
            )
        }) {
            nested_reject("inner-branchy");
            return None;
        }
        // The effect-ordering rule across the JOIN. `callee_leaf_ok` and
        // `callee_leaf_ok_one_call` each check their own body — no deopt-capable
        // op after a committed `StoreGlobal*` — but the flat body runs the
        // wrapper's remaining ops AFTER the inner's ops. A bail there re-runs the
        // whole wrapper call from the call ip, so an inner global write (an LCG
        // seed, an id counter) would be applied twice: `pick(o){ return next() %
        // o.size }` with an occasional non-numeric operand advanced the seed once
        // per bail. Buffered `UpvalSet`s commit after the last op and stay legal.
        let inner_commits = inner_body.iter().any(|i| {
            matches!(
                i,
                Instr::StoreGlobal { .. }
                    | Instr::StoreGlobalStrict { .. }
                    | Instr::StoreGlobalResolved { .. }
            )
        });
        if inner_commits
            && !outer_body[call_at + 1..].iter().all(|i| {
                matches!(
                    i,
                    Instr::LoadInt { .. }
                        | Instr::LoadConst { .. }
                        | Instr::LoadBool { .. }
                        | Instr::Move { .. }
                        | Instr::LoadGlobal { .. }
                        | Instr::StoreGlobal { .. }
                        | Instr::StoreGlobalStrict { .. }
                        | Instr::StoreGlobalResolved { .. }
                        | Instr::Return { .. }
                        | Instr::ReturnUndefined
                )
            })
        {
            nested_reject("inner-effect-before-outer-deopt");
            return None;
        }
        // Shift every inner register above the outer window.
        let off = outer.reg_count;
        let ret_src = match inner_body.last()? {
            Instr::Return { src } => Some(*src + off),
            Instr::ReturnUndefined => None,
            _ => return None,
        };
        // The inner body's `LoadConst` indices address the INNER constant pool, so
        // bias them past the outer pool and bake the inner values under the biased
        // keys. Without this the emitter looked the index up in the WRONG pool,
        // got nothing, materialised zero bits and bailed — which is why a body
        // ending in `/ 4294967296` (a double constant) deopted 64 times and
        // evicted, while the same body ending in `/ 4` (a small int, emitted as
        // `LoadInt`) inlined cleanly.
        let const_off = outer.constants.len() as u32;
        let mut consts = rustc_hash::FxHashMap::default();
        let mut flat: Vec<Instr> = outer_body[..=call_at].to_vec(); // keep the Call as the guard marker
                                                                    // Seed the inner's params from the outer call's arg registers. Params the
                                                                    // call does not fill stay at the emitter's undefined zero-fill.
        let (arg_base, argc) = match outer_body[call_at] {
            Instr::Call { arg_base, argc, .. } => (arg_base, argc),
            _ => return None,
        };
        for k in 0..argc.min(inner.param_count) {
            flat.push(Instr::Move {
                dst: off + 1 + k,
                src: arg_base + k,
            });
        }
        // Spec-order lowering captures `Math.imul` ahead of its arguments:
        // `LoadGlobal Math; GetProp imul; <args>; MathOp { callee, this_v }`.
        // `shift_leaf_regs` has no `GetProp` (a name indexes the INNER
        // function's string pool, and the flat body is emitted under the
        // wrapper's id), so that one instruction declined the whole splice:
        // every `ri(n) { return (rnd() * n) | 0 }` over a mulberry32 closure
        // went back to two real calls (regex-log-scan lost 7% to it).
        //
        // A PROVEN captured site (`captured_math_site`: the call's nearest
        // definitions are exactly that `LoadGlobal`/`GetProp imul` pair,
        // nothing rewrites either register before the call, the global is
        // never stored and no edge enters the gap) is flattened to the BARE
        // form the order-transparent lowering emits: the `GetProp` is dropped
        // and the op validates the live global and the live `Math.imul` slot
        // where it runs. In a flat leaf body that is the same proof as the
        // pre-argument Get, because every op `shift_leaf_regs` admits between
        // the two either is pure or bails before any effect; none can run
        // user code, replace `Math` or rebind its `imul`. A miss or a bail
        // re-runs the whole wrapper call in the interpreter on the real
        // bytecode, capture-first order included. The captured callee
        // register must have no other reader, since nothing defines it here.
        let captured_imul: Vec<(usize, usize, u16)> = if nested_captured_imul_enabled() {
            crate::codegen::captured_math_sites(inner, 0, inner_body.len() - 1)
                .into_iter()
                .filter_map(|site| {
                    let global = u16::try_from(site.global)
                        .ok()
                        .filter(|&g| g != crate::bytecode::NO_REG)?;
                    for (at, ins) in inner_body.iter().enumerate().skip(site.get_ip + 1) {
                        if at != site.call_ip
                            && crate::codegen::instr_uses(ins).contains(&site.callee)
                        {
                            return None;
                        }
                        if crate::codegen::writes_reg(ins) == Some(site.callee) {
                            break;
                        }
                    }
                    Some((site.get_ip, site.call_ip, global))
                })
                .collect()
        } else {
            Vec::new()
        };
        for (at, instr) in inner_body[..inner_body.len() - 1].iter().enumerate() {
            if captured_imul.iter().any(|&(get_ip, ..)| get_ip == at) {
                continue;
            }
            if let Some(&(_, _, global)) = captured_imul.iter().find(|site| site.1 == at) {
                let Instr::MathOp {
                    dst,
                    op,
                    arg_base,
                    argc,
                    ..
                } = *instr
                else {
                    return None;
                };
                flat.push(Instr::MathOp {
                    dst: dst + off,
                    op,
                    callee: crate::bytecode::NO_REG,
                    this_v: global,
                    arg_base: arg_base + off,
                    argc,
                });
                continue;
            }
            if let Instr::LoadConst { idx, .. } = *instr {
                let c = inner.constants.get(idx as usize)?;
                if !c.is_number() {
                    return None;
                }
                consts.insert(idx + const_off, c.bits());
            }
            flat.push(shift_leaf_regs(instr, off, const_off)?);
        }
        // The inner result becomes the wrapper's call destination.
        flat.push(match ret_src {
            Some(src) => Instr::Move { dst, src },
            None => Instr::LoadUndefined { dst },
        });
        flat.extend_from_slice(&outer_body[call_at + 1..]);
        // The spliced body's upvalue ops need the INNER closure's cells. Without
        // this they fell back to a zero cell, deopted on every iteration and the
        // call quietly re-ran in the interpreter — correct, but 10x slower than
        // the plain call it replaced. The outer wrapper is required to capture
        // nothing (checked above), so these indices own the map.
        let mut upvals = rustc_hash::FxHashMap::default();
        if !inner.upvalues.is_empty() {
            if inner_closure == NO_CLOSURE || inner.upvalues_are_vals() {
                return None;
            }
            let cidx = Value::from_bits(bits).heap_index();
            let n_up = match self.heap.get(cidx) {
                crate::heap::HeapObj::Closure { upvalues, .. } => upvalues.as_cells()?.len(),
                _ => return None,
            };
            if n_up < inner.upvalues.len() {
                return None;
            }
            for i in 0..inner.upvalues.len() as u16 {
                upvals.insert(i, Value::heap(self.closure_upvalue(cidx, i)).bits());
            }
        }
        let guard = NestedGuard {
            callee_reg,
            bits,
            ver,
        };
        Some((flat, guard, inner.reg_count, upvals, consts))
    }

    /// The last `GetIndex{dst:obj_reg, obj:arr}` in `code[start..ip]` (the array a
    /// `arr[idx]` receiver came from), so the planner can bake an arm per array
    /// element. `None` if `obj_reg` was last produced by something else.
    #[cfg(jit_native)]
    pub(crate) fn mi_last_getindex_array(
        code: &[Instr],
        start: usize,
        ip: usize,
        obj_reg: u16,
    ) -> Option<u16> {
        let mut arr = None;
        for instr in &code[start..ip] {
            if let Instr::GetIndex { dst, obj, .. } = *instr {
                if dst == obj_reg {
                    arr = Some(obj);
                }
            }
        }
        arr
    }

    /// Build one receiver arm for a `CallMethod` inline: validate `recv` is a
    /// plain class instance with no own-shadow of `key`, resolve its class method
    /// (+ any `super.m()`), and bake the per-receiver guards/slots. Returns the
    /// arm and its scratch-window top, or `None` to skip this receiver. Read-only.
    #[cfg(jit_native)]
    pub(crate) fn build_method_shape(
        &self,
        func_id: u32,
        ip: usize,
        recv: Value,
        key: &str,
        reg_window: u16,
        // W19 (MI-LANE): the SITE's argument window. A lane reads a formal
        // parameter straight out of the caller's arg slot (`ParamLoad`), so it
        // needs the same `arg_base`/`argc` the emitter binds from.
        arg_base: u16,
        argc: u16,
        allow_global_methods: bool,
    ) -> Option<(crate::codegen::MethodInlineShape, u16)> {
        use crate::heap::HeapObj;
        use crate::vm::ic::Walked;
        let ridx = recv.heap_index();
        if !self.ic_obj_ok(ridx) {
            return None;
        }
        // Two receiver shapes inline. A class instance resolves the method
        // through its class; a PLAIN object resolves it to an own data property
        // holding a function — `{ m() {…} }`, the module/callback/vtable shape,
        // which is everywhere in real JavaScript and previously never inlined
        // (measured 21ns/call against 3.8ns for the same method on a class).
        let (recv_class, vals_ptr, shape_guardable) = match self.heap.get(ridx) {
            HeapObj::Object(m) if !m.is_ctor => {
                (m.class, m.vals_ptr_raw() as u64, m.shape_guardable())
            }
            _ => return None,
        };
        // An own property named `key` shadows a CLASS method, so a class
        // receiver declines; for a plain receiver that own property IS the
        // method, and its slot is what gets guarded.
        let own_slot = match self.heap.get(ridx) {
            HeapObj::Object(m) => m.pos(key),
            _ => None,
        };
        let mut proto_method = None;
        let (fid, method_slot, captured_callee_bits, class_method) = match (recv_class, own_slot) {
            (Some(c), None) => {
                let (fid, callee) = self.ic_class_method_target(func_id, ip, c)?;
                (fid, None, callee.bits(), Some((c, self.heap.version_of(c))))
            }
            // ── B78: the method is INHERITED ── a plain object with neither a
            // class nor an own slot for `key`. `Object.create(proto)` and
            // `Ctor.prototype.m = fn` both land here, and both used to fall
            // through the `_` arm below to the per-call helper: 29.5ns/call at
            // ONE receiver, against 5.5ns for the same method on an ES class.
            //
            // Resolution is `ic_walk`, the interpreter's own side-effect-free
            // fill walk — so what gets baked is by construction what the
            // interpreter would resolve, and the exclusions it already makes
            // (exotic receivers, class links mid-chain, chains deeper than
            // IC_MAX_HOPS, accessors, `#`-names) are inherited rather than
            // re-derived here.
            (None, None) => {
                if !proto_method_inline_enabled() {
                    return None;
                }
                let (hops, slot) = match self.ic_walk(recv, key) {
                    Walked::ChainData { hops, slot, .. } => (hops, slot),
                    _ => return None, // accessor / chain miss / not cacheable
                };
                let n = hops.1 as usize;
                if n == 0 {
                    return None;
                }
                let holder = hops.0[n - 1].0;
                let (fv, hvals) = match self.heap.get(holder) {
                    HeapObj::Object(hm) => (hm.val_at(slot as usize), hm.vals_ptr_raw() as u64),
                    _ => return None,
                };
                if !fv.is_heap() {
                    return None;
                }
                // Same callee restrictions as the own-slot arm: a plain
                // capture-free function, never an arrow (whose `this` is
                // lexical and would be silently rebound to the receiver).
                let f = match self.heap.get(fv.heap_index()) {
                    HeapObj::Func(f) => *f,
                    HeapObj::Closure { func, upvalues, .. } if upvalues.is_empty() => *func,
                    _ => return None,
                };
                if self.func(f as usize).lexical_this {
                    return None;
                }
                proto_method = Some(crate::codegen::ProtoMethodGuard {
                    hops: hops.0[..n].to_vec(),
                    holder_vals_ptr: hvals,
                    holder_slot: slot,
                    fn_bits: fv.bits(),
                });
                (f, None, fv.bits(), None)
            }
            (_, Some(slot)) => {
                // The own property must be a plain data slot (an accessor would
                // have to RUN, not be called) holding a closure with no
                // captures — an upvalue read has no frame to resolve against in
                // an inlined body.
                let (fv, is_data) = match self.heap.get(ridx) {
                    HeapObj::Object(m) => (m.val_at(slot), !m.attr_at(slot).accessor),
                    _ => return None,
                };
                if !is_data || !fv.is_heap() {
                    return None;
                }
                let f = match self.heap.get(fv.heap_index()) {
                    HeapObj::Func(f) => *f,
                    HeapObj::Closure { func, upvalues, .. } if upvalues.is_empty() => *func,
                    _ => return None,
                };
                // An ARROW must not be inlined here. `HeapObj::Closure` carries
                // the arrow's captured `this_val`, and this match drops it — the
                // spliced body would then run with reg 0 = the RECEIVER, which is
                // exactly the binding `lexical_this` exists to suppress. For
                // `function Maker(){ this.f=111; this.o={f:3, m:()=>this.f} }`
                // the inlined `o.m()` returned 3 where the interpreter and node
                // return 111 — a silent wrong answer at default thresholds, and
                // an ordinary shape (an arrow stored as an object method).
                //
                // `upvalues.is_empty()` does NOT screen them out: an arrow that
                // captures only `this` has no upvalues at all.
                if self.func(f as usize).lexical_this {
                    return None;
                }
                (f, Some((slot as u32, fv.bits())), fv.bits(), None)
            }
        };
        let callee = self.func(fid as usize);
        // Outer body admits `super.m()` (Stage 3); super targets do not.
        let body_len = Self::method_inline_body_ok(
            callee,
            true,
            false,
            allow_global_methods && method_slot.is_some(),
        )?;
        // Restore the old internal representation only inside this guarded
        // inline plan: an adjacent zero-arg `SuperGet; CallWithThis` has no
        // intervening observable work, and its exact holder Value is guarded
        // by the existing SuperInline record. Runtime bytecode stays split and
        // therefore preserves Get-before-arguments for every non-inlined path.
        let (body, captured_super_sites) =
            Self::mi_normalize_captured_super_calls(&callee.code[..body_len]);
        let has_direct_global = body.iter().any(|i| {
            matches!(
                i,
                Instr::LoadGlobal { .. }
                    | Instr::LoadGlobalOrUndefined { .. }
                    | Instr::StoreGlobal { .. }
                    | Instr::StoreGlobalStrict { .. }
            )
        });
        if has_direct_global {
            // Narrow v1: an exact own-data method in the root/main realm, with
            // no inherited dynamic EvalScope. Its raw slots share the caller's
            // r12 table. Any other realm/environment must perform a real call.
            let (_, callee_bits) = method_slot?;
            let callee_v = Value::from_bits(callee_bits);
            if !shape_guardable
                || self.current_realm_id().is_some()
                || self.get_function_realm(callee_v) != 0
                // The VM's immutable-JIT boundary (with each runtime kind's
                // off switch); an inherited EvalScope is refused just below.
                || !self.jit_func_eligible(fid)
                || self.closure_eval_scope.contains_key(&callee_v.heap_index())
                || self.global_route_epoch != 0
                || body.iter().any(|i| {
                    matches!(
                        i,
                        Instr::SuperMethod { .. }
                            | Instr::SuperGet { .. }
                            | Instr::SuperSet { .. }
                            | Instr::SuperBase { .. }
                    )
                })
            {
                return None;
            }
            if !body.iter().all(|i| match *i {
                Instr::LoadGlobal { idx, .. } | Instr::LoadGlobalOrUndefined { idx, .. } => {
                    self.global_slot_directly_routable(idx)
                }
                Instr::StoreGlobal { idx, .. } | Instr::StoreGlobalStrict { idx, .. } => {
                    self.global_store_slot_directly_routable(idx)
                }
                _ => true,
            }) {
                return None;
            }
        }
        let field_slots = self.mi_bake_fields(ridx, &body, &callee.string_constants)?;
        let consts = Self::mi_bake_consts(&callee.constants, &body);
        // ── bake each `super.m()` in the body (Stage 3) ──
        let super_win = reg_window + callee.reg_count;
        let mut supers = rustc_hash::FxHashMap::default();
        let mut super_kinds: rustc_hash::FxHashMap<usize, rustc_hash::FxHashMap<u32, (u32, bool)>> =
            rustc_hash::FxHashMap::default();
        let mut max_super_regs = 0u16;
        for (bi, instr) in body.iter().enumerate() {
            if let Instr::SuperMethod {
                home_class_id,
                name: sname,
                argc: sargc,
                ..
            } = *instr
            {
                if sargc != 0 {
                    return None; // v1: 0-arg super only
                }
                let skey = &callee.string_constants[sname as usize];
                let lookup_bi = captured_super_sites.get(&bi).copied().unwrap_or(bi);
                let sr = self.ic_super_method_baked(fid, lookup_bi, home_class_id, skey)?;
                let scallee = self.func(sr.fid as usize);
                // Super target must be inlinable AND have NO nested super (v1).
                let sblen = Self::method_inline_body_ok(scallee, false, false, false)?;
                let sbody: Vec<Instr> = scallee.code[..sblen].to_vec();
                let sfields = self.mi_bake_fields(ridx, &sbody, &scallee.string_constants)?;
                let sconsts = Self::mi_bake_consts(&scallee.constants, &sbody);
                if let Some(k) = self.mi_field_kinds(ridx, &sfields) {
                    super_kinds.insert(bi, k);
                }
                max_super_regs = max_super_regs.max(scallee.reg_count);
                supers.insert(
                    bi,
                    crate::codegen::SuperInline {
                        epoch_val: self.mi_class_epoch,
                        hops: sr.hops,
                        holder_vals_ptr: sr.holder_vals_ptr,
                        holder_slot: sr.holder_slot,
                        fn_bits: sr.fn_bits,
                        field_slots: sfields,
                        consts: sconsts,
                        body: sbody,
                        callee_reg_count: scallee.reg_count,
                        win_off: super_win,
                    },
                );
            }
        }
        let win_top = if supers.is_empty() {
            reg_window + callee.reg_count
        } else {
            super_win + max_super_regs
        };
        let recv_ver = self.heap.version_of(ridx);
        let typed_lane = self.mi_plan_lane(
            func_id,
            ip,
            "method",
            ridx,
            &body,
            &supers,
            &super_kinds,
            &field_slots,
            &consts,
            vals_ptr,
            callee.reg_count,
            callee.param_count,
            argc,
            arg_base,
        );
        if has_direct_global && typed_lane.is_none() {
            // The boxed method emitter performs writes in source order and may
            // deopt later. Transactional global bodies are legal only when the
            // typed scheduler proved and buffered the entire closed body.
            return None;
        }
        Some((
            crate::codegen::MethodInlineShape {
                method_slot,
                proto_method,
                own_acc: None,
                recv_bits: recv.bits(),
                recv_ver,
                captured_callee_bits: Some(captured_callee_bits),
                class_method,
                class_epoch: class_method.map(|_| self.class_proto_epoch),
                vals_ptr,
                field_slots,
                callee_reg_count: callee.reg_count,
                param_count: callee.param_count,
                body,
                consts,
                supers,
                typed_lane,
            },
            win_top,
        ))
    }

    /// W19 (MI-LANE): schedule this arm's body register-resident, or return
    /// `None` (with a JITLOG reason under `ZIPP_JITLOG`) to keep the boxed
    /// `emit_mi_body` emission byte-identical. Fail-closed at every step.
    #[cfg(jit_native)]
    #[allow(clippy::too_many_arguments)]
    fn mi_plan_lane(
        &self,
        func_id: u32,
        ip: usize,
        kind: &str,
        ridx: u32,
        body: &[Instr],
        supers: &rustc_hash::FxHashMap<usize, crate::codegen::SuperInline>,
        super_kinds: &rustc_hash::FxHashMap<usize, rustc_hash::FxHashMap<u32, (u32, bool)>>,
        field_slots: &rustc_hash::FxHashMap<u32, u32>,
        consts: &rustc_hash::FxHashMap<u32, u64>,
        vals_ptr: u64,
        callee_reg_count: u16,
        param_count: u16,
        argc: u16,
        arg_base: u16,
    ) -> Option<crate::codegen::TypedLanePlan> {
        if !crate::codegen::mi_lane_enabled() {
            return None;
        }
        let log = crate::jitlog_enabled();
        let fields = match self.mi_field_kinds(ridx, field_slots) {
            Some(f) => f,
            None => {
                if log {
                    eprintln!("[mi] fn{func_id}@{ip} {kind} lane=DECLINED(field-not-number)");
                }
                return None;
            }
        };
        let has_direct_global = body.iter().any(|i| {
            matches!(
                i,
                Instr::LoadGlobal { .. }
                    | Instr::LoadGlobalOrUndefined { .. }
                    | Instr::StoreGlobal { .. }
                    | Instr::StoreGlobalStrict { .. }
            )
        });
        let global_route_guard = has_direct_global.then_some(self.global_route_epoch);
        match crate::codegen::build_mi_lane(
            body,
            supers,
            &fields,
            super_kinds,
            consts,
            vals_ptr,
            callee_reg_count,
            param_count,
            argc,
            arg_base,
            global_route_guard,
        ) {
            Ok(lane) => {
                if log {
                    eprintln!(
                        "[mi] fn{func_id}@{ip} {kind} LANE (ops={} guards={})",
                        lane.n_ops, lane.n_guards
                    );
                }
                Some(lane)
            }
            Err(reason) => {
                if log {
                    eprintln!("[mi] fn{func_id}@{ip} {kind} lane=DECLINED({reason})");
                }
                None
            }
        }
    }

    /// Build one receiver arm for an ACCESSOR (getter/setter) inline (Stage 5):
    /// validate `recv` is a plain class instance with no own-shadow of `name`,
    /// resolve its TRIVIAL class getter/setter, bake the per-receiver guards +
    /// field slot(s). v1: NO super (Tri/Hex super-accessors decline → helper).
    /// zipp resolves class accessors via the class id (prototype reassignment
    /// ignored — verified JIT==NOJIT, model limit), so the receiver identity +
    /// version guard alone matches the interpreter (like methods; no class-version
    /// guard, and class redefinition keeps the old instance's old accessor).
    #[cfg(jit_native)]
    pub(crate) fn build_accessor_shape(
        &self,
        func_id: u32,
        ip: usize,
        recv: Value,
        name: &str,
        reg_window: u16,
        is_setter: bool,
    ) -> Option<(crate::codegen::MethodInlineShape, u16)> {
        use crate::heap::HeapObj;
        let ridx = recv.heap_index();
        if !self.ic_obj_ok(ridx) {
            return None;
        }
        let (recv_class, vals_ptr, own_slot) = match self.heap.get(ridx) {
            HeapObj::Object(m) if !m.is_ctor => (m.class, m.vals_ptr_raw() as u64, m.pos(name)),
            _ => return None,
        };
        // Resolution splits on whether the receiver carries an OWN property of
        // this name.
        //
        //  * NONE -- the accessor is the receiver's CLASS's; the class resolvers
        //    hand back its fid. Unchanged, and still the only arm when a
        //    receiver has no own slot (G3b's "the recv-version guard catches a
        //    LATER own-add" reasoning is untouched).
        //  * SOME -- W20 (M2). An own DATA property SHADOWS a class accessor and
        //    still declines, exactly as G3b did. An own ACCESSOR *is* the
        //    accessor being read, and G3b declined that too, because an own
        //    accessor is an own property of that name: the twin of the defect
        //    B74/B78 fixed on `build_method_shape`. `Object.defineProperty(o,
        //    "v", {get})` is how most accessors in the wild are installed, and
        //    the identical getter body measured 3.8x (PGO) / 5.9x (stock)
        //    slower installed that way than on an ES class.
        let (fid, own_acc) = match own_slot {
            None => {
                let c = recv_class?;
                let fid = if is_setter {
                    self.ic_class_setter_fid(func_id, ip, c)?
                } else {
                    self.ic_class_getter_fid(func_id, ip, c)?
                };
                (fid, None)
            }
            Some(slot) => {
                if !own_accessor_inline_enabled() {
                    return None;
                }
                let m = match self.heap.get(ridx) {
                    HeapObj::Object(m) => m,
                    _ => return None,
                };
                let a = m.attr_at(slot);
                if !a.accessor {
                    // An own DATA property shadows the accessor -> G3b, unchanged.
                    return None;
                }
                // A getter lives in `vals[slot]`; a setter in `attrs[slot].setter`.
                // A getter-only accessor WRITTEN to (or a setter-only one read)
                // finds UNDEFINED here, `ic_plain_fn` rejects it, and the site
                // stays on the helper -- which throws in strict mode / answers
                // undefined exactly as the interpreter does.
                let (f, addr) = if is_setter {
                    (a.setter, m.setter_ref(slot) as *const Value as u64)
                } else {
                    (
                        m.val_at(slot),
                        vals_ptr + (slot * std::mem::size_of::<Value>()) as u64,
                    )
                };
                // A `defineProperty` accessor is an ARBITRARY function, unlike a
                // class accessor. `ic_plain_fn` is the same screen the
                // interpreter's own accessor path applies (rejects a
                // non-callable, a generator, an async fn); `method_inline_body_ok`
                // below rejects a body that reads an upvalue, `arguments` or a
                // rest parameter; and an ARROW is rejected here, because its
                // `this` is lexical and binding it to the receiver would be a
                // silent wrong answer (`build_method_shape` makes the same check
                // for the same reason).
                let (fid, _closure) = self.ic_plain_fn(f)?;
                if self.func(fid as usize).lexical_this {
                    return None;
                }
                // A class setter always has exactly one formal; a
                // `defineProperty` one need not. The emitter binds the incoming
                // value to window reg 1 unconditionally, so with 0 formals reg 1
                // is a LOCAL that must start undefined -- the same gate the
                // super-setter arm below applies, for the same reason.
                if is_setter && self.func(fid as usize).param_count != 1 {
                    return None;
                }
                (fid, Some((addr, f.bits())))
            }
        };
        let callee = self.func(fid as usize);
        // A GETTER body may read `super.v` (Stage 6) and a SETTER body may end
        // in `super.v = x` (Stage 7) — `method_inline_body_ok` holds the
        // per-op rules (the SuperSet is effectful, so last-op-only, and gated
        // on allow_setprop). A setter body may equally still end in its own
        // SetProp{obj:0} store (allow_setprop=is_setter).
        let body_len = Self::method_inline_body_ok(callee, true, is_setter, false)?;
        let body: Vec<Instr> = callee.code[..body_len].to_vec();
        let field_slots = self.mi_bake_fields(ridx, &body, &callee.string_constants)?;
        let consts = Self::mi_bake_consts(&callee.constants, &body);
        // ── bake each `super.v` read / `super.v = x` write in the body ──
        // Identical in shape to `build_method_shape`'s `super.m()` loop: the
        // resolved parent accessor runs over a sub-window with the SAME
        // receiver, so `mi_bake_fields` resolves its `this.<field>` against the
        // same instance. The two directions differ ONLY in the resolver — a
        // getter lives in the holder's `vals[slot]`, a setter in
        // `attrs[slot].setter` — and each resolver bakes the address its own
        // re-check must read (see `ic_super_setter_baked`).
        let super_win = reg_window + callee.reg_count;
        let mut supers = rustc_hash::FxHashMap::default();
        let mut super_kinds: rustc_hash::FxHashMap<usize, rustc_hash::FxHashMap<u32, (u32, bool)>> =
            rustc_hash::FxHashMap::default();
        let mut max_super_regs = 0u16;
        for (bi, instr) in body.iter().enumerate() {
            let (sr, sname, is_store) = match *instr {
                Instr::SuperGet {
                    home_class_id,
                    name: sname,
                    ..
                } => {
                    let skey = &callee.string_constants[sname as usize];
                    (
                        self.ic_super_getter_baked(fid, bi, home_class_id, skey)?,
                        sname,
                        false,
                    )
                }
                Instr::SuperSet {
                    home_class_id,
                    name: sname,
                    ..
                } => {
                    let skey = &callee.string_constants[sname as usize];
                    (
                        self.ic_super_setter_baked(fid, bi, home_class_id, skey)?,
                        sname,
                        true,
                    )
                }
                _ => continue,
            };
            let _ = sname;
            let scallee = self.func(sr.fid as usize);
            // The parent accessor must itself be inlinable with NO nested
            // super. A parent SETTER ends in its `this.<field> = x` store
            // (allow_setprop), a parent GETTER performs no store.
            //
            // A class-syntax setter always has exactly one formal, but a
            // `defineProperty`-installed one is an arbitrary function — and the
            // emitter binds the value to sub-window reg 1 unconditionally. With
            // 0 formals reg 1 is a LOCAL, which must start undefined, not hold
            // the value; require exactly the one-param shape instead of
            // special-casing it.
            if is_store && scallee.param_count != 1 {
                return None;
            }
            let sblen = Self::method_inline_body_ok(scallee, false, is_store, false)?;
            let sbody: Vec<Instr> = scallee.code[..sblen].to_vec();
            let sfields = self.mi_bake_fields(ridx, &sbody, &scallee.string_constants)?;
            let sconsts = Self::mi_bake_consts(&scallee.constants, &sbody);
            if let Some(k) = self.mi_field_kinds(ridx, &sfields) {
                super_kinds.insert(bi, k);
            }
            max_super_regs = max_super_regs.max(scallee.reg_count);
            supers.insert(
                bi,
                crate::codegen::SuperInline {
                    epoch_val: self.mi_class_epoch,
                    hops: sr.hops,
                    holder_vals_ptr: sr.holder_vals_ptr,
                    holder_slot: sr.holder_slot,
                    fn_bits: sr.fn_bits,
                    field_slots: sfields,
                    consts: sconsts,
                    body: sbody,
                    callee_reg_count: scallee.reg_count,
                    win_off: super_win,
                },
            );
        }
        let win_top = if supers.is_empty() {
            reg_window + callee.reg_count
        } else {
            super_win + max_super_regs
        };
        let recv_ver = self.heap.version_of(ridx);
        // W19 (MI-LANE): GETTERS only. A setter's body ends in the store the
        // v1 gate excludes (`build_mi_lane` would decline anyway), and a
        // setter's value is bound to sub-window reg 1 rather than read from an
        // argument slot — so `param_count > 0` must never reach `ParamLoad`
        // here, which reads `arg_base + i` with `arg_base = 0` at this site.
        let typed_lane = if is_setter || callee.param_count != 0 {
            None
        } else {
            self.mi_plan_lane(
                func_id,
                ip,
                "getter",
                ridx,
                &body,
                &supers,
                &super_kinds,
                &field_slots,
                &consts,
                vals_ptr,
                callee.reg_count,
                0,
                0,
                0,
            )
        };
        Some((
            crate::codegen::MethodInlineShape {
                method_slot: None,
                proto_method: None,
                own_acc,
                recv_bits: recv.bits(),
                recv_ver,
                captured_callee_bits: None,
                class_method: None,
                class_epoch: own_acc.is_none().then_some(self.class_proto_epoch),
                vals_ptr,
                field_slots,
                callee_reg_count: callee.reg_count,
                param_count: callee.param_count,
                body,
                consts,
                supers,
                typed_lane,
            },
            win_top,
        ))
    }

    /// Resolve every `this.<field>` (GetProp/SetProp `obj:0`) in `body` to the
    /// live receiver's own DATA slot (a store also requires it be WRITABLE).
    /// `None` if any field is missing / an accessor / (store) non-writable / the
    /// receiver isn't a plain Object (decline the inline).
    #[cfg(jit_native)]
    pub(crate) fn mi_bake_fields(
        &self,
        ridx: u32,
        body: &[Instr],
        strconsts: &[String],
    ) -> Option<rustc_hash::FxHashMap<u32, u32>> {
        let m = match self.heap.get(ridx) {
            crate::heap::HeapObj::Object(m) => m,
            _ => return None,
        };
        let mut fs = rustc_hash::FxHashMap::default();
        for instr in body {
            // GetProp{obj:0} reads need a non-accessor slot; SetProp{obj:0} (a
            // setter's store) needs a non-accessor WRITABLE slot.
            let (fname, need_writable) = match *instr {
                Instr::GetProp {
                    obj: 0,
                    name: fname,
                    ..
                } => (fname, false),
                Instr::SetProp {
                    obj: 0,
                    name: fname,
                    ..
                } => (fname, true),
                _ => continue,
            };
            let fkey = &strconsts[fname as usize];
            match m.pos(fkey) {
                Some(s) if !m.attr_at(s).accessor && (!need_writable || m.attr_at(s).writable) => {
                    fs.insert(fname, s as u32);
                }
                _ => return None,
            }
        }
        Some(fs)
    }

    /// W19 (MI-LANE): pair each baked `this.<field>` slot with the live
    /// REPRESENTATION of the value it holds — `true` = Int-tagged, `false` = a
    /// boxed double. The lane emits the matching tag guard, so a slot that is
    /// re-typed after compile misses and re-runs the call through the helper
    /// (slower, never wrong).
    ///
    /// `None` if any admitted field holds a NON-number: the lane has no
    /// representation for it, and emitting a numeric guard that can never pass
    /// would turn every call at this arm into a guaranteed fallback.
    #[cfg(jit_native)]
    fn mi_field_kinds(
        &self,
        ridx: u32,
        slots: &rustc_hash::FxHashMap<u32, u32>,
    ) -> Option<rustc_hash::FxHashMap<u32, (u32, bool)>> {
        let m = match self.heap.get(ridx) {
            crate::heap::HeapObj::Object(m) => m,
            _ => return None,
        };
        let mut out = rustc_hash::FxHashMap::default();
        for (&name, &slot) in slots.iter() {
            let v = *m.val_get_ref(slot as usize)?;
            if !v.is_number() {
                return None;
            }
            out.insert(name, (slot, v.is_int()));
        }
        Some(out)
    }

    /// Pre-resolve the numeric-constant bits a body's `LoadConst` ops read.
    #[cfg(jit_native)]
    pub(crate) fn mi_bake_consts(
        consts: &[Value],
        body: &[Instr],
    ) -> rustc_hash::FxHashMap<u32, u64> {
        let mut c = rustc_hash::FxHashMap::default();
        for instr in body {
            if let Instr::LoadConst { idx, .. } = *instr {
                if let Some(v) = consts.get(idx as usize) {
                    c.insert(idx, v.bits());
                }
            }
        }
        c
    }

    /// Is the register a `SuperBase` at `at` writes unread by every LATER op in
    /// `body`, except as the `base` field of a `Super*` op?
    ///
    /// `emit_mi_body` drops `SuperBase` — the inlined `SuperMethod`/`SuperGet`/
    /// `SuperSet` arms resolve through their baked plan and never dereference
    /// `base`, so the capture has no inlined consumer. This is the proof
    /// obligation for that: it enumerates the reads of exactly the ops
    /// [`Self::method_inline_body_ok`] admits, with the `base` fields left out on
    /// purpose, and anything it does not recognise counts as a read. So growing
    /// that whitelist without revisiting this makes the body DECLINE, never
    /// silently read a register the emitter left stale.
    #[cfg(jit_native)]
    fn mi_super_base_dst_dead(body: &[Instr], at: usize, dst: u16) -> bool {
        use crate::bytecode::Instr as I;
        for instr in &body[(at + 1).min(body.len())..] {
            let reads_dst = match *instr {
                I::LoadInt { .. } | I::LoadBool { .. } | I::LoadConst { .. } => false,
                I::Move { src, .. } => src == dst,
                I::GetProp { obj, .. } => obj == dst,
                I::Add { a, b, .. }
                | I::Sub { a, b, .. }
                | I::Mul { a, b, .. }
                | I::Div { a, b, .. }
                | I::Mod { a, b, .. }
                | I::Bitwise { a, b, .. } => a == dst || b == dst,
                I::AddInt { a, .. } | I::Neg { a, .. } => a == dst,
                // `base` is deliberately NOT compared: the inlined emission
                // ignores it. The argument window is a real read.
                I::SuperMethod { arg_base, argc, .. } => (0..argc).any(|k| arg_base + k == dst),
                I::SuperGet { .. } => false,
                I::SuperSet { val, .. } => val == dst,
                // A second capture in the same body may reuse the temp; it writes,
                // and reads nothing.
                I::SuperBase { .. } => false,
                I::SetProp { obj, val, .. } => obj == dst || val == dst,
                I::Return { src } => src == dst,
                I::ReturnUndefined => false,
                _ => true,
            };
            if reads_dst {
                return false;
            }
        }
        true
    }

    /// Convert the compiler's spec-order zero-arg super-call pair into the
    /// sealed legacy shape consumed by the existing inline scheduler. This is
    /// plan-local only: the original bytecode and every fallback keep the exact
    /// captured callable. `sites[normalized_ip]` records the original SuperGet
    /// ip whose IC owns the live holder/Value proof.
    #[cfg(jit_native)]
    fn mi_normalize_captured_super_calls(
        body: &[Instr],
    ) -> (Vec<Instr>, rustc_hash::FxHashMap<usize, usize>) {
        let mut out = Vec::with_capacity(body.len());
        let mut sites = rustc_hash::FxHashMap::default();
        let mut ip = 0usize;
        while ip < body.len() {
            if let (
                Instr::SuperGet {
                    dst: callee,
                    home_class_id,
                    name,
                },
                Some(Instr::CallWithThis {
                    dst,
                    callee: call_callee,
                    this_v: 0,
                    arg_base,
                    argc: 0,
                    ..
                }),
            ) = (body[ip].clone(), body.get(ip + 1))
            {
                // (`SuperMethod`'s name is 16 bits: a later string constant
                // keeps the pair as it is.)
                if let (true, Ok(name)) = (callee == *call_callee, u16::try_from(name)) {
                    let normalized_ip = out.len();
                    out.push(Instr::SuperMethod {
                        dst: *dst,
                        base: callee,
                        home_class_id,
                        name,
                        arg_base: *arg_base,
                        argc: 0,
                    });
                    sites.insert(normalized_ip, ip);
                    ip += 2;
                    continue;
                }
            }
            out.push(body[ip].clone());
            ip += 1;
        }
        (out, sites)
    }

    /// Trivial-method body scan for the Q7 in-region emitter. Returns the body
    /// length (ops up to and incl. the first `Return`/`ReturnUndefined`), or
    /// `None` to decline. `allow_super` admits `SuperMethod` (the outer body); a
    /// super TARGET is scanned with `allow_super=false` (v1 has no nested super).
    #[cfg(jit_native)]
    pub(crate) fn method_inline_body_ok(
        p: &crate::bytecode::FuncProto,
        allow_super: bool,
        allow_setprop: bool,
        allow_globals: bool,
    ) -> Option<usize> {
        use crate::bytecode::Instr as I;
        if p.is_generator || p.is_async {
            return None;
        }
        if p.rest_reg.is_some() || p.arguments_reg.is_some() {
            return None;
        }
        // Bound the scratch window (≤16, matching the leaf inliner's headroom).
        if p.reg_count > 16 {
            return None;
        }
        let code = &p.code;
        let term = code
            .iter()
            .position(|i| matches!(i, I::Return { .. } | I::ReturnUndefined))?;
        for (ix, instr) in code[..term].iter().enumerate() {
            match *instr {
                I::LoadInt { .. } | I::LoadBool { .. } | I::Move { .. } => {}
                I::LoadConst { idx, .. } => match p.constants.get(idx as usize) {
                    Some(c) if c.is_number() => {}
                    _ => return None,
                },
                I::LoadGlobal { .. } | I::LoadGlobalOrUndefined { .. } if allow_globals => {}
                I::StoreGlobal { .. } | I::StoreGlobalStrict { .. } if allow_globals => {}
                I::GetProp { obj: 0, .. } => {}
                I::Add { .. }
                | I::Sub { .. }
                | I::Mul { .. }
                | I::Div { .. }
                | I::Mod { .. }
                | I::AddInt { .. }
                | I::Neg { .. }
                | I::Bitwise { .. } => {}
                // `super.m()` admitted only in the outer body (Stage 3); the
                // resolved super target is re-scanned with allow_super=false.
                I::SuperMethod { .. } if allow_super => {}
                // Spec-order form of the same zero-arg call. The planner turns
                // this exact adjacent pair into a synthetic SuperMethod in its
                // private body copy, retaining the original SuperGet ip for IC
                // resolution. No args/intervening op means the holder cannot be
                // observably changed between capture and call.
                I::CallWithThis {
                    callee,
                    this_v: 0,
                    argc: 0,
                    ..
                } if allow_super
                    && ix > 0
                    && matches!(
                        code[ix - 1],
                        I::SuperGet { dst, .. } if dst == callee
                    ) => {}
                // `GetSuperBase` — the base capture the compiler plants ahead of
                // every `super.m()` and `super.x = v`, because
                // MakeSuperPropertyReference must read the home object's
                // [[Prototype]] BEFORE the argument list / RHS runs. The inlined
                // Super* arms resolve through their BAKED plan (class epoch +
                // per-hop versions + a holder-slot re-read) and never read `base`,
                // so the register this writes is dead in an inlined body and
                // `emit_mi_body` drops the op. `mi_super_base_dst_dead` PROVES
                // that instead of assuming it: a future admitted op that reads the
                // register declines here rather than silently reading a stale slot.
                //
                // Its absence was a 6x regression. `SuperBase` arrived with the
                // MakeSuperPropertyReference ordering fix; the off-frame evaluator
                // (`method_body_inlinable_scan`) was taught the op and this scan
                // was not, so EVERY `super`-using method body declined here. That
                // took class-prototype-hot's 32M polymorphic `objs[i&3].area()`
                // calls off the native inline path and onto two nested frame calls
                // — 3.1ns -> 56ns per call, and the row from 1.27x to 7.99x.
                I::SuperBase { dst, .. }
                    if allow_super && Self::mi_super_base_dst_dead(&code[..term], ix, dst) => {}
                // `super.v` READ inside a class getter (Stage 6), under the same
                // rule: outer body only, and the resolved super getter is
                // re-scanned with the flag off so there is no nested super.
                I::SuperGet { .. } if allow_super => {}
                // `super.v = x` inside a class SETTER (Stage 7). Effectful — the
                // parent setter's body commits a store — so it obeys the same
                // last-op rule as the plain `this.<field> = val` store below: no
                // later op may bail after the effect commits. Gated on
                // allow_setprop too, so a GETTER body writing `super.v` (legal,
                // bizarre) stays on the helper.
                I::SuperSet { .. } if allow_super && allow_setprop && ix + 1 == term => {}
                // A setter's `this.<field> = val` store (Stage 5): the body's ONLY
                // effect, so it must be the LAST op before the terminator (no later
                // op can decline AFTER the store commits — the no-deopt-after-effect
                // rule). emit_mi_body handles `obj: 0` only.
                I::SetProp { obj: 0, .. } if allow_setprop && ix + 1 == term => {}
                // Rejects SuperGet/SuperSet/MathOp/GetIndex/non-last-SetProp/calls.
                _ => return None,
            }
        }
        Some(term + 1)
    }

    /// Would growing `self.regs` to `needed` slots exceed the pinned capacity?
    /// (Interpreter-only builds: never — there is no pinned native pointer to
    /// protect, so the Vec may grow/reallocate freely.)
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn regs_would_overflow(&mut self, needed: usize) -> bool {
        if self.reg_capacity != 0 && needed > self.reg_capacity {
            return true;
        }
        #[cfg(feature = "instrument")]
        if needed > self.regs.capacity() {
            let projected = needed.max(self.regs.capacity().saturating_mul(2));
            let growth = projected
                .saturating_sub(self.regs.capacity())
                .saturating_mul(std::mem::size_of::<Value>());
            if self.instrument_preflight_heap_growth(growth).is_err() {
                return true;
            }
        }
        false
    }

    /// The pinned register-file capacity (slots) for the Q4 leaf-inline headroom
    /// check in `jit_regs_fits`. The reserved capacity never changes after
    /// `reserve_jit_regs`, so a scratch window inside it can't trigger a realloc.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn reg_capacity_pub(&self) -> usize {
        self.reg_capacity
    }
    #[cfg(not(jit_native))]
    #[inline]
    pub(crate) fn regs_would_overflow(&mut self, needed: usize) -> bool {
        #[cfg(feature = "instrument")]
        if needed > self.regs.capacity() {
            let projected = needed.max(self.regs.capacity().saturating_mul(2));
            let growth = projected
                .saturating_sub(self.regs.capacity())
                .saturating_mul(std::mem::size_of::<Value>());
            if self.instrument_preflight_heap_growth(growth).is_err() {
                return true;
            }
        }
        // Without the instrument feature there is no growth budget to consult
        // on this tier-less build; the parameter still names the contract.
        #[cfg(not(feature = "instrument"))]
        let _ = needed;
        false
    }

    /// Raise the initialized-slots high-water mark to `needed` after a frame
    /// window has been pushed. Only the native self-call path reads `regs_hw`
    /// (to expose an already-initialized window with `set_len` instead of a
    /// zero-filling `resize`), so on an interpreter-only build — no JIT feature,
    /// or any target that is not x86-64 — this is a no-op and the field does not
    /// exist at all.
    #[cfg(jit_native)]
    #[inline]
    pub(crate) fn bump_regs_hw(&mut self, needed: usize) {
        debug_assert!(needed <= self.regs.initialized_len());
        if needed > self.regs_hw {
            self.regs_hw = needed;
        }
    }

    #[cfg(not(jit_native))]
    #[inline]
    pub(crate) fn bump_regs_hw(&mut self, _needed: usize) {}
}

/// Offset every REGISTER operand of a leaf-body instruction by `off`, so a
/// spliced inner body occupies a window above the wrapper's own registers and the
/// two can never alias. Returns `None` for anything outside the leaf subset —
/// that is a decline, never a silent mis-shift, because a missed operand would be
/// a wrong-register read.
///
/// Non-register fields are copied through, EXCEPT a `LoadConst` pool index,
/// which is biased by `const_off`: the spliced body's constants come from the
/// INNER function's pool, and the plan's single `consts` map is keyed by index,
/// so the two pools have to be given disjoint key ranges. Getting this wrong is
/// silent — the emitter falls back to zero bits, the op bails, and the call just
/// re-runs in the interpreter. `arg_base` IS a register (a window base).
#[cfg(jit_native)]
fn shift_leaf_regs(i: &Instr, off: u16, const_off: u32) -> Option<Instr> {
    let s = |r: u16| r + off;
    let c = |i: u32| i + const_off;
    Some(match *i {
        Instr::LoadInt { dst, val } => Instr::LoadInt { dst: s(dst), val },
        Instr::LoadConst { dst, idx } => Instr::LoadConst {
            dst: s(dst),
            idx: c(idx),
        },
        Instr::LoadBool { dst, val } => Instr::LoadBool { dst: s(dst), val },
        Instr::LoadNull { dst } => Instr::LoadNull { dst: s(dst) },
        Instr::LoadUndefined { dst } => Instr::LoadUndefined { dst: s(dst) },
        Instr::Not { dst, a } => Instr::Not { dst: s(dst), a: s(a) },
        Instr::TypeOfIs { dst, a, code, neg } => Instr::TypeOfIs {
            dst: s(dst),
            a: s(a),
            code,
            neg,
        },
        Instr::Move { dst, src } => Instr::Move {
            dst: s(dst),
            src: s(src),
        },
        Instr::LoadGlobal { dst, idx } => Instr::LoadGlobal { dst: s(dst), idx },
        Instr::StoreGlobal { idx, src } => Instr::StoreGlobal { idx, src: s(src) },
        Instr::StoreGlobalStrict { idx, src } => Instr::StoreGlobalStrict { idx, src: s(src) },
        Instr::StoreGlobalResolved { idx, src } => Instr::StoreGlobalResolved { idx, src: s(src) },
        Instr::Add { dst, a, b } => Instr::Add {
            dst: s(dst),
            a: s(a),
            b: s(b),
        },
        Instr::AddRightPair {
            dst,
            a,
            b,
            c: r,
            in_place,
        } => Instr::AddRightPair {
            dst: s(dst),
            a: s(a),
            b: s(b),
            c: s(r),
            in_place,
        },
        Instr::Pad2Concat { dst, src, zero } => Instr::Pad2Concat {
            dst: s(dst),
            src: s(src),
            zero,
        },
        Instr::Pad2Conditional { dst, src } => Instr::Pad2Conditional {
            dst: s(dst),
            src: s(src),
        },
        Instr::Sub { dst, a, b } => Instr::Sub {
            dst: s(dst),
            a: s(a),
            b: s(b),
        },
        Instr::Mul { dst, a, b } => Instr::Mul {
            dst: s(dst),
            a: s(a),
            b: s(b),
        },
        Instr::Div { dst, a, b } => Instr::Div {
            dst: s(dst),
            a: s(a),
            b: s(b),
        },
        Instr::Mod { dst, a, b } => Instr::Mod {
            dst: s(dst),
            a: s(a),
            b: s(b),
        },
        Instr::AddInt { dst, a, imm, upd } => Instr::AddInt {
            dst: s(dst),
            a: s(a),
            imm,
            upd,
        },
        Instr::Neg { dst, a } => Instr::Neg {
            dst: s(dst),
            a: s(a),
        },
        Instr::Bitwise { dst, a, b, op } => Instr::Bitwise {
            dst: s(dst),
            a: s(a),
            b: s(b),
            op,
        },
        Instr::Eq { dst, a, b } => Instr::Eq {
            dst: s(dst),
            a: s(a),
            b: s(b),
        },
        Instr::Ne { dst, a, b } => Instr::Ne {
            dst: s(dst),
            a: s(a),
            b: s(b),
        },
        Instr::Lt { dst, a, b } => Instr::Lt {
            dst: s(dst),
            a: s(a),
            b: s(b),
        },
        Instr::Le { dst, a, b } => Instr::Le {
            dst: s(dst),
            a: s(a),
            b: s(b),
        },
        Instr::Gt { dst, a, b } => Instr::Gt {
            dst: s(dst),
            a: s(a),
            b: s(b),
        },
        Instr::Ge { dst, a, b } => Instr::Ge {
            dst: s(dst),
            a: s(a),
            b: s(b),
        },
        Instr::GetIndex { dst, obj, key } => Instr::GetIndex {
            dst: s(dst),
            obj: s(obj),
            key: s(key),
        },
        Instr::CallMethod {
            dst,
            obj,
            name,
            arg_base,
            argc,
        } => Instr::CallMethod {
            dst: s(dst),
            obj: s(obj),
            name,
            arg_base: s(arg_base),
            argc,
        },
        Instr::MathOp {
            dst,
            op,
            callee,
            this_v,
            arg_base,
            argc,
        } => Instr::MathOp {
            dst: s(dst),
            op,
            callee: if callee == crate::bytecode::NO_REG {
                callee
            } else {
                s(callee)
            },
            this_v: if callee == crate::bytecode::NO_REG {
                this_v
            } else {
                s(this_v)
            },
            arg_base: s(arg_base),
            argc,
        },
        Instr::UpvalGet { dst, idx } => Instr::UpvalGet { dst: s(dst), idx },
        Instr::UpvalSet { idx, src } => Instr::UpvalSet { idx, src: s(src) },
        _ => return None,
    })
}

/// W12 slot-guard def model: what register does this op define? `Some(None)` =
/// provably none, `Some(Some(r))` = exactly r, `None` = unmodelled (the
/// reaching-def scan declines, fail-closed). USES need no modelling here —
/// only defs can break the "callee register still holds slot g's value"
/// chain; helper calls the ops make cannot write caller registers.
#[cfg(jit_native)]
fn slot_guard_def(i: &Instr) -> Option<Option<u16>> {
    Some(match *i {
        Instr::LoadConst { dst, .. }
        | Instr::LoadInt { dst, .. }
        | Instr::LoadBool { dst, .. }
        | Instr::LoadNull { dst }
        | Instr::LoadUndefined { dst }
        | Instr::LoadGlobal { dst, .. }
        | Instr::LoadGlobalOrUndefined { dst, .. }
        | Instr::Move { dst, .. }
        | Instr::Add { dst, .. }
        | Instr::AddInt { dst, .. }
        | Instr::Sub { dst, .. }
        | Instr::Mul { dst, .. }
        | Instr::Div { dst, .. }
        | Instr::Mod { dst, .. }
        | Instr::Neg { dst, .. }
        | Instr::Bitwise { dst, .. }
        | Instr::Not { dst, .. }
        | Instr::TypeOf { dst, .. }
        | Instr::TypeOfIs { dst, .. }
        | Instr::TypeOfSame { dst, .. }
        | Instr::IsArray { dst, .. }
        | Instr::LenOf { dst, .. }
        | Instr::ForInKeys { dst, .. }
        | Instr::ForInLive { dst, .. }
        | Instr::GetIndex { dst, .. }
        | Instr::GetProp { dst, .. }
        | Instr::StrAppendInPlace { dst, .. }
        | Instr::StrAppendIndex { dst, .. }
        | Instr::AddRightPair { dst, .. }
        | Instr::Pad2Concat { dst, .. }
        | Instr::Pad2Conditional { dst, .. }
        | Instr::StrConcatChain { dst, .. }
        | Instr::Eq { dst, .. }
        | Instr::Ne { dst, .. }
        | Instr::Lt { dst, .. }
        | Instr::Le { dst, .. }
        | Instr::Gt { dst, .. }
        | Instr::Ge { dst, .. }
        | Instr::MathOp { dst, .. }
        | Instr::Call { dst, .. }
        | Instr::RegExpMethod { dst, .. }
        | Instr::RegExpLitProbe { dst, .. }
        | Instr::RegExpLitTest { dst, .. }
        | Instr::CallMethod { dst, .. }
        // The captured member-call form defines exactly `dst`, like `Call`;
        // without this arm a split `s.charCodeAt(a[i])` between a callee's
        // LoadGlobal and its Call read as "unmodelled-op-in-scan", the slot
        // guard declined, and the INT splice with it (parse-large-js's `mix`
        // loop fell from INT to MEM: 95ms -> 267ms).
        | Instr::CallWithThis { dst, .. }
        | Instr::UpvalGet { dst, .. }
        | Instr::CellGet { dst, .. } => Some(dst),
        Instr::StoreGlobal { .. }
        | Instr::StoreGlobalStrict { .. }
        | Instr::StoreGlobalResolved { .. }
        | Instr::SetProp { .. }
        | Instr::UpvalSet { .. }
        | Instr::CellSet { .. }
        | Instr::TailCall { .. }
        | Instr::Jump { .. }
        | Instr::JumpIfFalse { .. }
        | Instr::JumpIfTrue { .. }
        | Instr::JumpIfNotLt { .. }
        | Instr::JumpIfNotLe { .. }
        | Instr::Return { .. }
        | Instr::ReturnUndefined => None,
        _ => return None,
    })
}

env_off_switch! {
    #[cfg(jit_native)]
    fn call_result_str_pin_enabled() = "ZIPP_NO_CALL_RESULT_STR_PIN"
}
env_off_switch! {
    #[cfg(jit_native)]
    fn crosscall_enabled() = "ZIPP_NO_CROSSCALL"
}
env_off_switch! {
    #[cfg(jit_native)]
    fn poly_leaf_inline_enabled() = "ZIPP_NO_POLY_LEAF_INLINE"
}
env_off_switch! {
    #[cfg(jit_native)]
    fn method_inline_enabled() = "ZIPP_NO_METHOD_INLINE"
}

/// Prefix-sum of control-flow jump targets in `code` (`prefix[ip + 1] - prefix[ip]`
/// is nonzero iff some instruction in `code` targets `ip`), turning repeated
/// `(lo..=hi)` dominance gap checks from `O(code.len())` into `O(1)`.
#[cfg(jit_native)]
fn jump_target_prefix(code: &[Instr]) -> Vec<u32> {
    let n = code.len();
    let mut prefix = vec![0u32; n + 1];
    for ins in code {
        for t in slot_guard_jump_targets(ins) {
            let ti = t as usize;
            if ti < n {
                prefix[ti + 1] = 1;
            }
        }
    }
    let mut acc = 0u32;
    for slot in &mut prefix {
        acc += *slot;
        *slot = acc;
    }
    prefix
}

#[cfg(jit_native)]
#[inline]
fn has_jump_target_in(prefix: &[u32], lo: usize, hi: usize) -> bool {
    let hi_clamped = hi.min(prefix.len().saturating_sub(2));
    if lo > hi_clamped {
        return false;
    }
    prefix[hi_clamped + 1] > prefix[lo]
}

/// W12 slot-guard control model: the jump targets this op carries. These are
/// the ONLY ops with instruction-index targets (`bytecode.rs`: the ordinary
/// jumps, the handler pushes, and a fused Python instruction's `slow` edge
/// and branch target); a target inside the def→call gap breaks the
/// straight-line dominance proof.
#[cfg(jit_native)]
fn slot_guard_jump_targets(i: &Instr) -> impl Iterator<Item = u32> {
    crate::codegen::control_targets(i).into_iter().flatten()
}

/// B205: the exact seeded-xorshift body — three `g ^= g SHIFT c` steps over
/// ONE global slot followed by `return (g >>> 0) / 4294967296`. Returns the
/// slot and the three (kind, amount) steps (kind 0 = Shl, 2 = Ushr).
#[cfg(jit_native)]
fn recognize_seeded_xorshift(callee: &crate::bytecode::FuncProto) -> Option<(u32, [(u8, u8); 3])> {
    use crate::bytecode::{BitwiseOp as B, Instr};
    let len_ok = callee.code.len() == 24
        || (callee.code.len() == 25 && matches!(callee.code[24], Instr::ReturnUndefined));
    if !len_ok
        || callee.param_count != 0
        || callee.is_generator
        || callee.is_async
        || callee.rest_reg.is_some()
        || callee.arguments_reg.is_some()
    {
        return None;
    }
    let mut slot = None;
    let mut shifts = [(0u8, 0u8); 3];
    for step in 0..3 {
        let at = step * 6;
        let [Instr::LoadGlobal { dst: fd, idx }, Instr::LoadGlobal { dst: sd, idx: idx2 }, Instr::LoadInt { dst: ad, val }, Instr::Bitwise {
            dst: shd,
            a: sa,
            b: sb,
            op,
        }, Instr::Bitwise {
            dst: xd,
            a: xa,
            b: xb,
            op: B::Xor,
        }, Instr::StoreGlobal { idx: si, src }
        | Instr::StoreGlobalStrict { idx: si, src }
        | Instr::StoreGlobalResolved { idx: si, src }] = callee.code[at..at + 6]
        else {
            return None;
        };
        let kind = match op {
            B::Shl => 0u8,
            B::Ushr => 2u8,
            _ => return None,
        };
        if idx2 != idx
            || si != idx
            || src != xd
            || sa != sd
            || sb != ad
            || !((xa == fd && xb == shd) || (xb == fd && xa == shd))
            || !(0..32).contains(&val)
        {
            return None;
        }
        match slot {
            None => slot = Some(idx),
            Some(g) if g == idx => {}
            _ => return None,
        }
        shifts[step] = (kind, (val as u32 & 31) as u8);
    }
    let g = slot?;
    let [Instr::LoadGlobal { dst: ld, idx: gi }, Instr::LoadInt { dst: zd, val: 0 }, Instr::Bitwise {
        dst: ud,
        a: ua,
        b: ub,
        op: B::Ushr,
    }, Instr::LoadConst { dst: cd, idx: ci }, Instr::Div {
        dst: dd,
        a: da,
        b: db,
    }, Instr::Return { src }] = callee.code[18..24]
    else {
        return None;
    };
    if gi != g || ua != ld || ub != zd || da != ud || db != cd || src != dd {
        return None;
    }
    match callee.constants.get(ci as usize) {
        Some(c) if c.is_number() && c.as_f64() == 4294967296.0 => Some((g, shifts)),
        _ => None,
    }
}
