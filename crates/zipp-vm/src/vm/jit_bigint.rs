//! BigInts in compiled code: the operators off their inline path, the
//! literals, and the feedback that has a site built for them
//! (`codegen::ARITH_FB_BIGINT`).

use super::helpers_misc::BigOp;
use super::*;
use crate::bytecode::Instr;
use crate::codegen::OsrState;

/// Of `jit_big_binop`'s operator word: the caller's window is written, so
/// the helper is its safe point.
pub(crate) const BIG_BINOP_POLL: u32 = 1 << 8;

/// Tier O's operators on BigInts (`Op::BigBin`) off their inline path: two
/// BigInts of any size or two Numbers, through the interpreter's own arm.
/// Every other pair (a conversion that could run user code, a mix) and every
/// abrupt result (a zero divisor, an oversized shift) answer
/// `SELF_CALL_DEOPT`, and the interpreter does the op.
pub(crate) extern "efiapi" fn jit_big_binop(vm: *mut core::ffi::c_void, a_bits: u64, b_bits: u64, word: u32) -> u64 {
    const OPS: [BigOp; 10] = [
        BigOp::Add,
        BigOp::Sub,
        BigOp::Mul,
        BigOp::Div,
        BigOp::Mod,
        BigOp::And,
        BigOp::Or,
        BigOp::Xor,
        BigOp::Shl,
        BigOp::Shr,
    ];
    // SAFETY: the running body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let (a, b) = (Value::from_bits(a_bits), Value::from_bits(b_bits));
    if word & BIG_BINOP_POLL != 0 {
        vm.maybe_gc();
    } else if vm.heap.gc_requested() || vm.gc_stress {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let op = OPS[(word & 0xff) as usize];
    if let Some((x, y)) = vm.small_bigint_pair(a, b) {
        let words = i64::try_from(x).ok().zip(i64::try_from(y).ok());
        let r = match (op, words) {
            (BigOp::Add, _) => x.checked_add(y),
            (BigOp::Sub, _) => x.checked_sub(y),
            (BigOp::Mul, Some((x, y))) => Some(x as i128 * y as i128),
            (BigOp::Mul, None) => x.checked_mul(y),
            // 128-bit division is a call.
            (BigOp::Div, Some((x, y))) => x.checked_div(y).map(i128::from),
            (BigOp::Mod, Some((x, y))) => x.checked_rem(y).map(i128::from),
            (BigOp::Div, None) => x.checked_div(y),
            (BigOp::Mod, None) => x.checked_rem(y),
            (BigOp::And, _) => Some(x & y),
            (BigOp::Or, _) => Some(x | y),
            (BigOp::Xor, _) => Some(x ^ y),
            (BigOp::Shr, _) if (0..128).contains(&y) => Some(x >> y),
            (BigOp::Shl, _) if (0..127).contains(&y) => Some(x << y).filter(|r| r >> y == x),
            _ => None,
        };
        if let Some(r) = r {
            return vm.make_bigint(r).bits();
        }
    }
    if !(vm.is_bigint_prim(a) && vm.is_bigint_prim(b)) && !(a.is_number() && b.is_number()) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    match vm.numeric_binop(op, a, b) {
        Ok(v) => v.bits(),
        Err(_) => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// The BigInt of a raw 64-bit word (`Op::BigFromRaw`); `word`: whether it is
/// signed, and `BIG_BINOP_POLL`. Declines only where it may not collect.
pub(crate) extern "efiapi" fn jit_big_from_raw(vm: *mut core::ffi::c_void, raw: u64, word: u32) -> u64 {
    // SAFETY: the running body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if word & BIG_BINOP_POLL != 0 {
        vm.maybe_gc();
    } else if vm.heap.gc_requested() || vm.gc_stress {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    vm.make_bigint(if word & 1 != 0 { raw as i64 as i128 } else { raw as i128 }).bits()
}

/// `BigInt(a)` of a primitive (`Op::BigFromNum`); `word`: whether `a` is a
/// bare double, and `BIG_BINOP_POLL`. Objects, whose conversion runs code,
/// and what throws are the interpreter's.
pub(crate) extern "efiapi" fn jit_to_big(vm: *mut core::ffi::c_void, a_bits: u64, word: u32) -> u64 {
    // SAFETY: the running body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    if word & BIG_BINOP_POLL != 0 {
        vm.maybe_gc();
    } else if vm.heap.gc_requested() || vm.gc_stress {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    let a = if word & 1 != 0 { Value::num(f64::from_bits(a_bits)) } else { Value::from_bits(a_bits) };
    if vm.is_object_value(a) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    match vm.bigint_from(a) {
        Ok(n) => vm.make_bigint_val(n).bits(),
        Err(_) => crate::codegen::SELF_CALL_DEOPT,
    }
}

/// `Number(a)` of a BigInt as a double's bits (`Op::BigToF64`).
pub(crate) extern "efiapi" fn jit_big_to_f64(vm: *mut core::ffi::c_void, a_bits: u64) -> u64 {
    // SAFETY: the running body holds no borrow of the VM.
    let vm = unsafe { &mut *(vm as *mut Vm) };
    let a = Value::from_bits(a_bits);
    if !vm.is_bigint_prim(a) {
        return crate::codegen::SELF_CALL_DEOPT;
    }
    vm.to_number(a).map_or(crate::codegen::SELF_CALL_DEOPT, f64::to_bits)
}

/// The low 64 bits of a BigInt (`Op::BigLow64`). The one word that is also
/// the declining answer has the interpreter do the op.
pub(crate) extern "efiapi" fn jit_big_low64(vm: *mut core::ffi::c_void, a_bits: u64) -> u64 {
    // SAFETY: the running body holds no borrow of the VM.
    let vm = unsafe { &*(vm as *const Vm) };
    vm.bigint_val(Value::from_bits(a_bits)).map_or(crate::codegen::SELF_CALL_DEOPT, |n| n.to_u64_wrap())
}

/// `jit_to_num_slow` for `Number(a)`: a BigInt has a Number there.
pub(crate) extern "efiapi" fn jit_number_slow(vm: *mut core::ffi::c_void, a_bits: u64) -> u64 {
    {
        // SAFETY: the running body holds no borrow of the VM.
        let vm = unsafe { &mut *(vm as *mut Vm) };
        let a = Value::from_bits(a_bits);
        if vm.is_bigint_prim(a) {
            return vm.to_number(a).map_or(crate::codegen::SELF_CALL_DEOPT, |n| Value::num(n).bits());
        }
    }
    super::jit_to_num_slow(vm, a_bits)
}

impl Vm<'_> {
    /// The bits compiled code embeds for the BigInt literal at `(func_id,
    /// ip)` that is no immediate, rooted as a string constant is
    /// (`jit_const_str_bits`).
    pub(crate) fn jit_big_literal(&mut self, func_id: u32, ip: usize) -> u64 {
        if let Some(&bits) = self.jit_big_literals.get(&(func_id, ip as u32)) {
            return bits;
        }
        let f = self.func(func_id as usize);
        let v = match f.code[ip] {
            Instr::LoadBigInt { value, .. } => self.make_bigint(value.get()),
            Instr::LoadBigIntBig { idx, .. } => {
                let n = f.bigint_consts[idx as usize].clone();
                self.make_bigint_num(n)
            }
            _ => unreachable!("a BigInt literal"),
        };
        self.jit_const_strings.push(v);
        self.jit_big_literals.insert((func_id, ip as u32), v.bits());
        v.bits()
    }

    /// Mark the arithmetic and relational ops of `func_id` in `span` that
    /// `value` says read a BigInt (`+`: two of them, or it is a string's).
    /// Whether there was one.
    fn jit_mark_bigint_ops(
        &mut self,
        func_id: u32,
        span: std::ops::Range<usize>,
        value: impl Fn(&Self, u16) -> Value,
    ) -> bool {
        let code_len = self.func(func_id as usize).code.len();
        let mut any = false;
        for ip in span {
            let Some(i) = self.func(func_id as usize).code.get(ip) else { break };
            let Some((a, b)) = crate::codegen::numeric_operands(i) else { continue };
            let both = matches!(i, Instr::Add { .. });
            let (a, b) = (value(self, a), value(self, b.unwrap_or(a)));
            // Nearly every operand is a Number.
            if a.is_number() && b.is_number() {
                continue;
            }
            let (a, b) = (self.is_bigint_prim(a), self.is_bigint_prim(b));
            if if both { a && b } else { a || b } {
                self.jit.note_bigint_site(func_id, ip, code_len);
                any = true;
            }
        }
        any
    }

    /// A Tier O body deopted at `why`, its state in `window`: the ops there
    /// that read a BigInt are built for BigInts from now on. At the entry
    /// those are the ops on a parameter that holds one.
    ///
    /// # Safety
    /// `window` is `func_id`'s live register window.
    pub(crate) unsafe fn jit_note_bigint_deopt(&mut self, window: *const u64, func_id: u32, why: u32) {
        let p = self.func(func_id as usize);
        let (code_len, nregs, params) = (p.code.len(), p.reg_count, p.param_count);
        let entry = why == u32::MAX;
        let span = if entry {
            0..code_len
        } else {
            let ip = (why & !((1 << 30) | (1 << 29))) as usize;
            ip..ip + 1
        };
        let value = |_: &Self, r: u16| {
            if r < nregs && (!entry || (1..=params).contains(&r)) {
                // SAFETY: a register of the window.
                Value::from_bits(unsafe { *window.add(r as usize) })
            } else {
                Value::UNDEFINED
            }
        };
        self.jit_mark_bigint_ops(func_id, span, value);
    }

    /// A body of `func_id` left for the interpreter at `bail`. One of Tier
    /// C's does at every operator on a BigInt but the bitwise ones and `+`:
    /// such a function is for Tier O at once.
    #[cold]
    #[inline(never)]
    pub(crate) fn jit_note_bigint_bail(&mut self, func_id: u32, bail: u32, base: usize) {
        if !self.jit.opt_takes_bigints(func_id) || self.pending_throw.is_some() {
            return;
        }
        let ip = bail as usize;
        if self.jit_mark_bigint_ops(func_id, ip..ip + 1, |vm, r| vm.regs[base + r as usize]) {
            self.jit.opt_tier_up(func_id);
        }
    }

    /// `func_id` is about to be compiled at its entry: straight for Tier O
    /// when it works on BigInts, by its parameters or its literals.
    pub(crate) fn jit_bigint_entry(&mut self, func_id: u32, base: usize) {
        if !self.jit.opt_takes_bigints(func_id) {
            return;
        }
        let p = self.func(func_id as usize);
        let (n, params) = (p.code.len(), p.param_count);
        let literal = p.code.iter().any(big_literal);
        let param = (1..=params).any(|r| {
            let v = self.regs[base + r as usize];
            !v.is_number() && self.is_bigint_prim(v)
        });
        let marked = param
            && self.jit_mark_bigint_ops(func_id, 0..n, |vm, r| {
                if (1..=params).contains(&r) { vm.regs[base + r as usize] } else { Value::UNDEFINED }
            });
        if marked || literal {
            self.jit.opt_want(func_id);
        }
    }

    /// The loop `head..=end` of the top frame's `func_id` came round often
    /// enough for a body. One that works on BigInts has no use for a memory
    /// region, which leaves at each operator: Tier O makes its body at once.
    /// `None` for any other loop, and one Tier O does not take; else where
    /// the interpreter goes on, if the body ran.
    pub(crate) fn osr_bigint_loop(&mut self, func_id: u32, head: u32, end: usize, base: usize) -> Option<Option<usize>> {
        self.jit.opt_poll();
        match self.jit.osr_state(func_id, head) {
            OsrState::Off => return None,
            OsrState::Idle | OsrState::Wanted => {
                let p = self.func(func_id as usize);
                if !self.jit.opt_takes_bigints(func_id) || !crate::codegen::opt_loop_ok(p, func_id) {
                    return None;
                }
                let span = head as usize..end + 1;
                let literal = p.code[span.clone()].iter().any(big_literal);
                // The window still holds what the last turn's ops read.
                if !(self.jit_mark_bigint_ops(func_id, span, |vm, r| vm.regs[base + r as usize]) || literal) {
                    return None;
                }
                self.osr_plan(func_id, head, base);
            }
            OsrState::Pending | OsrState::Ready => {}
        }
        // Asked again at the next back-edge nothing serves.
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
}

fn big_literal(i: &Instr) -> bool {
    matches!(i, Instr::LoadBigInt { .. } | Instr::LoadBigIntBig { .. })
}
