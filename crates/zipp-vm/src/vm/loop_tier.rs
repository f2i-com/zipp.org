//! The loop runner: a hot loop's simple instructions through small handlers
//! that jump from one to the next.
//!
//! The dispatch loops (`dispatch_body`, the lite loop) are each one large
//! function, and an instruction there costs about fifty machine
//! instructions: the dispatch with its bounds check and table jump, the
//! fields' loads and widenings, the register file's base read again after
//! every store, and the moves a function of thousands of arms makes around
//! each of them. The processor runs those at close to its full width, so a
//! loop that only adds, compares, masks and stores takes time in proportion
//! to that count and nothing else.
//!
//! Here each instruction of a function's dispatched code (its
//! superinstruction copy, position for position) is an [`Op`]: its operands
//! decoded once, and a handler, a function of a dozen or so machine
//! instructions that does the instruction's work for the operand kinds every
//! iteration has (Int32s, doubles) and then calls the next position's
//! handler in tail position: a jump, and each handler's own, so the
//! processor predicts each on its own history. Anything a handler does not
//! do (another operand kind, an instruction with no handler) returns the
//! position itself, marked: the runner hands it back, and the dispatch loop
//! runs that instruction as it always has and comes back at the loop's next
//! back-edge. A handler changes nothing before it knows it will finish,
//! except writes the instruction repeats identically, so the dispatch loop
//! may redo it.
//!
//! A tail call is the compiler's choice, not the language's promise, and it
//! declines one in a function that has handed a callee the address of
//! anything in its frame, while a value that must outlive a call costs the
//! function a saved register on every path. So a handler keeps nothing
//! across a call. One whose common case needs none is that case alone, and
//! its other cases are a second handler it tail-calls (`slow!`). One that
//! calls into the VM is two functions (`heavy!`): a body that does the work
//! and answers the next position, and the handler proper, which calls the
//! body and then the next handler with what the runner left in the VM for
//! it. Should a call still not become a jump, the native stack is bounded
//! all the same: a back-edge counts down a budget carried in a register and
//! compares the stack pointer with the runner's own, and returns to the
//! runner's loop when either is spent. A debug build, which makes no tail
//! calls, returns after every instruction. The test below counts the
//! returns that comparison forces over loops of every handler: none, while
//! every call is a jump.
//!
//! A loop's call of a function that is not a leaf is the runner's as well.
//! It pushes the callee's frame as the lite loop does (the lean push only:
//! any other call is the dispatch loop's), and the handlers go on at the
//! callee's first position, in its window, each function's positions built
//! at its first use; a `Return` there pops the frame and goes on after the
//! call. The frame the runner was entered in returns in the dispatch loop.
//! A `new` of a plain constructor function, or of a base class with no
//! field initializer, pushes its constructor's frame the same way, marked
//! to hand back the instance (`Frame::construct_this`).
//! Whatever leaves the runner in a frame it pushed stores its position in
//! that frame, and the dispatch loop goes on from the top frame, as after
//! any call (`LOOP_FRAMES`).
//!
//! Only the interpreter-only dispatch loop enters it (`LITE`), at a
//! back-edge of a loop that has run a while, and only on x86-64, where
//! every hand-off is checked to be a jump (`Vm::loop_warm`).

use super::dispatch::number_int32;
use super::*;
use crate::bytecode::{BitwiseOp, FuncProto, Instr};
use core::ffi::c_void;

/// What a handler returns: where to go on (bit 0 set: leave at this
/// position, for the dispatch loop), and the back-edges left in the budget.
#[repr(C)]
#[derive(Clone, Copy)]
struct Step {
    next: usize,
    fuel: u64,
}

/// What a `heavy!` handler's body returns: where to go on, as [`Step`]'s,
/// and the VM it was given (all its caller needs back).
#[repr(C)]
#[derive(Clone, Copy)]
struct Done {
    next: usize,
    vm: *mut c_void,
}

/// The Int32 tag: an Int is these bits over its 32-bit payload.
const INT: u64 = 0x7ff9_0000_0000_0000;
const BOOL: u64 = 0x7ffa_0000_0000_0000;
/// A global slot never initialized: the dispatch arms' slow paths.
const UNINIT: u64 = Value::UNINITIALIZED.bits();

/// Back-edges a handler chain takes before it returns to the runner's loop.
const FUEL: u64 = 4096;

/// A handler: the VM, the frame's first register, the position and the
/// budget. The System V convention on x86-64 Windows too: its arguments in
/// registers that leave five more free, and the two words of a [`Step`]
/// back in registers.
#[cfg(target_arch = "x86_64")]
type Handler = unsafe extern "sysv64" fn(vm: *mut c_void, regs: *mut u64, op: *const Op, fuel: u64) -> Step;
#[cfg(not(target_arch = "x86_64"))]
type Handler = unsafe extern "C" fn(vm: *mut c_void, regs: *mut u64, op: *const Op, fuel: u64) -> Step;

/// One position: its handler and its operands (`a` and `b` source
/// registers, `c` the destination, `d` a jump target as a byte offset from
/// this position or a second destination, `k` a literal's bits or an
/// immediate). What each means is its handler's.
#[repr(C)]
pub(crate) struct Op {
    h: Handler,
    a: u32,
    b: u32,
    c: u32,
    d: u32,
    k: u64,
}

/// A handler's arguments, as one value.
#[derive(Clone, Copy)]
struct Cx {
    vm: *mut c_void,
    regs: *mut u64,
    op: *const Op,
    fuel: u64,
}

impl Cx {
    #[inline(always)]
    unsafe fn a(self) -> u32 {
        (*self.op).a
    }
    #[inline(always)]
    unsafe fn b(self) -> u32 {
        (*self.op).b
    }
    #[inline(always)]
    unsafe fn c(self) -> u32 {
        (*self.op).c
    }
    #[inline(always)]
    unsafe fn d(self) -> u32 {
        (*self.op).d
    }
    #[inline(always)]
    unsafe fn k(self) -> u64 {
        (*self.op).k
    }
    /// Register `r`'s bits.
    #[inline(always)]
    unsafe fn get(self, r: u32) -> u64 {
        *self.regs.add(r as usize)
    }
    #[inline(always)]
    unsafe fn put(self, r: u32, bits: u64) {
        *self.regs.add(r as usize) = bits;
    }
    /// The position `n` instructions on.
    #[inline(always)]
    unsafe fn after(self, n: usize) -> *const Op {
        self.op.add(n)
    }
    /// The position this one's `d` names.
    #[inline(always)]
    unsafe fn target(self) -> *const Op {
        (self.op as *const u8).offset((*self.op).d as i32 as isize) as *const Op
    }
    /// The VM. A handler that takes it calls only what runs no program
    /// code, raises nothing and moves no register file: the leaves the
    /// dispatch arms take first.
    #[inline(always)]
    #[allow(clippy::mut_from_ref)]
    unsafe fn vm<'a, 'p>(self) -> &'a mut Vm<'p> {
        &mut *(self.vm as *mut Vm<'p>)
    }
    /// Global slot `idx` (in range: `decode`).
    #[inline(always)]
    unsafe fn global(self, idx: u32) -> *mut u64 {
        (self.vm().globals.as_mut_ptr() as *mut u64).add(idx as usize)
    }
    /// This position's index: the instruction's `ip`.
    #[inline(always)]
    unsafe fn ip(self) -> usize {
        (self.op as usize - self.vm().lite.loops.ops) / std::mem::size_of::<Op>()
    }
    /// The index in the register file of the frame's first register.
    #[inline(always)]
    unsafe fn frame_base(self) -> usize {
        (self.regs as usize - self.vm().regs.as_ptr() as usize) / std::mem::size_of::<Value>()
    }
}

/// Whether `bits` are an Int32's.
#[inline(always)]
fn is_int(bits: u64) -> bool {
    (bits ^ INT) >> 32 == 0
}

/// Whether both are Int32s.
#[inline(always)]
fn ints(x: u64, y: u64) -> bool {
    ((x ^ INT) | (y ^ INT)) >> 32 == 0
}

#[inline(always)]
fn int(v: i32) -> u64 {
    INT | v as u32 as u64
}

/// Whether a value is a double (top sixteen bits not a NaN-box tag).
#[inline(always)]
fn is_double(x: u64) -> bool {
    (x >> 48).wrapping_sub(0x7ff9) > 4
}

/// Whether both are doubles (neither top sixteen bits a tag's).
#[inline(always)]
fn doubles(x: u64, y: u64) -> bool {
    is_double(x) && is_double(y)
}

/// Go on at `n`: its handler, in tail position.
#[cfg(not(debug_assertions))]
#[inline(always)]
unsafe fn go(cx: Cx, n: *const Op) -> Step {
    ((*n).h)(cx.vm, cx.regs, n, cx.fuel)
}

/// Go on at `n`: back to the runner's loop, which calls it (an unoptimized
/// build makes no tail calls).
#[cfg(debug_assertions)]
#[inline(always)]
unsafe fn go(cx: Cx, n: *const Op) -> Step {
    Step {
        next: n as usize,
        fuel: cx.fuel,
    }
}

/// The stack pointer, where reading it costs nothing (elsewhere the
/// budget alone bounds the stack).
#[inline(always)]
fn stack_ptr() -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        let sp: usize;
        // SAFETY: reads a register.
        unsafe { core::arch::asm!("mov {}, rsp", out(reg) sp, options(nomem, nostack, preserves_flags)) };
        sp
    }
    #[cfg(target_arch = "aarch64")]
    {
        let sp: usize;
        // SAFETY: reads a register.
        unsafe { core::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack, preserves_flags)) };
        sp
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        usize::MAX
    }
}

/// Native stack a handler chain may take below the runner's loop before a
/// back-edge returns to it: none, when its calls are jumps.
const STACK_SLACK: usize = 32 << 10;

/// Take a back-edge to `n`: one off the budget, and back to the runner's
/// loop when it is spent or the chain has grown the native stack.
#[inline(always)]
unsafe fn back(mut cx: Cx, n: *const Op) -> Step {
    cx.fuel -= 1;
    if cx.fuel == 0 {
        return Step { next: n as usize, fuel: 0 };
    }
    if stack_ptr() < cx.vm().lite.loops.stack_floor {
        cx.vm().lite.loops.stack_trips += 1;
        return Step {
            next: n as usize,
            fuel: cx.fuel,
        };
    }
    go(cx, n)
}

/// Leave at this position.
#[inline(always)]
fn out(cx: Cx) -> Step {
    Step {
        next: cx.op as usize | LEAVE,
        fuel: cx.fuel,
    }
}

/// Bits of the position a handler answers (positions are eight-aligned):
/// leave at it, for the dispatch loop; and with that, the handler's work
/// raised an error (`LoopTier::thrown`), which the dispatch loop returns.
const LEAVE: usize = 1;
const THREW: usize = 2;
/// With `LEAVE`: the handlers stopped for the dispatch loop's sake (a
/// collection is due at its next safe point, or program code changed what
/// the entry was told), not at an instruction they do not run: no strike.
const PAUSE: usize = 4;

/// A `heavy!` body's answer when its work raised `e`.
#[cold]
#[inline(never)]
unsafe fn raise(cx: Cx, e: Thrown) -> Done {
    cx.vm().lite.loops.thrown = Some(e);
    Done {
        next: cx.op as usize | LEAVE | THREW,
        vm: cx.vm,
    }
}

/// After a `heavy!` body's call of an operation that may run program code
/// (a native with a callback, a getter, a conversion): the frame's
/// registers where they are now (a nested run may have moved the register
/// file; the runner's other state a nested entry puts back itself), and
/// whether the handlers may go on, which they may not once that code has
/// changed how a global is reached (`Vm::loop_globals_plain`, asked at the
/// entry).
#[inline(always)]
unsafe fn settle(cx: Cx) -> (Cx, bool) {
    let vm = cx.vm();
    let base = vm.frames[vm.frames.len() - 1].base;
    let regs = vm.regs.as_mut_ptr().add(base) as *mut u64;
    vm.lite.loops.regs = regs as usize;
    let ok = vm.loop_globals_env_ok()
        && vm.global_route_epoch == vm.lite.loops.route_epoch
        && !vm.heap.gc_requested();
    (Cx { regs, ..cx }, ok)
}

/// The answer of a `heavy!` body whose work is done: on at `n`, or (`on`
/// false) leave there with no strike.
#[inline(always)]
fn then(cx: Cx, n: *const Op, on: bool) -> Done {
    Done {
        next: n as usize | if on { 0 } else { LEAVE | PAUSE },
        vm: cx.vm,
    }
}

/// A `heavy!` body's answer after work that allocated and ran no code: on
/// at `n`, or leave there for the collection that is now due, which the
/// dispatch loop runs at its next safe point (the handlers' own is every
/// few thousand back-edges, `FUEL`).
#[inline(always)]
unsafe fn after_alloc(cx: Cx, n: *const Op) -> Done {
    then(cx, n, !cx.vm().heap.gc_requested())
}

/// A `heavy!` body's answer after such an operation: on at the next
/// position, or leave there (`settle`); its error, when it raised one.
#[inline(always)]
unsafe fn finish_unit(cx: Cx, r: Result<(), Thrown>) -> Done {
    let (cx, on) = settle(cx);
    match r {
        Ok(()) => then(cx, cx.after(1), on),
        Err(e) => raise(cx, e),
    }
}

/// [`finish_unit`] for an operation with a result, which goes to `c`.
#[inline(always)]
unsafe fn finish(cx: Cx, r: Result<Value, Thrown>) -> Done {
    let (cx, on) = settle(cx);
    match r {
        Ok(v) => {
            cx.put(cx.c(), v.bits());
            then(cx, cx.after(1), on)
        }
        Err(e) => raise(cx, e),
    }
}

/// Declare a handler: `h!(name, |cx| { … })`, the body answering a [`Step`].
macro_rules! h {
    ($(#[$m:meta])* $name:ident $(<const $slot:ident: usize>)?, |$cx:ident| $body:block) => {
        $(#[$m])*
        #[cfg(target_arch = "x86_64")]
        unsafe extern "sysv64" fn $name $(<const $slot: usize>)?(vm: *mut c_void, regs: *mut u64, op: *const Op, fuel: u64) -> Step {
            let $cx = Cx { vm, regs, op, fuel };
            $body
        }
        $(#[$m])*
        #[cfg(not(target_arch = "x86_64"))]
        unsafe extern "C" fn $name $(<const $slot: usize>)?(vm: *mut c_void, regs: *mut u64, op: *const Op, fuel: u64) -> Step {
            let $cx = Cx { vm, regs, op, fuel };
            $body
        }
    };
}

/// Declare a handler's other cases, which it tail-calls
/// (`again!(cx, name)`): a handler in its own right, out of line.
macro_rules! slow {
    ($name:ident, |$cx:ident| $body:block) => {
        h!(
            #[cold]
            #[inline(never)]
            $name,
            |$cx| $body
        );
    };
}

/// Hand this position to another of its handlers, in tail position.
macro_rules! again {
    ($cx:ident, $name:ident) => {
        $name($cx.vm, $cx.regs, $cx.op, $cx.fuel)
    };
}

/// Declare a handler whose work calls into the VM, as two functions (see
/// the module doc): `heavy!(name, body_name, |cx, go, out| { … })`. In the
/// block `go(cx, n)` and `out(cx)` answer the body's result (the next
/// position, or this one to leave at) rather than taking the step. The
/// handler proper keeps nothing across the body's call: the budget goes to
/// the VM before it, and after it the frame's registers and the budget come
/// back from the VM the body returns.
macro_rules! heavy {
    ($(#[$m:meta])* $name:ident, $body:ident, |$cx:ident, $go:ident, $out:ident| $code:block) => {
        #[cfg(target_arch = "x86_64")]
        #[inline(never)]
        unsafe extern "sysv64" fn $body(vm: *mut c_void, regs: *mut u64, op: *const Op) -> Done {
            let $cx = Cx { vm, regs, op, fuel: 0 };
            #[allow(unused_variables)]
            let $go = |c: Cx, n: *const Op| Done { next: n as usize, vm: c.vm };
            #[allow(unused_variables)]
            let $out = |c: Cx| Done { next: c.op as usize | LEAVE, vm: c.vm };
            $code
        }
        #[cfg(not(target_arch = "x86_64"))]
        #[inline(never)]
        unsafe extern "C" fn $body(vm: *mut c_void, regs: *mut u64, op: *const Op) -> Done {
            let $cx = Cx { vm, regs, op, fuel: 0 };
            #[allow(unused_variables)]
            let $go = |c: Cx, n: *const Op| Done { next: n as usize, vm: c.vm };
            #[allow(unused_variables)]
            let $out = |c: Cx| Done { next: c.op as usize | LEAVE, vm: c.vm };
            $code
        }
        h!(
            $(#[$m])*
            $name,
            |cx| {
                (*(cx.vm as *mut Vm)).lite.loops.fuel = cx.fuel;
                let done = $body(cx.vm, cx.regs, cx.op);
                let loops = &(*(done.vm as *mut Vm)).lite.loops;
                let fuel = loops.fuel;
                if done.next & LEAVE != 0 {
                    return Step { next: done.next, fuel };
                }
                let cx = Cx { vm: done.vm, regs: loops.regs as *mut u64, op: done.next as *const Op, fuel };
                go(cx, done.next as *const Op)
            }
        );
    };
}

h!(
    /// No handler: the dispatch loop's instruction.
    h_out,
    |cx| { out(cx) }
);

h!(
    /// `c = k`: `LoadInt`, a numeric `LoadConst`, `LoadBool`, `LoadNull`,
    /// `LoadUndefined`.
    h_load,
    |cx| {
        cx.put(cx.c(), cx.k());
        go(cx, cx.after(1))
    }
);

h!(h_move, |cx| {
    cx.put(cx.c(), cx.get(cx.a()));
    go(cx, cx.after(1))
});

h!(
    /// `FuseMove2`: `c = a; d = b`.
    h_move2,
    |cx| {
        cx.put(cx.c(), cx.get(cx.a()));
        cx.put(cx.d(), cx.get(cx.b()));
        go(cx, cx.after(2))
    }
);

/// `c = a + b`, `a - b`, `a * b` on two Numbers, as the dispatch arms make
/// them: an Int32 result when two Int32s give one, else the double. Two
/// Int32s whose result fits and two doubles are the handler's; a result
/// that does not fit and a mixed pair are `$slow`'s.
macro_rules! arith {
    ($name:ident, $fp_name:ident, $slow:ident, $other:ident, $checked:ident, $fop:tt, $int_ok:expr) => {
        slow!($slow, |cx| {
            let (x, y) = (cx.get(cx.a()), cx.get(cx.b()));
            let (vx, vy) = (Value::from_bits(x), Value::from_bits(y));
            if !(vx.is_number() && vy.is_number()) {
                return again!(cx, $other);
            }
            if doubles(x, y) && (*cx.op).h as usize == $name as *const () as usize {
                (*(cx.op as *mut Op)).h = $fp_name;
            }
            cx.put(cx.c(), Value::num(vx.as_f64() $fop vy.as_f64()).bits());
            go(cx, cx.after(1))
        });
        h!(#[inline(never)] $fp_name, |cx| {
            let (x, y) = (cx.get(cx.a()), cx.get(cx.b()));
            if doubles(x, y) {
                cx.put(cx.c(), Value::num(f64::from_bits(x) $fop f64::from_bits(y)).bits());
                return go(cx, cx.after(1));
            }
            let (vx, vy) = (Value::from_bits(x), Value::from_bits(y));
            if vx.is_number() && vy.is_number() {
                let fx = if vx.is_double() { vx.as_f64() } else { vx.as_int() as f64 };
                let fy = if vy.is_double() { vy.as_f64() } else { vy.as_int() as f64 };
                cx.put(cx.c(), Value::num(fx $fop fy).bits());
                return go(cx, cx.after(1));
            }
            again!(cx, $other)
        });
        h!($name, |cx| {
            let (x, y) = (cx.get(cx.a()), cx.get(cx.b()));
            if ints(x, y) {
                let (ix, iy) = (x as i32, y as i32);
                let ok: fn(i32, i32, i32) -> bool = $int_ok;
                if let Some(v) = ix.$checked(iy) {
                    if ok(ix, iy, v) {
                        cx.put(cx.c(), int(v));
                        return go(cx, cx.after(1));
                    }
                }
            }
            again!(cx, $slow)
        });
    };
}
arith!(h_add, h_add_fp, s_add, h_add_any, checked_add, +, |_, _, _| true);
arith!(h_sub, h_sub_fp, s_sub, h_out, checked_sub, -, |_, _, _| true);
// A zero product with a negative operand is -0, a double: the arm's.
arith!(h_mul, h_mul_fp, s_mul, h_out, checked_mul, *, |x, y, v| v != 0 || (x | y) >= 0);

#[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
h!(
    /// Numeric product immediately truncated with `| 0`. Keep the actual
    /// product (including -0) in its own register before applying ToInt32.
    h_mul_trunc,
    |cx| {
        let x = Value::from_bits(cx.get(cx.a()));
        let y = Value::from_bits(cx.get(cx.b()));
        if x.is_number() && y.is_number() {
            let product = x.as_f64() * y.as_f64();
            if product.abs() < 9_223_372_036_854_775_808.0 {
                cx.put(cx.c(), Value::num(product).bits());
                cx.put(cx.d(), int(0));
                cx.put(cx.k() as u32, int(product as i64 as i32));
                return go(cx, cx.after(3));
            }
        }
        again!(cx, h_mul)
    }
);

/// Whether `+` on `x` and `y` runs no program code: neither is an object,
/// whose conversion calls its `valueOf` or `toString`, nor a Symbol (a
/// TypeError, raised before anything runs, but kept with the general case).
/// Then nothing can move the register file or change how a global is
/// reached, and the handler goes on by `after_alloc`, not `finish`.
#[inline(always)]
fn add_runs_no_code(vm: &Vm, x: Value, y: Value) -> bool {
    (!x.is_heap() || vm.heap.is_str_like(x.heap_index())) && (!y.is_heap() || vm.heap.is_str_like(y.heap_index()))
}

/// A `heavy!` body's answer after `+` that ran no program code
/// (`add_runs_no_code`): the result to `c`, on by `after_alloc`.
#[inline(always)]
unsafe fn added(cx: Cx, r: Result<Value, Thrown>) -> Done {
    match r {
        Ok(v) => {
            cx.put(cx.c(), v.bits());
            after_alloc(cx, cx.after(1))
        }
        Err(e) => raise(cx, e),
    }
}

heavy!(
    /// `Add` on operands that are not two Numbers: the general `+` (a
    /// string's concatenation, an object's conversion, BigInts).
    h_add_any,
    b_add_any,
    |cx, go, out| {
        let vm = cx.vm();
        let (x, y) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        if add_runs_no_code(vm, x, y) {
            return added(cx, vm.add_values(x, y));
        }
        finish(cx, vm.add_values(x, y))
    }
);

heavy!(
    /// `StrConcatChain`: `c = a + b`, a link of a concatenation chain whose
    /// accumulator may grow in place, as the dispatch arm makes it.
    h_str_chain,
    b_str_chain,
    |cx, go, out| {
        let vm = cx.vm();
        let (x, y) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        if add_runs_no_code(vm, x, y) {
            return added(cx, vm.add_values_chain(x, y));
        }
        finish(cx, vm.add_values_chain(x, y))
    }
);

heavy!(
    /// `StrAppendInPlace`: `c = a + b` where `a` is the statement's own
    /// accumulator (`s += x`), as the dispatch arm makes it: the append in
    /// place, or the general `+` when `b` needs a conversion.
    h_str_append,
    b_str_append,
    |cx, go, out| {
        let vm = cx.vm();
        let (x, y) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        // `str_append_at` answers only when `y` needs no conversion.
        let site = append_site(vm.lite.loops.func, cx.c() as u16, cx.a() as u16);
        if let Some(r) = vm.str_append_at(x, y, site) {
            return added(cx, Ok(r));
        }
        if add_runs_no_code(vm, x, y) {
            return added(cx, vm.add_values(x, y));
        }
        finish(cx, vm.add_values(x, y))
    }
);

heavy!(
    /// `ToStr`: `c = ToString(a)`, a template literal's substitution.
    h_to_str,
    b_to_str,
    |cx, go, out| {
        let vm = cx.vm();
        let x = Value::from_bits(cx.get(cx.a()));
        // A primitive's or a string's ToString runs no program code.
        if add_runs_no_code(vm, x, x) {
            return added(cx, vm.to_str_value(x));
        }
        finish(cx, vm.to_str_value(x))
    }
);

h!(
    /// `Div`: `c = a / b` on any two Numbers (Int32 or double inline).
    h_div,
    |cx| {
        let (x, y) = (cx.get(cx.a()), cx.get(cx.b()));
        let fx = if is_int(x) {
            x as i32 as f64
        } else if is_double(x) {
            f64::from_bits(x)
        } else {
            return out(cx);
        };
        let fy = if is_int(y) {
            y as i32 as f64
        } else if is_double(y) {
            f64::from_bits(y)
        } else {
            return out(cx);
        };
        cx.put(cx.c(), Value::num(fx / fy).bits());
        go(cx, cx.after(1))
    }
);

slow!(s_mod, |cx| {
    let (x, y) = (cx.get(cx.a()), cx.get(cx.b()));
    let (vx, vy) = (Value::from_bits(x), Value::from_bits(y));
    let r = if ints(x, y) {
        super::helpers_num2::js_rem_int(x as i32, y as i32)
    } else if vx.is_number() && vy.is_number() {
        Value::num(super::helpers_num2::js_rem(vx.as_number_f64(), vy.as_number_f64()))
    } else {
        return out(cx);
    };
    cx.put(cx.c(), r.bits());
    go(cx, cx.after(1))
});

h!(
    /// `Mod`: `c = a % b` on non-negative Int32 / positive Int32 inline; negative,
    /// zero divisor, and doubles tail-call `s_mod`.
    h_mod,
    |cx| {
        let (x, y) = (cx.get(cx.a()), cx.get(cx.b()));
        if ints(x, y) {
            let (ix, iy) = (x as i32, y as i32);
            if ix >= 0 && iy > 0 {
                cx.put(cx.c(), int(ix % iy));
                return go(cx, cx.after(1));
            }
        }
        again!(cx, s_mod)
    }
);

/// `x + k` for a Number `x` and an Int32 literal's bits `k`, as `AddInt`
/// and its superinstructions make it (`Vm::add_int_value`): `None` for
/// anything but a Number.
#[inline(always)]
fn add_lit(x: u64, k: u64) -> Option<u64> {
    if is_int(x) {
        return Some(match (x as i32).checked_add(k as i32) {
            Some(v) => int(v),
            None => Value::num(x as i32 as f64 + k as i32 as f64).bits(),
        });
    }
    let vx = Value::from_bits(x);
    let k = if k == TO_NUMERIC { -0.0 } else { k as i32 as f64 };
    vx.is_double().then(|| Value::num(vx.as_f64() + k).bits())
}

/// An `AddInt`'s immediate as [`add_lit`] and [`add_lit_int`] take it: its
/// low 32 bits. Bit 32 marks the ToNumeric form, which keeps a `-0`
/// (`add_int_f64`); no boxed Int has it set.
fn add_lit_operand(imm: i32, upd: bool) -> u64 {
    if imm == 0 && upd {
        TO_NUMERIC
    } else {
        imm as u32 as u64
    }
}

const TO_NUMERIC: u64 = 1 << 32;

/// `x + k` on an Int32 whose sum is one: the handlers' own case of
/// [`add_lit`].
#[inline(always)]
fn add_lit_int(x: u64, k: u64) -> Option<u64> {
    if !is_int(x) {
        return None;
    }
    (x as i32).checked_add(k as i32).map(int)
}

slow!(s_add_int, |cx| {
    let Some(r) = add_lit(cx.get(cx.a()), cx.k()) else { return out(cx) };
    cx.put(cx.c(), r);
    go(cx, cx.after(1))
});

h!(
    /// `AddInt`: `c = a + k` on a Number.
    h_add_int,
    |cx| {
        let Some(r) = add_lit_int(cx.get(cx.a()), cx.k()) else { return again!(cx, s_add_int) };
        cx.put(cx.c(), r);
        go(cx, cx.after(1))
    }
);

slow!(s_add_int_move, |cx| {
    let Some(r) = add_lit(cx.get(cx.a()), cx.k()) else { return out(cx) };
    cx.put(cx.c(), r);
    cx.put(cx.d(), cx.get(cx.b()));
    go(cx, cx.after(2))
});

h!(
    /// `FuseAddIntMove`: `c = a + k` as `h_add_int`, then `d = b`.
    h_add_int_move,
    |cx| {
        let Some(r) = add_lit_int(cx.get(cx.a()), cx.k()) else { return again!(cx, s_add_int_move) };
        cx.put(cx.c(), r);
        cx.put(cx.d(), cx.get(cx.b()));
        go(cx, cx.after(2))
    }
);

slow!(s_add_load_int, |cx| {
    let (x, k) = (cx.get(cx.a()), cx.k());
    cx.put(cx.b(), k);
    let Some(r) = add_lit(x, k) else { return out(cx) };
    cx.put(cx.c(), r);
    go(cx, cx.after(2))
});

h!(
    /// `FuseAddLoadInt`: `b = k; c = a + k` (`a` is not `b`: `decode`).
    h_add_load_int,
    |cx| {
        let (x, k) = (cx.get(cx.a()), cx.k());
        let Some(r) = add_lit_int(x, k) else { return again!(cx, s_add_load_int) };
        cx.put(cx.b(), k);
        cx.put(cx.c(), r);
        go(cx, cx.after(2))
    }
);

/// Two Numbers as the Int32s the bitwise operators take (`number_int32`:
/// a double below 2^63 truncates and wraps): `None` for NaN, an infinity,
/// a larger magnitude and anything that is not a Number.
#[inline(always)]
fn int32s(x: u64, y: u64) -> Option<(i32, i32)> {
    number_int32(Value::from_bits(x)).zip(number_int32(Value::from_bits(y)))
}

/// One bitwise operator's four handlers and their other cases. `$reg`:
/// `Bitwise` on two registers. `$lit`: `FuseLoadIntBitwise` whose literal
/// is the right operand (`b = k; c = a OP k`, `a` not `b`). `$glob`:
/// `FuseGlobalIntBitwise` (`a = globals[d]; b = k; c = a OP k`). `$store`:
/// `FuseIntBitwiseStoreGlobal` (`b = k; c = a OP k; globals[d] = c`, `a`
/// not `b`, into a slot a plain store writes). Two Int32s whose result is
/// one are each handler's own case; Numbers ToInt32 takes without the
/// general conversion (`Vm::fused_bitwise`'s inline cases), and a result
/// that is a double, are its `s_` twin's.
macro_rules! bitwise_ops {
    ($($reg:ident, $sreg:ident, $lit:ident, $slit:ident, $glob:ident, $sglob:ident, $store:ident, $sstore:ident,
       $fast:expr, $full:expr;)*) => {
        $(
            slow!($sreg, |cx| {
                let Some((ix, iy)) = int32s(cx.get(cx.a()), cx.get(cx.b())) else { return out(cx) };
                let f: fn(i32, i32) -> Value = $full;
                cx.put(cx.c(), f(ix, iy).bits());
                go(cx, cx.after(1))
            });
            h!($reg, |cx| {
                let (x, y) = (cx.get(cx.a()), cx.get(cx.b()));
                let f: fn(i32, i32) -> u64 = $fast;
                if ints(x, y) {
                    cx.put(cx.c(), f(x as i32, y as i32));
                    return go(cx, cx.after(1));
                }
                again!(cx, $sreg)
            });
            slow!($slit, |cx| {
                let (x, k) = (cx.get(cx.a()), cx.k());
                cx.put(cx.b(), k);
                let Some((ix, ik)) = int32s(x, k) else { return out(cx) };
                let f: fn(i32, i32) -> Value = $full;
                cx.put(cx.c(), f(ix, ik).bits());
                go(cx, cx.after(2))
            });
            h!($lit, |cx| {
                let (x, k) = (cx.get(cx.a()), cx.k());
                let f: fn(i32, i32) -> u64 = $fast;
                if is_int(x) {
                    cx.put(cx.b(), k);
                    cx.put(cx.c(), f(x as i32, k as i32));
                    return go(cx, cx.after(2));
                }
                again!(cx, $slit)
            });
            slow!($sglob, |cx| {
                let (g, k) = (*cx.global(cx.d()), cx.k());
                let Some((ig, ik)) = int32s(g, k) else { return out(cx) };
                let f: fn(i32, i32) -> Value = $full;
                cx.put(cx.a(), g);
                cx.put(cx.b(), k);
                cx.put(cx.c(), f(ig, ik).bits());
                go(cx, cx.after(3))
            });
            h!($glob, |cx| {
                let (g, k) = (*cx.global(cx.d()), cx.k());
                let f: fn(i32, i32) -> u64 = $fast;
                if is_int(g) {
                    cx.put(cx.a(), g);
                    cx.put(cx.b(), k);
                    cx.put(cx.c(), f(g as i32, k as i32));
                    return go(cx, cx.after(3));
                }
                again!(cx, $sglob)
            });
            slow!($sstore, |cx| {
                let (x, k) = (cx.get(cx.a()), cx.k());
                let slot = cx.global(cx.d());
                if *slot == UNINIT {
                    return out(cx);
                }
                let Some((ix, ik)) = int32s(x, k) else { return out(cx) };
                let f: fn(i32, i32) -> Value = $full;
                let r = f(ix, ik).bits();
                cx.put(cx.b(), k);
                cx.put(cx.c(), r);
                *slot = r;
                go(cx, cx.after(3))
            });
            h!($store, |cx| {
                let (x, k) = (cx.get(cx.a()), cx.k());
                let slot = cx.global(cx.d());
                let f: fn(i32, i32) -> u64 = $fast;
                if is_int(x) && *slot != UNINIT {
                    let r = f(x as i32, k as i32);
                    cx.put(cx.b(), k);
                    cx.put(cx.c(), r);
                    *slot = r;
                    return go(cx, cx.after(3));
                }
                again!(cx, $sstore)
            });
        )*
    };
}
bitwise_ops! {
    h_and, s_and, h_li_and, s_li_and, h_gl_and, s_gl_and, h_st_and, s_st_and,
        |x, y| int(x & y), |x, y| Value::int(x & y);
    h_or, s_or, h_li_or, s_li_or, h_gl_or, s_gl_or, h_st_or, s_st_or,
        |x, y| int(x | y), |x, y| Value::int(x | y);
    h_xor, s_xor, h_li_xor, s_li_xor, h_gl_xor, s_gl_xor, h_st_xor, s_st_xor,
        |x, y| int(x ^ y), |x, y| Value::int(x ^ y);
    h_shl, s_shl, h_li_shl, s_li_shl, h_gl_shl, s_gl_shl, h_st_shl, s_st_shl,
        |x, y| int(x.wrapping_shl(y as u32 & 31)), |x, y| Value::int(x.wrapping_shl(y as u32 & 31));
    h_shr, s_shr, h_li_shr, s_li_shr, h_gl_shr, s_gl_shr, h_st_shr, s_st_shr,
        |x, y| int(x >> (y as u32 & 31)), |x, y| Value::int(x >> (y as u32 & 31));
    // `>>>` answers a uint32: an Int32 below 2^31, a double above.
}

/// Fast `ToUint32` for `>>>` left operand: handles both Int32 and doubles in
/// `[0, 2^32)` (the exact range previous `>>> 0` operations produce) without
/// calling `s_*_ushr` / `number_int32`.
#[inline(always)]
fn ushr_lhs_u32(x: u64) -> Option<u32> {
    if is_int(x) {
        return Some(x as i32 as u32);
    }
    if is_double(x) {
        let d = f64::from_bits(x);
        if d >= 0.0 && d < 4_294_967_296.0 {
            return Some(d as u32);
        }
    }
    None
}

#[inline(always)]
fn ushr_pack(u: u32) -> u64 {
    // Every u32 converts exactly. Select the canonical representation
    // without branching on the often unpredictable top bit of the result.
    let high = ((u as i32) >> 31) as u64;
    (int(u as i32) & !high) | ((u as f64).to_bits() & high)
}

slow!(s_ushr, |cx| {
    let Some((ix, iy)) = int32s(cx.get(cx.a()), cx.get(cx.b())) else { return out(cx) };
    cx.put(cx.c(), ushr_pack((ix as u32) >> (iy as u32 & 31)));
    go(cx, cx.after(1))
});
h!(h_ushr, |cx| {
    let (x, y) = (cx.get(cx.a()), cx.get(cx.b()));
    if is_int(y) {
        if let Some(ux) = ushr_lhs_u32(x) {
            cx.put(cx.c(), ushr_pack(ux >> (y as u32 & 31)));
            return go(cx, cx.after(1));
        }
    }
    again!(cx, s_ushr)
});
slow!(s_li_ushr, |cx| {
    let (x, k) = (cx.get(cx.a()), cx.k());
    cx.put(cx.b(), k);
    let Some((ix, ik)) = int32s(x, k) else { return out(cx) };
    cx.put(cx.c(), ushr_pack((ix as u32) >> (ik as u32 & 31)));
    go(cx, cx.after(2))
});
h!(h_li_ushr, |cx| {
    let (x, k) = (cx.get(cx.a()), cx.k());
    if let Some(ux) = ushr_lhs_u32(x) {
        cx.put(cx.b(), k);
        cx.put(cx.c(), ushr_pack(ux >> (k as u32 & 31)));
        return go(cx, cx.after(2));
    }
    again!(cx, s_li_ushr)
});
slow!(s_gl_ushr, |cx| {
    let (g, k) = (*cx.global(cx.d()), cx.k());
    let Some((ig, ik)) = int32s(g, k) else { return out(cx) };
    cx.put(cx.a(), g);
    cx.put(cx.b(), k);
    cx.put(cx.c(), ushr_pack((ig as u32) >> (ik as u32 & 31)));
    go(cx, cx.after(3))
});
h!(h_gl_ushr, |cx| {
    let (g, k) = (*cx.global(cx.d()), cx.k());
    if let Some(ug) = ushr_lhs_u32(g) {
        cx.put(cx.a(), g);
        cx.put(cx.b(), k);
        cx.put(cx.c(), ushr_pack(ug >> (k as u32 & 31)));
        return go(cx, cx.after(3));
    }
    again!(cx, s_gl_ushr)
});
slow!(s_st_ushr, |cx| {
    let (x, k) = (cx.get(cx.a()), cx.k());
    let slot = cx.global(cx.d());
    if *slot == UNINIT {
        return out(cx);
    }
    let Some((ix, ik)) = int32s(x, k) else { return out(cx) };
    let r = ushr_pack((ix as u32) >> (ik as u32 & 31));
    cx.put(cx.b(), k);
    cx.put(cx.c(), r);
    *slot = r;
    go(cx, cx.after(3))
});
h!(h_st_ushr, |cx| {
    let (x, k) = (cx.get(cx.a()), cx.k());
    let slot = cx.global(cx.d());
    if *slot != UNINIT {
        if let Some(ux) = ushr_lhs_u32(x) {
            let r = ushr_pack(ux >> (k as u32 & 31));
            cx.put(cx.b(), k);
            cx.put(cx.c(), r);
            *slot = r;
            return go(cx, cx.after(3));
        }
    }
    again!(cx, s_st_ushr)
});

/// The handler of `op` in a family of six (`[and, or, xor, shl, shr, ushr]`).
fn bitwise_handler(op: BitwiseOp, family: [Handler; 6]) -> Handler {
    family[match op {
        BitwiseOp::And => 0,
        BitwiseOp::Or => 1,
        BitwiseOp::Xor => 2,
        BitwiseOp::Shl => 3,
        BitwiseOp::Shr => 4,
        BitwiseOp::Ushr => 5,
    }]
}

/// Whether two values are strictly equal, as the dispatch arms decide it
/// (`Vm::strict_eq_fast`: two strings by their text).
#[inline(always)]
unsafe fn strict_eq(cx: Cx, x: u64, y: u64) -> bool {
    cx.vm().strict_eq_fast(Value::from_bits(x), Value::from_bits(y))
}

slow!(s_eq, |cx| {
    let eq = strict_eq(cx, cx.get(cx.a()), cx.get(cx.b()));
    cx.put(cx.c(), BOOL | (eq as u64 ^ cx.k()));
    go(cx, cx.after(1))
});

h!(
    /// `Eq` / `Ne`: `c = (a === b)`, negated when `k` is 1. Two Int32s are
    /// its own case.
    h_eq,
    |cx| {
        let (x, y) = (cx.get(cx.a()), cx.get(cx.b()));
        if !ints(x, y) {
            return again!(cx, s_eq);
        }
        cx.put(cx.c(), BOOL | ((x == y) as u64 ^ cx.k()));
        go(cx, cx.after(1))
    }
);

/// A relational operator on two Numbers that are not both Int32s: `None`
/// for anything else.
macro_rules! number_cmp {
    ($x:expr, $y:expr, $cmp:tt) => {{
        let (vx, vy) = (Value::from_bits($x), Value::from_bits($y));
        if vx.is_number() && vy.is_number() {
            Some(vx.as_f64() $cmp vy.as_f64())
        } else {
            None
        }
    }};
}

/// `Lt`, `Le`, `Gt`, `Ge` on two Numbers: `c = a OP b`.
macro_rules! relational {
    ($name:ident, $slow:ident, $cmp:tt) => {
        slow!($slow, |cx| {
            let Some(r) = number_cmp!(cx.get(cx.a()), cx.get(cx.b()), $cmp) else { return out(cx) };
            cx.put(cx.c(), BOOL | r as u64);
            go(cx, cx.after(1))
        });
        h!($name, |cx| {
            let (x, y) = (cx.get(cx.a()), cx.get(cx.b()));
            if !ints(x, y) {
                return again!(cx, $slow);
            }
            cx.put(cx.c(), BOOL | ((x as i32) $cmp (y as i32)) as u64);
            go(cx, cx.after(1))
        });
    };
}
relational!(h_lt, s_lt, <);
relational!(h_le, s_le, <=);
relational!(h_gt, s_gt, >);
relational!(h_ge, s_ge, >=);

/// `JumpIfNotLt` / `JumpIfNotLe` on two Numbers: on to the next position
/// when `a OP b`, else to the target.
macro_rules! cmp_jump {
    ($name:ident, $slow:ident, $cmp:tt) => {
        slow!($slow, |cx| {
            let Some(r) = number_cmp!(cx.get(cx.a()), cx.get(cx.b()), $cmp) else { return out(cx) };
            go(cx, if r { cx.after(1) } else { cx.target() })
        });
        h!($name, |cx| {
            let (x, y) = (cx.get(cx.a()), cx.get(cx.b()));
            if !ints(x, y) {
                return again!(cx, $slow);
            }
            go(cx, if (x as i32) $cmp (y as i32) { cx.after(1) } else { cx.target() })
        });
    };
}
cmp_jump!(h_jump_not_lt, s_jump_not_lt, <);
cmp_jump!(h_jump_not_le, s_jump_not_le, <=);

/// `FuseIntCmpJump`: `b = k`, then on two positions when `a OP k`, else to
/// the target (`a` is not `b`).
macro_rules! int_cmp_jump {
    ($name:ident, $slow:ident, $cmp:tt) => {
        slow!($slow, |cx| {
            let (x, k) = (cx.get(cx.a()), cx.k());
            cx.put(cx.b(), k);
            let vx = Value::from_bits(x);
            if !vx.is_double() {
                return out(cx);
            }
            go(cx, if vx.as_f64() $cmp (k as i32 as f64) { cx.after(2) } else { cx.target() })
        });
        h!($name, |cx| {
            let (x, k) = (cx.get(cx.a()), cx.k());
            if !is_int(x) {
                return again!(cx, $slow);
            }
            cx.put(cx.b(), k);
            go(cx, if (x as i32) $cmp (k as i32) { cx.after(2) } else { cx.target() })
        });
    };
}
int_cmp_jump!(h_int_lt_jump, s_int_lt_jump, <);
int_cmp_jump!(h_int_le_jump, s_int_le_jump, <=);

#[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
h!(
    /// `d + (a & k)` and an optional `| 0`. On overflow the unfused
    /// addition must still put its exact double result in the sum register.
    h_mask_add<const TRUNC: usize>,
    |cx| {
        let (x, y) = (cx.get(cx.a()), cx.get(cx.d()));
        if !ints(x, y) {
            return again!(cx, h_li_and);
        }
        let mask = cx.k();
        let part = (x & mask) as i32;
        let Some(sum) = (y as i32).checked_add(part) else {
            return again!(cx, h_li_and);
        };
        let add = Cx { op: cx.after(2), ..cx };
        cx.put(cx.b(), mask);
        if TRUNC != 0 {
            // The zero literal overwrites the masked temporary. Nothing
            // observes it between the integer addition and the cast.
            let cast = Cx { op: cx.after(3), ..cx };
            cx.put(add.c(), int(sum));
            cx.put(cx.c(), int(0));
            cx.put(cast.c(), int(sum));
            return go(cx, cx.after(5));
        }
        cx.put(cx.c(), int(part));
        cx.put(add.c(), int(sum));
        go(cx, cx.after(3))
    }
);

#[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
h!(
    /// A mask and the following strict literal comparison branch. The
    /// comparison keeps its normal position, including its relative target.
    h_mask_branch<const WHEN: usize>,
    |cx| {
        let x = cx.get(cx.a());
        if !is_int(x) {
            return again!(cx, h_li_and);
        }
        let mask = cx.k();
        let masked = int((x & mask) as i32);
        cx.put(cx.b(), mask);
        cx.put(cx.c(), masked);
        let cmp = Cx { op: cx.after(2), ..cx };
        let eq = masked == cmp.k();
        cmp.put(cmp.b(), cmp.k());
        cmp.put(cmp.c(), BOOL | eq as u64);
        go(cx, if eq == (WHEN != 0) { cmp.target() } else { cmp.after(3) })
    }
);

#[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
h!(
    /// `x ^ (x >>> n)` with an effective nonzero shift. In this case the
    /// intermediate is always a signed-representable nonnegative integer.
    h_shift_xor,
    |cx| {
        let x = cx.get(cx.a());
        if !is_int(x) {
            return again!(cx, h_li_ushr);
        }
        let k = cx.k();
        let shifted = (x as u32) >> (k as u32 & 31);
        cx.put(cx.b(), k);
        cx.put(cx.c(), int(shifted as i32));
        cx.put(cx.d(), int((x as u32 ^ shifted) as i32));
        go(cx, cx.after(3))
    }
);

/// `a === k` for an Int32 literal's bits `k`: an Int of that value or a
/// double equal to it.
#[inline(always)]
fn eq_lit(x: u64, k: u64) -> bool {
    let vx = Value::from_bits(x);
    if is_int(x) {
        x == k
    } else {
        vx.is_double() && vx.as_f64() == k as i32 as f64
    }
}

h!(
    /// `FuseIntEqJump`: `b = k; c = (a === k)`; to the target when equal,
    /// else on three positions.
    h_int_eq_jump,
    |cx| {
        let (x, k) = (cx.get(cx.a()), cx.k());
        cx.put(cx.b(), k);
        let r = eq_lit(x, k);
        cx.put(cx.c(), BOOL | r as u64);
        go(cx, if r { cx.target() } else { cx.after(3) })
    }
);

h!(
    /// `FuseIntNeJump`: as `h_int_eq_jump`, to the target when not equal.
    h_int_ne_jump,
    |cx| {
        let (x, k) = (cx.get(cx.a()), cx.k());
        cx.put(cx.b(), k);
        let r = eq_lit(x, k);
        cx.put(cx.c(), BOOL | r as u64);
        go(cx, if r { cx.after(3) } else { cx.target() })
    }
);

slow!(s_eq_jump, |cx| {
    let eq = strict_eq(cx, cx.get(cx.a()), cx.get(cx.b()));
    let k = cx.k();
    let r = eq as u64 ^ (k & 1);
    cx.put(cx.c(), BOOL | r);
    go(cx, if r == k >> 1 { cx.target() } else { cx.after(2) })
});

/// Whether `bits` is a tagged non-double value (`Int`/`Bool`/`Null`/
/// `SmallBigInt`/`Undefined`/`Heap`: top16 in `0x7FF9..=0x7FFD`, never NaN).
#[inline(always)]
fn is_tagged_non_double(bits: u64) -> bool {
    (bits >> 48).wrapping_sub(0x7FF9) <= 4
}

/// Whether `bits` is a canonical bit-unique tag (`Bool`/`Null`/`SmallBigInt`/
/// `Undefined`: top16 in `0x7FFA..=0x7FFC`), which is `===` only to identical bits.
#[inline(always)]
fn is_bit_unique_tag(bits: u64) -> bool {
    (bits >> 48).wrapping_sub(0x7FFA) <= 2
}

h!(
    /// `FuseEqJump`: `c = (a === b)` negated when bit 0 of `k`; to the
    /// target (forward) when that equals bit 1 of `k`, else on two. Handles
    /// identical tagged values, two Int32s, and comparisons against
    /// `null`/`undefined`/`bool`/`SmallBigInt` inline without bouncing.
    h_eq_jump,
    |cx| {
        let (x, y) = (cx.get(cx.a()), cx.get(cx.b()));
        let eq = if x == y && is_tagged_non_double(x) {
            1u64
        } else if ints(x, y) || is_bit_unique_tag(x) || is_bit_unique_tag(y) {
            0u64
        } else {
            return again!(cx, s_eq_jump);
        };
        let k = cx.k();
        let r = eq ^ (k & 1);
        cx.put(cx.c(), BOOL | r);
        go(cx, if r == k >> 1 { cx.target() } else { cx.after(2) })
    }
);

/// What a branch on `bits` takes (`Vm::jump_condition`).
#[inline(always)]
unsafe fn truth(cx: Cx, bits: u64) -> bool {
    cx.vm().jump_condition(Value::from_bits(bits))
}

/// Whether `bits` are a boolean's.
#[inline(always)]
fn is_bool(bits: u64) -> bool {
    bits >> 1 == BOOL >> 1
}

slow!(s_jump_if, |cx| {
    let t = truth(cx, cx.get(cx.a()));
    go(cx, if t as u64 == cx.k() { cx.target() } else { cx.after(1) })
});

h!(
    /// A forward `JumpIfFalse` (`k` 0) or `JumpIfTrue` (`k` 1). Handles
    /// booleans, `null`, `undefined`, and Int32 inline without bouncing.
    h_jump_if,
    |cx| {
        let x = cx.get(cx.a());
        let t = if is_bool(x) {
            x & 1
        } else if x == Value::NULL.bits() || x == Value::UNDEFINED.bits() {
            0
        } else if is_int(x) {
            (x as i32 != 0) as u64
        } else {
            return again!(cx, s_jump_if);
        };
        go(cx, if t == cx.k() { cx.target() } else { cx.after(1) })
    }
);

slow!(s_jump_if_back, |cx| {
    if truth(cx, cx.get(cx.a())) as u64 == cx.k() {
        return back(cx, cx.target());
    }
    go(cx, cx.after(1))
});

h!(
    /// A backward `JumpIfFalse` / `JumpIfTrue`: a `do … while`'s back-edge
    /// when taken. A boolean is its own case.
    h_jump_if_back,
    |cx| {
        let x = cx.get(cx.a());
        if !is_bool(x) {
            return again!(cx, s_jump_if_back);
        }
        if x & 1 == cx.k() {
            return back(cx, cx.target());
        }
        go(cx, cx.after(1))
    }
);

h!(h_jump, |cx| { go(cx, cx.target()) });

h!(
    /// A backward `Jump`: a loop's back-edge.
    h_jump_back,
    |cx| { back(cx, cx.target()) }
);

slow!(s_add_int_jump, |cx| {
    let Some(r) = add_lit(cx.get(cx.a()), cx.k()) else { return out(cx) };
    cx.put(cx.c(), r);
    back(cx, cx.target())
});

h!(
    /// `FuseAddIntJump`: `c = a + k` on a Number, and the back-edge.
    h_add_int_jump,
    |cx| {
        let Some(r) = add_lit_int(cx.get(cx.a()), cx.k()) else { return again!(cx, s_add_int_jump) };
        cx.put(cx.c(), r);
        back(cx, cx.target())
    }
);

slow!(s_not, |cx| {
    let t = truth(cx, cx.get(cx.a()));
    cx.put(cx.c(), BOOL | !t as u64);
    go(cx, cx.after(1))
});

h!(
    /// `Not`: `c = !a`. A boolean is its own case.
    h_not,
    |cx| {
        let x = cx.get(cx.a());
        if !is_bool(x) {
            return again!(cx, s_not);
        }
        cx.put(cx.c(), x ^ 1);
        go(cx, cx.after(1))
    }
);

slow!(s_not_jump, |cx| {
    let r = !truth(cx, cx.get(cx.a())) as u64;
    cx.put(cx.c(), BOOL | r);
    go(cx, if r == cx.k() { cx.target() } else { cx.after(2) })
});

h!(
    /// `FuseNotJump`: `c = !a`; to the target (forward) when that equals
    /// `k`, else on two positions. A boolean is its own case.
    h_not_jump,
    |cx| {
        let x = cx.get(cx.a());
        if !is_bool(x) {
            return again!(cx, s_not_jump);
        }
        let r = (x ^ 1) & 1;
        cx.put(cx.c(), BOOL | r);
        go(cx, if r == cx.k() { cx.target() } else { cx.after(2) })
    }
);

heavy!(
    /// `LoadConst` of a string: `c` = the constant `k` of the function, as
    /// the dispatch arm resolves it (its first read interns it).
    h_load_const_heavy,
    b_load_const,
    |cx, go, out| {
        let vm = cx.vm();
        let v = vm.resolve_const_slot(vm.lite.loops.func, cx.k() as u32);
        cx.put(cx.c(), v.bits());
        go(cx, cx.after(1))
    }
);

h!(
    /// `LoadConst` of a string: its resolved value from the constant cache
    /// (`resolve_const_string`'s first step), read inline; a constant not
    /// resolved yet, or the cache off, is `h_load_const_heavy`'s.
    h_load_const,
    |cx| {
        let vm = cx.vm();
        if vm.const_string_cache_enabled {
            if let Some(&v) = vm
                .const_string_dense
                .get(vm.lite.loops.func as usize)
                .and_then(|f| f.get(cx.k() as usize))
            {
                if !v.is_undefined() {
                    cx.put(cx.c(), v.bits());
                    return go(cx, cx.after(1));
                }
            }
        }
        again!(cx, h_load_const_heavy)
    }
);

heavy!(
    /// `FuseConstEqJump`: `b` = the constant in the low half of `k`;
    /// `c = (a === b)`; to the target when that equals bit 32 of `k`, else
    /// on three positions.
    h_const_eq_jump,
    b_const_eq_jump,
    |cx, go, out| {
        let vm = cx.vm();
        let k = cx.k();
        let lit = vm.resolve_const_slot(vm.lite.loops.func, k as u32);
        cx.put(cx.b(), lit.bits());
        let r = vm.strict_eq_fast(Value::from_bits(cx.get(cx.a())), lit);
        cx.put(cx.c(), BOOL | r as u64);
        go(cx, if r as u64 == k >> 32 { cx.target() } else { cx.after(3) })
    }
);

h!(
    /// `Neg`: `c = -a` on a Number (an Int32's zero and minimum negate to
    /// doubles).
    h_neg,
    |cx| {
        let x = cx.get(cx.a());
        let vx = Value::from_bits(x);
        let r = if is_int(x) {
            match x as i32 {
                0 => Value::num(-0.0),
                i => match i.checked_neg() {
                    Some(v) => Value::int(v),
                    None => Value::num(-(i as f64)),
                },
            }
        } else if vx.is_double() {
            Value::num(-vx.as_f64())
        } else {
            return out(cx);
        };
        cx.put(cx.c(), r.bits());
        go(cx, cx.after(1))
    }
);

// ── a script's globals ──
// The runner is entered only while every initialized global slot is plain
// (`Vm::loop_globals_plain`), and no handler can change that, so a slot's
// read is its value unless it was never initialized, and a store to an
// initialized slot is the write.

h!(
    /// `LoadGlobal`: `c = globals[d]`.
    h_load_global,
    |cx| {
        let g = *cx.global(cx.d());
        if g == UNINIT {
            return out(cx);
        }
        cx.put(cx.c(), g);
        go(cx, cx.after(1))
    }
);

#[cfg(all(feature = "jit", target_arch = "x86_64"))]
h!(
    /// Load a global array and index it with a local or a second global.
    /// The original GetIndex stays independently executable on a miss, so
    /// holes, accessors and TypedArrays retain their normal dispatch.
    h_global_index<const SECOND_GLOBAL: usize>,
    |cx| {
        let array = *cx.global(cx.d());
        let key = if SECOND_GLOBAL == 1 { *cx.global(cx.k() as u32) } else { cx.get(cx.a()) };
        let obj = Value::from_bits(array);
        if obj.is_heap() && is_int(key) && key as i32 >= 0 {
            if let Some(v) = cx.vm().heap.arr_mirror_get_fast(obj.heap_index(), key as i32 as usize) {
                cx.put(cx.c(), array);
                if SECOND_GLOBAL == 1 {
                    cx.put(cx.a(), key);
                }
                cx.put(cx.b(), v.bits());
                return go(cx, cx.after(2 + SECOND_GLOBAL));
            }
        }
        if SECOND_GLOBAL == 1 {
            again!(cx, h_load_global2)
        } else {
            again!(cx, h_load_global)
        }
    }
);

h!(
    /// Load a global and the following DataView property together. On a miss
    /// leave the property read to its own handler, preserving the global load.
    h_global_get_dv,
    |cx| {
        let g = *cx.global(cx.d());
        let v = Value::from_bits(g);
        if v.is_heap() {
            if let Some(bits) = cx.vm().dataview_proto_read_slot(v.heap_index(), cx.k() as usize) {
                cx.put(cx.c(), g);
                cx.put(cx.a(), bits);
                return go(cx, cx.after(2));
            }
        }
        again!(cx, h_load_global)
    }
);

h!(
    /// `StoreGlobal`, `StoreGlobalStrict`, `StoreGlobalResolved`:
    /// `globals[d] = a`.
    h_store_global,
    |cx| {
        let slot = cx.global(cx.d());
        if *slot == UNINIT {
            return out(cx);
        }
        *slot = cx.get(cx.a());
        go(cx, cx.after(1))
    }
);

h!(
    /// `FuseLoadGlobal2`: `c = globals[d]; a = globals[k]`.
    h_load_global2,
    |cx| {
        let (g, g2) = (*cx.global(cx.d()), *cx.global(cx.k() as u32));
        if g == UNINIT || g2 == UNINIT {
            return out(cx);
        }
        cx.put(cx.c(), g);
        cx.put(cx.a(), g2);
        go(cx, cx.after(2))
    }
);

h!(
    /// Two global loads and a forward loop test. Keep the ordinary load
    /// operands intact so doubles, coercions and TDZ take their usual path.
    h_globals_lt_jump,
    |cx| {
        let (x, y) = (*cx.global(cx.d()), *cx.global(cx.k() as u32));
        if !ints(x, y) {
            return again!(cx, h_load_global2);
        }
        cx.put(cx.c(), x);
        cx.put(cx.a(), y);
        go(cx, cx.after(if (x as i32) < (y as i32) { 3 } else { (cx.k() >> 32) as usize }))
    }
);

#[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
h!(
    /// `x ^= x << n` or `x ^= x >>> n` on a plain global. Both loads
    /// observe the same value. The integer path cannot run user code.
    h_global_shift_xor<const RIGHT: usize>,
    |cx| {
        let slot = cx.global(cx.d());
        let x = *slot;
        if !is_int(x) {
            return again!(cx, h_load_global2);
        }
        let shift = Cx { op: cx.after(2), ..cx };
        let n = shift.k() as u32 & 31;
        let bits = if RIGHT != 0 { (x as u32) >> n } else { (x as u32) << n };
        let result = int((x as u32 ^ bits) as i32);
        cx.put(cx.c(), x);
        cx.put(cx.a(), x);
        shift.put(shift.b(), shift.k());
        shift.put(shift.c(), int(bits as i32));
        cx.put(cx.c(), result);
        *slot = result;
        go(cx, cx.after(6))
    }
);

/// `FuseGlobalCmpJump`: `c = globals[k]`, then on two positions when
/// `a OP c`, else to the target (`a` is not `c`), for two Numbers.
macro_rules! global_cmp_jump {
    ($name:ident, $slow:ident, $cmp:tt) => {
        slow!($slow, |cx| {
            let (x, g) = (cx.get(cx.a()), *cx.global(cx.k() as u32));
            let Some(r) = number_cmp!(x, g, $cmp) else { return out(cx) };
            cx.put(cx.c(), g);
            go(cx, if r { cx.after(2) } else { cx.target() })
        });
        h!($name, |cx| {
            let (x, g) = (cx.get(cx.a()), *cx.global(cx.k() as u32));
            if !ints(x, g) {
                return again!(cx, $slow);
            }
            cx.put(cx.c(), g);
            go(cx, if (x as i32) $cmp (g as i32) { cx.after(2) } else { cx.target() })
        });
    };
}
global_cmp_jump!(h_global_lt_jump, s_global_lt_jump, <);
global_cmp_jump!(h_global_le_jump, s_global_le_jump, <=);

slow!(s_load_global_add_int, |cx| {
    let g = *cx.global(cx.d());
    if g == UNINIT {
        return out(cx);
    }
    cx.put(cx.b(), g);
    // After the write: `a` may be `b`.
    let Some(r) = add_lit(cx.get(cx.a()), cx.k()) else { return out(cx) };
    cx.put(cx.c(), r);
    go(cx, cx.after(2))
});

h!(
    /// `FuseLoadGlobalAddInt`: `b = globals[d]; c = a + k`.
    h_load_global_add_int,
    |cx| {
        let g = *cx.global(cx.d());
        if g == UNINIT {
            return out(cx);
        }
        cx.put(cx.b(), g);
        // After the write: `a` may be `b`.
        let Some(r) = add_lit_int(cx.get(cx.a()), cx.k()) else { return again!(cx, s_load_global_add_int) };
        cx.put(cx.c(), r);
        go(cx, cx.after(2))
    }
);

slow!(s_global_int_lt_jump, |cx| {
    let (g, k) = (*cx.global(cx.c()), cx.k());
    let vg = Value::from_bits(g);
    if !vg.is_double() {
        return out(cx);
    }
    cx.put(cx.a(), g);
    cx.put(cx.b(), k);
    go(cx, if vg.as_f64() < k as i32 as f64 { cx.after(3) } else { cx.target() })
});

h!(
    /// `FuseGlobalIntCmpJump`: `a = globals[c]; b = k`, then on three
    /// positions when `a < k`, else to the target, on a global Number.
    h_global_int_lt_jump,
    |cx| {
        let (g, k) = (*cx.global(cx.c()), cx.k());
        if !is_int(g) {
            return again!(cx, s_global_int_lt_jump);
        }
        cx.put(cx.a(), g);
        cx.put(cx.b(), k);
        go(cx, if (g as i32) < (k as i32) { cx.after(3) } else { cx.target() })
    }
);

slow!(s_global_inc_jump, |cx| {
    let slot = cx.global(cx.a());
    let Some(r) = add_lit(*slot, cx.k()) else { return out(cx) };
    cx.put(cx.c(), r);
    *slot = r;
    back(cx, cx.target())
});

h!(
    /// `FuseGlobalIncJump`: `c = globals[a] + k; globals[a] = c` on a
    /// global Number, and the back-edge.
    h_global_inc_jump,
    |cx| {
        let slot = cx.global(cx.a());
        let Some(r) = add_lit_int(*slot, cx.k()) else { return again!(cx, s_global_inc_jump) };
        cx.put(cx.c(), r);
        *slot = r;
        back(cx, cx.target())
    }
);

slow!(s_global_inc, |cx| {
    let slot = cx.global(cx.a());
    let Some(r) = add_lit(*slot, cx.k()) else { return out(cx) };
    cx.put(cx.c(), r);
    *slot = r;
    go(cx, cx.after(3))
});

h!(
    /// `FuseGlobalInc`: as `h_global_inc_jump`, on three positions.
    h_global_inc,
    |cx| {
        let slot = cx.global(cx.a());
        let Some(r) = add_lit_int(*slot, cx.k()) else { return again!(cx, s_global_inc) };
        cx.put(cx.c(), r);
        *slot = r;
        go(cx, cx.after(3))
    }
);

// ── elements, properties, calls that are leaves ──

heavy!(
    /// `GetIndex` past its light fast path (`h_get_index`): populate
    /// `ta_read_cache` / `arr_mirror`, fallback dense array read, or general `get_index`.
    #[inline(never)]
    h_get_index_heavy,
    b_get_index,
    |cx, go, out| {
        let vm = cx.vm();
        let (o, k) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        let leaf = if !o.is_heap() {
            None
        } else {
            let idx = o.heap_index();
            match vm.heap.get(idx) {
                HeapObj::TypedArray { kind, .. } => {
                    let kind = *kind;
                    match array_index(k) {
                        Some(i) => {
                            let r = vm.ta_interp_numeric_get_idx(idx, i);
                            if r.is_some() {
                                let cur = (*cx.op).h as usize;
                                if cur == h_get_index as *const () as usize {
                                    (*(cx.op as *mut Op)).h = match kind {
                                        7 => h_get_index_f32,
                                        8 => h_get_index_f64,
                                        _ => h_get_index_ta,
                                    };
                                } else if (cur == h_get_index_f32 as *const () as usize && kind != 7)
                                    || (cur == h_get_index_f64 as *const () as usize && kind != 8)
                                {
                                    (*(cx.op as *mut Op)).h = h_get_index_ta;
                                }
                            }
                            r
                        }
                        None => None,
                    }
                }
                HeapObj::Object(_) if k.is_heap() => {
                    if let Some(v) = vm.keyed_memo_get(idx, k.heap_index()) {
                        if (*cx.op).h as usize == h_get_index as *const () as usize {
                            (*(cx.op as *mut Op)).h = h_get_index_keyed;
                        }
                        Some(v)
                    } else {
                        None
                    }
                }
                HeapObj::Array(_) => {
                    let r = vm.interp_dense_int_get(o, k);
                    #[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
                    if r.is_some()
                        && !vm.heap.arr_mirror_live(idx)
                        && (vm.arr_props.is_empty() || !vm.arr_props.contains_key(&idx))
                        && (vm.arguments_objs.is_empty() || !vm.arguments_objs.contains_key(&idx))
                        && (vm.array_js_len.is_empty() || !vm.array_js_len.contains_key(&idx))
                        && (vm.array_length_nonwritable.is_empty()
                            || !vm.array_length_nonwritable.contains(&idx))
                    {
                        vm.heap.repair_arr_mirror(idx);
                    }
                    r
                }
                _ => None,
            }
        };
        match leaf {
            Some(r) => {
                cx.put(cx.c(), r.bits());
                go(cx, cx.after(1))
            }
            None => finish(cx, vm.get_index(o, k)),
        }
    }
);

h!(
    /// `GetIndex`: `c = a[b]` light handler — dense settled array via
    /// `arr_mirror` alone (tiny prologue, zero XMM/TypedArray register
    /// pressure); anything else tail-calls `h_get_index_heavy` (which repairs
    /// `arr_mirror` or self-specializes TypedArray sites to `h_get_index_ta`).
    #[inline(never)]
    h_get_index,
    |cx| {
        #[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
        {
            let (o, kb) = (Value::from_bits(cx.get(cx.a())), cx.get(cx.b()));
            if o.is_heap() && is_int(kb) {
                let ki = kb as i32;
                if ki >= 0 {
                    if let Some(v) = cx.vm().heap.arr_mirror_get_fast(o.heap_index(), ki as usize) {
                        cx.put(cx.c(), v.bits());
                        return go(cx, cx.after(1));
                    }
                }
            }
        }
        again!(cx, h_get_index_heavy)
    }
);

h!(
    /// `GetIndex` specialized for `Float32Array` sites (`kind == 7`): avoids
    /// `TaReadSlot::read_in_bounds`'s 9-way kind switch on neural/vector loops.
    #[inline(never)]
    h_get_index_f32,
    |cx| {
        let (o, kb) = (Value::from_bits(cx.get(cx.a())), cx.get(cx.b()));
        if o.is_heap() && is_int(kb) {
            let ki = kb as i32;
            if ki >= 0 {
                let vm = cx.vm();
                let idx = o.heap_index();
                let slot = vm.ta_read_cache[super::ta_read_cache_slot(idx)];
                if slot.ta_idx == idx && slot.epoch == vm.ab_detach_epoch && slot.kind == 7 {
                    let i = ki as usize;
                    let bits = if i < slot.len {
                        // SAFETY: `slot` is valid for `ab_detach_epoch`, `kind == 7`, and `i < slot.len`.
                        let raw = unsafe { (slot.ptr as *const u32).add(i).read_unaligned().to_le() };
                        if raw == 0 {
                            int(0)
                        } else {
                            Value::num(f32::from_bits(raw) as f64).bits()
                        }
                    } else {
                        Value::UNDEFINED.bits()
                    };
                    cx.put(cx.c(), bits);
                    return go(cx, cx.after(1));
                }
            }
        }
        again!(cx, h_get_index_heavy)
    }
);

h!(
    /// `GetIndex` specialized for `Float64Array` sites (`kind == 8`).
    #[inline(never)]
    h_get_index_f64,
    |cx| {
        let (o, kb) = (Value::from_bits(cx.get(cx.a())), cx.get(cx.b()));
        if o.is_heap() && is_int(kb) {
            let ki = kb as i32;
            if ki >= 0 {
                let vm = cx.vm();
                let idx = o.heap_index();
                let slot = vm.ta_read_cache[super::ta_read_cache_slot(idx)];
                if slot.ta_idx == idx && slot.epoch == vm.ab_detach_epoch && slot.kind == 8 {
                    let i = ki as usize;
                    let bits = if i < slot.len {
                        // SAFETY: `slot` is valid for `ab_detach_epoch`, `kind == 8`, and `i < slot.len`.
                        let raw = unsafe { (slot.ptr as *const u64).add(i).read_unaligned().to_le() };
                        Value::num(f64::from_bits(raw)).bits()
                    } else {
                        Value::UNDEFINED.bits()
                    };
                    cx.put(cx.c(), bits);
                    return go(cx, cx.after(1));
                }
            }
        }
        again!(cx, h_get_index_heavy)
    }
);

h!(
    /// `GetIndex` specialized for keyed object reads (Symbol / string keys via
    /// `keyed_memo_get`) without `heavy!` call overhead.
    #[inline(never)]
    h_get_index_keyed,
    |cx| {
        let (o, k) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        if o.is_heap() && k.is_heap() {
            if let Some(v) = cx.vm().keyed_memo_get(o.heap_index(), k.heap_index()) {
                cx.put(cx.c(), v.bits());
                return go(cx, cx.after(1));
            }
        }
        again!(cx, h_get_index_heavy)
    }
);

h!(
    /// `GetIndex` specialized for TypedArray sites (`ta_read_cache` hit without
    /// `heavy!` call overhead); misses tail-call `h_get_index_heavy`.
    #[inline(never)]
    h_get_index_ta,
    |cx| {
        let (o, kb) = (Value::from_bits(cx.get(cx.a())), cx.get(cx.b()));
        if o.is_heap() && is_int(kb) {
            let ki = kb as i32;
            if ki >= 0 {
                let vm = cx.vm();
                let idx = o.heap_index();
                let slot = vm.ta_read_cache[super::ta_read_cache_slot(idx)];
                if slot.ta_idx == idx && slot.epoch == vm.ab_detach_epoch {
                    let i = ki as usize;
                    let v = if i < slot.len {
                        // SAFETY: `slot` is valid for `ab_detach_epoch` and `i < slot.len`.
                        unsafe { slot.read_in_bounds(i) }
                    } else {
                        Value::UNDEFINED
                    };
                    cx.put(cx.c(), v.bits());
                    return go(cx, cx.after(1));
                }
            }
        }
        again!(cx, h_get_index_heavy)
    }
);

h!(
    /// `HasProp`, not a brand check: `c = a in b` for an index `a` of an
    /// array `b` present in its dense part, the dispatch arm's first answer.
    /// A hole or an index past the end is `s_has_prop`'s.
    h_has_prop,
    |cx| {
        let (k, o) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        if o.is_heap() {
            if let HeapObj::Array(items) = cx.vm().heap.get(o.heap_index()) {
                if let Some(i) = array_index(k) {
                    if i < items.len() && !items[i].is_hole() {
                        cx.put(cx.c(), Value::bool(true).bits());
                        return go(cx, cx.after(1));
                    }
                }
            }
        }
        again!(cx, s_has_prop)
    }
);

h!(
    /// `BitNot`: `c = ~a` for a Number `a`, its ToInt32 inverted, as the
    /// dispatch arm computes it. Anything else (a BigInt, a value whose
    /// conversion runs code) is the arm's.
    h_bit_not,
    |cx| {
        let v = Value::from_bits(cx.get(cx.a()));
        let r = if v.is_int() {
            !v.as_int()
        } else if v.is_double() {
            !super::helpers_num2::to_int32(v.as_f64())
        } else {
            return out(cx);
        };
        cx.put(cx.c(), int(r));
        go(cx, cx.after(1))
    }
);

heavy!(
    /// `IsArray`: `c = Array.isArray(a)` while the callee `b` and its
    /// receiver `d` are the intrinsic, as the dispatch arm answers it
    /// (`Vm::value_is_array_throwing`). Another callee, which the arm calls,
    /// and a revoked Proxy, a TypeError, are the arm's.
    h_is_array,
    b_is_array,
    |cx, go, out| {
        let vm = cx.vm();
        let (callee, this_v) = (Value::from_bits(cx.get(cx.b())), Value::from_bits(cx.get(cx.d())));
        if !vm.static_builtin_is_intrinsic("Array", native::ARR_IS_ARRAY, callee, this_v) {
            return out(cx);
        }
        match vm.value_is_array_throwing(Value::from_bits(cx.get(cx.a()))) {
            Ok(is) => {
                cx.put(cx.c(), Value::bool(is).bits());
                go(cx, cx.after(1))
            }
            Err(_) => out(cx),
        }
    }
);

heavy!(
    /// `ObjectKeys`: `c = Object.keys(a)` while the callee `b` and its
    /// receiver `d` are the intrinsic, for an object that is no Proxy, by
    /// the arm's enumeration (`object_enum_own`), which runs no code for
    /// one. A primitive (its wrapper), a Proxy (its traps) and another
    /// callee are the arm's.
    h_object_keys,
    b_object_keys,
    |cx, go, out| {
        let vm = cx.vm();
        let (callee, this_v) = (Value::from_bits(cx.get(cx.b())), Value::from_bits(cx.get(cx.d())));
        let o = Value::from_bits(cx.get(cx.a()));
        if !o.is_heap()
            || !vm.is_object_value(o)
            || vm.proxy_parts(o.heap_index()).is_some()
            || !vm.static_builtin_is_intrinsic("Object", native::OBJ_KEYS, callee, this_v)
        {
            return out(cx);
        }
        finish(cx, vm.object_enum_own(o, EnumWhat::Keys))
    }
);

heavy!(
    /// `InstanceOfDyn`: `c = a instanceof b` by the operator's fast path
    /// (`Vm::instanceof_fast`: a function or class whose @@hasInstance is
    /// the intrinsic one and whose `prototype` is read without a getter, no
    /// Proxy on `a`'s chain), which does nothing observable when it
    /// declines. Anything else (a @@hasInstance of its own, a Proxy, a
    /// TypeError) is the arm's.
    h_instance_of,
    b_instance_of,
    |cx, go, out| {
        let (v, c) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        match cx.vm().instanceof_fast(c, v) {
            Some(is) => {
                cx.put(cx.c(), Value::bool(is).bits());
                go(cx, cx.after(1))
            }
            None => out(cx),
        }
    }
);

h!(
    /// `ToPropKey` (`b[a] op= …`): `c` = the key `a` as a property key, for
    /// a base `b` that is neither null nor undefined, as the dispatch arm
    /// makes it (`Vm::coerce_index_key`): a key that is no heap value as it
    /// is. A string or a symbol is `s_to_prop_key`'s; an object key, whose
    /// conversion runs code, and a nullish base, a TypeError, the arm's.
    h_to_prop_key,
    |cx| {
        let (k, o) = (cx.get(cx.a()), Value::from_bits(cx.get(cx.b())));
        if !Value::from_bits(k).is_heap() && !o.is_nullish() {
            cx.put(cx.c(), k);
            return go(cx, cx.after(1));
        }
        again!(cx, s_to_prop_key)
    }
);

slow!(s_to_prop_key, |cx| {
    let (k, o) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
    if k.is_heap()
        && !o.is_nullish()
        && matches!(cx.vm().heap.get(k.heap_index()), HeapObj::Symbol { .. } | HeapObj::Str(_) | HeapObj::Cons { .. })
    {
        cx.put(cx.c(), k.bits());
        return go(cx, cx.after(1));
    }
    out(cx)
});

slow!(s_has_prop, |cx| {
    // A hole of an array, or an index past its dense end: absent when
    // nothing else can supply it (`Vm::hole_index_absent`), as the arm
    // answers. Anything else (plain objects, prototypes, proxies) goes to
    // `h_has_prop_heavy`.
    let (k, o) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
    if o.is_heap() {
        let vm = cx.vm();
        let aidx = o.heap_index();
        if let (HeapObj::Array(items), Some(i)) = (vm.heap.get(aidx), array_index(k)) {
            if (i >= items.len() || items[i].is_hole()) && vm.hole_index_absent(aidx, i) {
                cx.put(cx.c(), Value::bool(false).bits());
                return go(cx, cx.after(1));
            }
        }
    }
    again!(cx, h_has_prop_heavy)
});

heavy!(
    /// `HasProp` past its array-index fast path: own-property hit on a plain
    /// `Object` with a flat ASCII key without touching JS, else `interp_has_prop_slow`.
    #[inline(never)]
    h_has_prop_heavy,
    b_has_prop_heavy,
    |cx, go, out| {
        let vm = cx.vm();
        let (k, o) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        if o.is_heap() && k.is_heap() {
            if let (HeapObj::Object(m), HeapObj::Str(js)) =
                (vm.heap.get(o.heap_index()), vm.heap.get(k.heap_index()))
            {
                if js.is_ascii() && m.pos(js.as_str_wf()).is_some() {
                    cx.put(cx.c(), Value::bool(true).bits());
                    return go(cx, cx.after(1));
                }
            }
        }
        let r = vm
            .interp_has_prop_slow(vm.lite.loops.func, cx.ip(), k, o, false)
            .map(Value::bool);
        finish(cx, r)
    }
);

heavy!(
    /// `SetIndex` past its light fast path (`h_set_index`): populate
    /// `ta_read_cache`, heap-valued dense array overwrite, or general store.
    #[inline(never)]
    h_set_index_heavy,
    b_set_index,
    |cx, go, out| {
        let vm = cx.vm();
        let (o, k, v) = (
            Value::from_bits(cx.get(cx.a())),
            Value::from_bits(cx.get(cx.b())),
            Value::from_bits(cx.get(cx.c())),
        );
        let mut stored = false;
        if o.is_heap() {
            let idx = o.heap_index();
            match vm.heap.get(idx) {
                HeapObj::TypedArray {
                    buffer,
                    kind,
                    byte_offset,
                    length,
                } => {
                    if v.is_number()
                        && !native::TA_KINDS[*kind as usize].2
                        && (vm.immutable_buffers.is_empty() || !vm.immutable_buffers.contains(buffer))
                    {
                        if let Some(i) = array_index(k) {
                            let view = crate::vm::typedarray::TaInterpNumericView::from_matched_non_bigint(
                                idx,
                                *buffer,
                                *kind,
                                *byte_offset,
                                *length,
                            );
                            stored = vm.ta_interp_numeric_set_view(view, i, v);
                            if stored && (*cx.op).h as usize == h_set_index as *const () as usize {
                                (*(cx.op as *mut Op)).h = h_set_index_ta;
                            }
                        }
                    }
                }
                HeapObj::Array(_) => {
                    if let Some(i) = array_index(k) {
                        if (vm.arr_props.is_empty() || !vm.arr_props.contains_key(&idx))
                            && (vm.arguments_objs.is_empty() || !vm.arguments_objs.contains_key(&idx))
                        {
                            // The store's barrier, as `set_index` raises it first.
                            vm.store_barrier_v(crate::heap::gcoracle::SET_INDEX, o, v);
                            stored = vm.heap.array_overwrite_present(idx, i, v);
                        }
                    }
                }
                _ => {}
            }
        }
        if stored {
            return go(cx, cx.after(1));
        }
        let strict = vm.func(vm.lite.loops.func as usize).is_strict;
        finish_unit(cx, vm.set_index(o, k, v, strict))
    }
);

h!(
    /// `SetIndex`: `a[b] = c` light handler — primitive overwrite in a plain
    /// dense array alone (tiny prologue, zero TypedArray/XMM register pressure);
    /// TypedArray sites self-specialize to `h_set_index_ta` in `h_set_index_heavy`.
    #[inline(never)]
    h_set_index,
    |cx| {
        let (o, kb, v) = (
            Value::from_bits(cx.get(cx.a())),
            cx.get(cx.b()),
            Value::from_bits(cx.get(cx.c())),
        );
        if o.is_heap() && is_int(kb) && !v.is_heap() {
            let ki = kb as i32;
            if ki >= 0 {
                let vm = cx.vm();
                if vm.arr_props.is_empty()
                    && vm.arguments_objs.is_empty()
                    && vm.heap.array_overwrite_present(o.heap_index(), ki as usize, v)
                {
                    return go(cx, cx.after(1));
                }
            }
        }
        again!(cx, h_set_index_heavy)
    }
);

h!(
    /// `SetIndex` specialized for writable TypedArray sites (`ta_read_cache`
    /// write without `heavy!` call overhead); misses tail-call `h_set_index_heavy`.
    #[inline(never)]
    h_set_index_ta,
    |cx| {
        let (o, kb, v) = (
            Value::from_bits(cx.get(cx.a())),
            cx.get(cx.b()),
            Value::from_bits(cx.get(cx.c())),
        );
        if o.is_heap() && is_int(kb) {
            let ki = kb as i32;
            if ki >= 0 {
                let vm = cx.vm();
                let idx = o.heap_index();
                let i = ki as usize;
                let slot = vm.ta_read_cache[super::ta_read_cache_slot(idx)];
                if slot.ta_idx == idx && slot.epoch == vm.ab_detach_epoch && slot.writable && i < slot.len {
                    // SAFETY: `slot` is valid for `ab_detach_epoch`, writable, and `i < slot.len`.
                    if unsafe { slot.write_in_bounds_fast(i, v) } {
                        return go(cx, cx.after(1));
                    }
                }
            }
        }
        again!(cx, h_set_index_heavy)
    }
);

heavy!(
    /// `GetProp`: `c = a.<name>` by the site's ways as the dispatch arm asks
    /// them (`ic_get_prop_way0`: every layout the site has seen, own or
    /// inherited data, an accessor), then the arm's other steps that run no
    /// code (`Vm::loop_get_prop`). A getter is called as the arm calls it: a
    /// leaf run
    /// without a frame, any other in a frame the runner pushes (`d` the
    /// function, `k` the name's constant). Out of line, as
    /// `h_get_prop_memo`: inlined into the light handler that jumps here,
    /// its call of the body cost that handler saved registers at entry.
    #[inline(never)]
    h_get_prop_heavy,
    b_get_prop,
    |cx, go, out| {
        let vm = cx.vm();
        let o = Value::from_bits(cx.get(cx.a()));
        let ip = cx.ip();
        let Instr::GetProp { name, .. } = *(vm.lite.loops.code as *const Instr).add(ip) else { return out(cx) };
        // The site's ways first, as the dispatch arm asks them: every
        // layout the site has seen, an accessor's way among them.
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        let first = vm.ic_get_prop_way0(cx.d(), ip, o, name);
        #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
        let first = match vm.ic_get_prop_own_hit(cx.d(), ip, o) {
            Some(v) => GetAct::Value(v),
            None => GetAct::None,
        };
        let act = match first {
            // A primitive that is no string (a number's `constructor`, an
            // undefined base's TypeError): the general read below.
            GetAct::None if !o.is_heap() => GetAct::None,
            GetAct::None => vm.loop_get_prop(cx.d(), ip, o, name),
            act => act,
        };
        let v = match act {
            GetAct::Value(v) => {
                // If this site warmed to a prototype-chain read after the
                // function was first decoded (e.g. a later loop in a script),
                // re-target its position to `h_get_prop_proto` so subsequent
                // reads stay on the light handler; otherwise, if it warmed to
                // an own-data slot, self-specialize directly into `h_get_prop_mono`.
                let cur_h = (*cx.op).h as usize;
                if (cur_h == h_get_prop as *const () as usize || cur_h == h_get_prop_mono as *const () as usize)
                    && vm.ic_way0_is_proto(cx.d(), ip)
                {
                    (*(cx.op as *mut Op)).h = h_get_prop_proto;
                } else {
                    #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
                    if cur_h == h_get_prop as *const () as usize || cur_h == h_get_prop_mono as *const () as usize {
                        if let Some((shape, slot, _)) = vm.ic_get_prop_mono_resolve(cx.d(), ip, o, name) {
                            let op_mut = cx.op as *mut Op;
                            (*op_mut).k = (shape as u64) | ((slot as u64) << 32);
                            (*op_mut).h = h_get_prop_mono;
                        }
                    }
                }
                v
            }
            GetAct::Accessor { fid, closure, getter } => {
                // An accessor site skips `h_get_prop` and `h_get_prop_memo`
                // on subsequent reads.
                let cur_h = (*cx.op).h as usize;
                if (cur_h == h_get_prop as *const () as usize || cur_h == h_get_prop_mono as *const () as usize)
                    && vm.ic_way0_is_acc(cx.d(), ip)
                {
                    (*(cx.op as *mut Op)).h = h_get_prop_heavy;
                }
                // An object receiver needs no boxing, even for a sloppy
                // getter.
                let this_is_object = vm.is_object_value(o);
                let base = cx.frame_base();
                match vm.leaf_call(fid, closure, o, this_is_object, base, 0, 0) {
                    Some(v) => v,
                    None => {
                        if !this_is_object {
                            return out(cx);
                        }
                        let desc = vm.loop_lean_desc(fid);
                        return match vm.loop_enter(fid, closure, desc, Some(o), base, 0, 0, cx.c() as u16, ip + 1, getter) {
                            Some(first) => go(cx, first),
                            None => out(cx),
                        };
                    }
                }
            }
            GetAct::None => {
                // What no cache answers (a class instance's `constructor`),
                // by the arm's last steps: a constructor's own data, then
                // the general read, which may run a getter or a trap, its
                // error naming the function as the arm's does. It left the
                // runner every time, and the loop struck out.
                let key: &str = vm.func(cx.d() as usize).string_constants[name as usize].as_str();
                let own = if o.is_heap() { vm.ctor_own_data_read(o, key) } else { None };
                match own {
                    Some(v) => v,
                    None => {
                        let r = vm.get_prop(o, key).map_err(|Thrown(msg)| {
                            let f = vm.func(cx.d() as usize);
                            let name: &str = if f.name.is_empty() { "<anonymous>" } else { &f.name };
                            Thrown(format!("{msg} (in {name})"))
                        });
                        return finish(cx, r);
                    }
                }
            }
        };
        cx.put(cx.c(), v.bits());
        go(cx, cx.after(1))
    }
);

heavy!(
    /// `JumpIfNotLt` at the head of a verified counted Float32/Float64
    /// TypedArray MAC or SAXPY loop (`vm/typedarray.rs`): executes all
    /// remaining iterations in pure Rust and jumps to `exit_ip` (`k`); if any
    /// runtime guard declines, falls back to exact `JumpIfNotLt` semantics.
    h_ta_loop,
    b_ta_loop,
    |cx, go, out| {
        let vm = cx.vm();
        if let Some(exit_ip) = vm.interp_ta_loop_at(cx.d(), cx.frame_base(), cx.ip()) {
            let next = (vm.lite.loops.ops as *const Op).add(exit_ip);
            return go(cx, next);
        }
        let x = Value::from_bits(cx.get(cx.a()));
        let y = Value::from_bits(cx.get(cx.b()));
        let lt = if x.is_int() && y.is_int() {
            x.as_int() < y.as_int()
        } else if x.is_number() && y.is_number() {
            x.as_f64() < y.as_f64()
        } else {
            return out(cx);
        };
        let next = if lt {
            cx.after(1)
        } else {
            (vm.lite.loops.ops as *const Op).add(cx.k() as usize)
        };
        go(cx, next)
    }
);

h!(
    /// Adaptive self-specialized `GetProp` handler: `(shape, slot)` lives
    /// directly inside `Op::k` (the same 32-byte cache line as the handler
    /// pointer), eliminating `cx.ip()`, `site_ics[func_id]`, `IcTable`, and
    /// `SiteCell` pointer chases on monomorphic & burst-polymorphic reads.
    #[inline(never)]
    h_get_prop_mono,
    |cx| {
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        {
            let o = Value::from_bits(cx.get(cx.a()));
            let vm = cx.vm();
            if o.is_heap() && vm.deferred_ns_state.is_empty() {
                let mir = vm.heap.hot_mirror_of(o.heap_index());
                let k = cx.k();
                if mir.shape == (k as u32) && crate::heap::fid_mirror_plain(mir.fid) {
                    // SAFETY: `k` was only populated from a verified non-DICT
                    // own-data shape/slot pair; matching shape + plain mirror
                    // proves `vals` is live and holds `slot`.
                    let v = *(mir.vals as *const Value).add((k >> 32) as usize);
                    cx.put(cx.c(), v.bits());
                    return go(cx, cx.after(1));
                }
            }
            return again!(cx, h_get_prop_mono_miss);
        }
        #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
        again!(cx, h_get_prop_heavy)
    }
);

#[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
h!(
    /// Miss path of `h_get_prop_mono`: resolves polymorphic own-data shapes
    /// across `SiteCell`, `site.entries[0..n]`, and `own_slot_cache` (all key
    /// lengths up to 24B using `cx.b()` as `name`), updating `Op::k` in place
    /// before falling back to `h_get_prop_heavy`.
    #[inline(never)]
    h_get_prop_mono_miss,
    |cx| {
        let o = Value::from_bits(cx.get(cx.a()));
        let vm = cx.vm();
        if let Some((shape, slot, v)) = vm.ic_get_prop_mono_resolve(cx.d(), cx.ip(), o, cx.b()) {
            (*(cx.op as *mut Op)).k = (shape as u64) | ((slot as u64) << 32);
            cx.put(cx.c(), v.bits());
            return go(cx, cx.after(1));
        }
        again!(cx, h_get_prop_heavy)
    }
);

h!(
    /// `GetProp`: initial handler before adaptive specialization. On the first
    /// own-data hit (with JIT mirrors), patches `Op` in place to
    /// `h_get_prop_mono` with `(shape, slot)` cached in `Op::k`.
    #[inline(never)]
    h_get_prop,
    |cx| {
        let o = Value::from_bits(cx.get(cx.a()));
        let vm = cx.vm();
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        {
            if let Some((shape, slot, v)) = vm.ic_get_prop_mono_resolve(cx.d(), cx.ip(), o, cx.b()) {
                let op_mut = cx.op as *mut Op;
                (*op_mut).k = (shape as u64) | ((slot as u64) << 32);
                (*op_mut).h = h_get_prop_mono;
                cx.put(cx.c(), v.bits());
                return go(cx, cx.after(1));
            }
            return again!(cx, h_get_prop_heavy);
        }
        #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
        {
            if let Some(v) = vm.ic_get_prop_own_slot(cx.d(), cx.ip(), o) {
                cx.put(cx.c(), v.bits());
                return go(cx, cx.after(1));
            }
            again!(cx, h_get_prop_memo)
        }
    }
);

h!(
    /// `GetProp` at a site whose cache read through the prototype chain
    /// when the runner decoded it: the stamped inherited-data way
    /// (`ic_get_prop_proto_slot`); anything else is `h_get_prop`'s. Out of
    /// line, as the handlers it jumps to.
    #[inline(never)]
    h_get_prop_proto,
    |cx| {
        let o = Value::from_bits(cx.get(cx.a()));
        let vm = cx.vm();
        if let Some(v) = vm.ic_get_prop_proto_slot(cx.d(), cx.ip(), o) {
            cx.put(cx.c(), v.bits());
            return go(cx, cx.after(1));
        }
        again!(cx, h_get_prop)
    }
);

#[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
h!(
    /// `GetProp` past the own-data hit for non-JIT builds.
    #[inline(never)]
    h_get_prop_memo,
    |cx| {
        let o = Value::from_bits(cx.get(cx.a()));
        let vm = cx.vm();
        if cx.b() & GETPROP_WORDS as u32 != 0 {
            if let Some(v) = vm.ic_get_prop_mega_short(cx.d(), cx.ip(), o, cx.k(), cx.b() & 0xFF) {
                cx.put(cx.c(), v.bits());
                return go(cx, cx.after(1));
            }
        } else if let Some(v) = vm.ic_get_prop_mega_long(cx.d(), cx.ip(), o, cx.k() as u32) {
            cx.put(cx.c(), v.bits());
            return go(cx, cx.after(1));
        }
        again!(cx, h_get_prop_heavy)
    }
);

/// In `b` of a `GetProp` position (non-JIT builds): `k` holds the name's key
/// word for the (shape, key) memo, and the low byte its length.
#[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
const GETPROP_WORDS: u16 = 0x100;

h!(
    /// Adaptive self-specialized light `SetProp` handler: `(shape, slot)` lives
    /// directly inside `Op::k` for write-proven own-data slots, bypassing
    /// `heavy!` `b_set_prop` register save/restore and `site_ics` lookups for
    /// primitive stores and young-generation object stores.
    #[inline(never)]
    h_set_prop_mono,
    |cx| {
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        {
            let o = Value::from_bits(cx.get(cx.a()));
            let v = Value::from_bits(cx.get(cx.b()));
            let vm = cx.vm();
            if o.is_heap() && vm.deferred_ns_state.is_empty() {
                let idx = o.heap_index();
                if idx != vm.global_this && (!v.is_heap() || !vm.heap.holder_needs_barrier(idx)) {
                    let mir = vm.heap.hot_mirror_of(idx);
                    let k = cx.k();
                    if mir.shape == (k as u32) && crate::heap::fid_mirror_plain(mir.fid) {
                        // SAFETY: `k` was only populated from `SiteCell::own_write`
                        // (verified non-DICT, writable own data slot); holder is
                        // either not old-gen or `v` is non-heap so no write barrier
                        // is needed.
                        *(mir.vals as *mut Value).add((k >> 32) as usize) = v;
                        return go(cx, cx.after(1));
                    }
                }
            }
        }
        again!(cx, h_set_prop)
    }
);

heavy!(
    /// `SetProp`: `a.<name> = b` by the dispatch arm's steps (a private
    /// name is never asked here: `decode`). The site's ways
    /// (`ic_set_prop_way0`: an own slot in any layout the site has seen, an
    /// append, a setter); a Proxy's trap; a class's or a function's own
    /// data property; the
    /// cache's other writes (an append), or the setter it names, called in
    /// a frame the runner pushes; then the general store. `c` the site's
    /// strictness, `d` the function.
    h_set_prop,
    b_set_prop,
    |cx, go, out| {
        let vm = cx.vm();
        let (o, v) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        let ip = cx.ip();
        let Instr::SetProp { name, .. } = *(vm.lite.loops.code as *const Instr).add(ip) else {
            return out(cx);
        };
        // A write to the global object can change how a global slot is
        // reached, which the runner asked once, at its entry.
        if o.is_heap() && o.heap_index() == vm.global_this {
            return out(cx);
        }
        // The site's ways first, as the dispatch arm asks them: an own
        // slot of any layout the site has seen, an append, a setter.
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        match vm.ic_set_prop_way0(cx.d(), ip, o, v, name) {
            SetAct::Done => {
                if let Some((shape, slot)) = vm.ic_set_prop_mono_pair(cx.d(), ip, o) {
                    let op_mut = cx.op as *mut Op;
                    (*op_mut).k = (shape as u64) | ((slot as u64) << 32);
                    (*op_mut).h = h_set_prop_mono;
                }
                return go(cx, cx.after(1));
            }
            SetAct::Setter { fid, closure, setter } => {
                if (*cx.op).h as usize == h_set_prop_mono as *const () as usize {
                    (*(cx.op as *mut Op)).h = h_set_prop;
                }
                // A shaped receiver is an object: no boxing. Try frameless
                // leaf setter first before pushing a frame.
                let (base, val) = (cx.frame_base(), cx.b() as u16);
                if vm.leaf_call(fid, closure, o, true, base, val, 1).is_some() {
                    return go(cx, cx.after(1));
                }
                let desc = vm.loop_lean_desc(fid);
                return match vm.loop_enter(fid, closure, desc, Some(o), base, val, 1, super::ic::RET_DISCARD, ip + 1, setter) {
                    Some(first) => go(cx, first),
                    None => out(cx),
                };
            }
            SetAct::None => {}
        }
        #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
        if vm.ic_set_prop_own_hit(cx.d(), ip, o, v) {
            return go(cx, cx.after(1));
        }
        let key: &str = vm.func(cx.d() as usize).string_constants[name as usize].as_str();
        let strict = vm.func(cx.d() as usize).is_strict || cx.c() != 0;
        if o.is_heap() {
            // 0 an ordinary object, 1 a Proxy, 2 anything else.
            let kind = match vm.heap.get(o.heap_index()) {
                HeapObj::Object(_) => 0,
                HeapObj::Proxy { .. } => 1,
                _ => 2,
            };
            if kind == 1 {
                return finish_unit(cx, vm.set_prop_proxy(o, key, v, strict).map(|_| ()));
            }
            if kind == 2 && (vm.class_static_data_write(o, key, v) || vm.fn_own_data_write(o, key, v)) {
                return go(cx, cx.after(1));
            }
        }
        match vm.ic_set_prop(cx.d(), ip, o, key, v) {
            SetAct::Done => {
                #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
                if let Some((shape, slot)) = vm.ic_set_prop_mono_pair(cx.d(), ip, o) {
                    let op_mut = cx.op as *mut Op;
                    (*op_mut).k = (shape as u64) | ((slot as u64) << 32);
                    (*op_mut).h = h_set_prop_mono;
                }
                go(cx, cx.after(1))
            }
            SetAct::Setter { fid, closure, setter } => {
                if (*cx.op).h as usize == h_set_prop_mono as *const () as usize {
                    (*(cx.op as *mut Op)).h = h_set_prop;
                }
                // The lean push, as for a getter: an object receiver needs
                // no boxing. The value is the setter's one argument.
                if !vm.is_object_value(o) {
                    return out(cx);
                }
                let (base, val) = (cx.frame_base(), cx.b() as u16);
                if vm.leaf_call(fid, closure, o, true, base, val, 1).is_some() {
                    return go(cx, cx.after(1));
                }
                let desc = vm.loop_lean_desc(fid);
                match vm.loop_enter(fid, closure, desc, Some(o), base, val, 1, super::ic::RET_DISCARD, ip + 1, setter) {
                    Some(first) => go(cx, first),
                    None => out(cx),
                }
            }
            SetAct::None => finish_unit(cx, vm.set_prop(o, key, v, strict).map(|_| ())),
        }
    }
);

heavy!(
    /// `SuperBase`: `c` = the home object's prototype, as the dispatch arm
    /// reads it (`Vm::super_base`). `d` the home class, `a` 1 in a static
    /// element's function.
    h_super_base,
    b_super_base,
    |cx, go, out| {
        let v = cx.vm().super_base(cx.d(), cx.a() != 0);
        cx.put(cx.c(), v.bits());
        go(cx, cx.after(1))
    }
);

/// A `SuperGet` or `SuperSet` position's home class and name constant, as
/// `decode` packs them into `k`.
#[inline(always)]
fn super_site(k: u64) -> (u32, u32) {
    (k as u32, (k >> 32) as u32)
}

heavy!(
    /// `SuperGet`: `c = super.<name>` by the site's super cache, as the
    /// dispatch arm asks it (`ic_super_stamped`, then `ic_super_get`): a
    /// data property's value, or a getter called with `this` (register 0)
    /// as the arm calls it, a leaf without a frame and any other in a frame
    /// the runner pushes. Anything else (a miss, the general lookup) is the
    /// arm's. `d` the function, `k` the home class and the name
    /// (`super_site`), `a` 1 in a static element's function.
    h_super_get,
    b_super_get,
    |cx, go, out| {
        let vm = cx.vm();
        let ip = cx.ip();
        let (home, name) = super_site(cx.k());
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        let stamped = vm.ic_super_stamped(cx.d(), ip);
        #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
        let stamped = GetAct::None;
        let act = match stamped {
            GetAct::None => {
                let key: &str = vm.func(cx.d() as usize).string_constants[name as usize].as_str();
                vm.ic_super_get(cx.d(), ip, home, cx.a() != 0, key)
            }
            act => act,
        };
        let v = match act {
            GetAct::Value(v) => v,
            GetAct::Accessor { fid, closure, getter } => {
                let this = Value::from_bits(cx.get(0));
                // A strict getter takes `this` as it is, a sloppy one an
                // object's without boxing.
                let this_is_object = vm.is_object_value(this);
                let this_ok = this_is_object || vm.func(fid as usize).is_strict;
                let base = cx.frame_base();
                match vm.leaf_call(fid, closure, this, this_ok, base, 0, 0) {
                    Some(v) => v,
                    None => {
                        if !this_is_object {
                            return out(cx);
                        }
                        let desc = vm.loop_lean_desc(fid);
                        return match vm.loop_enter(fid, closure, desc, Some(this), base, 0, 0, cx.c() as u16, ip + 1, getter) {
                            Some(first) => go(cx, first),
                            None => out(cx),
                        };
                    }
                }
            }
            GetAct::None => return out(cx),
        };
        cx.put(cx.c(), v.bits());
        go(cx, cx.after(1))
    }
);

heavy!(
    /// Fused `SuperGet { dst: cal, .. }` + `CallWithThis { dst: c, callee: cal,
    /// this_v: a, arg_base: b, argc }`: resolves the stamped super method once,
    /// preserves `cal` register parity, and executes a leaf or pushed frame
    /// returning to `ip + 2` in a single `heavy!` step.
    h_super_call,
    b_super_call,
    |cx, go, out| {
        let vm = cx.vm();
        let ip = cx.ip();
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        let act = vm.ic_super_stamped(cx.d(), ip);
        #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
        let act = GetAct::None;
        let GetAct::Value(callee) = act else {
            return out(cx);
        };
        let cal_reg = (cx.k() & 0xFFFF) as u32;
        let argc = ((cx.k() >> 16) & 0xFFFF) as u16;
        cx.put(cal_reg, callee.bits());
        let Some((fid, closure, desc)) = vm.loop_resolve_callee(callee) else {
            return Done {
                next: cx.after(1) as usize | LEAVE,
                vm: cx.vm,
            };
        };
        let this_val = Value::from_bits(cx.get(cx.a()));
        let this_ok = vm.is_object_value(this_val) || vm.func(fid as usize).is_strict;
        let (base, arg_base) = (cx.frame_base(), cx.b() as u16);
        if let Some(v) = vm.leaf_call(fid, closure, this_val, this_ok, base, arg_base, argc) {
            cx.put(cx.c(), v.bits());
            return go(cx, cx.after(2));
        }
        if !this_ok {
            return Done {
                next: cx.after(1) as usize | LEAVE,
                vm: cx.vm,
            };
        }
        match vm.loop_enter(fid, closure, desc, Some(this_val), base, arg_base, argc, cx.c() as u16, ip + 2, callee) {
            Some(first) => go(cx, first),
            None => Done {
                next: cx.after(1) as usize | LEAVE,
                vm: cx.vm,
            },
        }
    }
);

heavy!(
    /// `SuperSet`: `super.<name> = b` through the setter the site's super
    /// cache names (`ic_super_set_stamped`, then `ic_super_set`), called
    /// with `this` (register 0) in a frame the runner pushes, as the
    /// dispatch arm calls it. A write of data, which goes to the receiver,
    /// is the arm's. `d` the function, `k` the home class and the name
    /// (`super_site`), `c` 1 in a static element's function.
    h_super_set,
    b_super_set,
    |cx, go, out| {
        let vm = cx.vm();
        let ip = cx.ip();
        let (home, name) = super_site(cx.k());
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        let stamped = vm.ic_super_set_stamped(cx.d(), ip);
        #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
        let stamped = SetAct::None;
        let act = match stamped {
            SetAct::None => {
                let key: &str = vm.func(cx.d() as usize).string_constants[name as usize].as_str();
                vm.ic_super_set(cx.d(), ip, home, cx.c() != 0, key)
            }
            act => act,
        };
        let SetAct::Setter { fid, closure, setter } = act else { return out(cx) };
        let this = Value::from_bits(cx.get(0));
        if !vm.is_object_value(this) {
            return out(cx);
        }
        let (base, val) = (cx.frame_base(), cx.b() as u16);
        if vm.leaf_call(fid, closure, this, true, base, val, 1).is_some() {
            return go(cx, cx.after(1));
        }
        let desc = vm.loop_lean_desc(fid);
        match vm.loop_enter(fid, closure, desc, Some(this), base, val, 1, super::ic::RET_DISCARD, ip + 1, setter) {
            Some(first) => go(cx, first),
            None => out(cx),
        }
    }
);

heavy!(
    /// `GetProp` of `length` past its light fast path (`h_get_length`):
    /// own-data hit, TypedArray/rope/sparse-array `length_fast`.
    #[inline(never)]
    h_get_length_heavy,
    b_get_length,
    |cx, go, out| {
        let vm = cx.vm();
        let o = Value::from_bits(cx.get(cx.a()));
        let v = match vm.ic_get_prop_own_hit(cx.d(), cx.ip(), o) {
            Some(v) => v,
            None => {
                if !o.is_heap() {
                    return out(cx);
                }
                match vm.length_fast(o) {
                    Some(v) => {
                        #[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
                        {
                            let idx = o.heap_index();
                            if !vm.heap.arr_mirror_live(idx)
                                && matches!(vm.heap.get(idx), HeapObj::Array(_))
                                && (vm.arr_props.is_empty() || !vm.arr_props.contains_key(&idx))
                                && (vm.arguments_objs.is_empty() || !vm.arguments_objs.contains_key(&idx))
                                && (vm.array_js_len.is_empty() || !vm.array_js_len.contains_key(&idx))
                                && (vm.array_length_nonwritable.is_empty()
                                    || !vm.array_length_nonwritable.contains(&idx))
                            {
                                vm.heap.repair_arr_mirror(idx);
                            }
                        }
                        v
                    }
                    None => return out(cx),
                }
            }
        };
        cx.put(cx.c(), v.bits());
        go(cx, cx.after(1))
    }
);

h!(
    /// `GetProp` of `length` light handler: settled dense array via
    /// `arr_mirror` or flat string units without `heavy!` call overhead.
    #[inline(never)]
    h_get_length,
    |cx| {
        let o = Value::from_bits(cx.get(cx.a()));
        if o.is_heap() {
            let vm = cx.vm();
            let idx = o.heap_index();
            #[cfg(all(feature = "jit", target_arch = "x86_64", not(feature = "safe-sandbox")))]
            if let Some(len) = vm.heap.arr_mirror_len_fast(idx) {
                if len <= i32::MAX as usize {
                    cx.put(cx.c(), int(len as i32));
                    return go(cx, cx.after(1));
                }
            }
            if let HeapObj::Str(s) = vm.heap.get(idx) {
                let len = s.units();
                if len <= i32::MAX as usize {
                    cx.put(cx.c(), int(len as i32));
                    return go(cx, cx.after(1));
                }
            }
        }
        again!(cx, h_get_length_heavy)
    }
);

heavy!(
    /// `GetPropDv` fallback when `h_get_prop_dv` misses (own shadow or non-DataView).
    #[inline(never)]
    h_get_prop_dv_heavy,
    b_get_prop_dv,
    |cx, go, out| {
        let vm = cx.vm();
        let o = Value::from_bits(cx.get(cx.a()));
        let v = match vm.ic_get_prop_own_hit(cx.d(), cx.ip(), o) {
            Some(v) => v.bits(),
            None => {
                if !o.is_heap() {
                    return out(cx);
                }
                match vm.dataview_proto_read_slot(o.heap_index(), cx.k() as usize) {
                    Some(bits) => bits,
                    None => return out(cx),
                }
            }
        };
        cx.put(cx.c(), v);
        go(cx, cx.after(1))
    }
);

h!(
    /// `GetPropDv`: light handler for pristine DataView accessor lookup (`k`
    /// the accessor's entry) without `heavy!` call overhead.
    #[inline(never)]
    h_get_prop_dv,
    |cx| {
        let o = Value::from_bits(cx.get(cx.a()));
        if o.is_heap() {
            if let Some(bits) = cx.vm().dataview_proto_read_slot(o.heap_index(), cx.k() as usize) {
                cx.put(cx.c(), bits);
                return go(cx, cx.after(1));
            }
        }
        again!(cx, h_get_prop_dv_heavy)
    }
);

heavy!(
    /// `CallMethodDv`: `c = a.<accessor>(args)` on a pristine DataView (`b`
    /// the first argument's register, `d` the count, `k` the entry).
    h_call_dv,
    b_call_dv,
    |cx, go, out| {
        let base = cx.frame_base();
        let bits = cx.vm().dataview_site_call(
            Value::from_bits(cx.get(cx.a())),
            cx.k() as usize,
            base,
            cx.b() as u16,
            cx.d() as u16,
        );
        if bits == crate::vm::typedarray::DV_SITE_DECLINE {
            return out(cx);
        }
        cx.put(cx.c(), bits);
        go(cx, cx.after(1))
    }
);

heavy!(
    /// `CallWithThisDv` fallback when `h_call_this_dv` misses `dv_cache`.
    #[inline(never)]
    h_call_this_dv_heavy,
    b_call_this_dv,
    |cx, go, out| {
        let base = cx.frame_base();
        let bits = cx.vm().dataview_site_captured(
            Value::from_bits(cx.get(cx.b())),
            Value::from_bits(cx.get(cx.a())),
            base,
            cx.d() as u16,
            cx.k() as u16,
        );
        if bits == crate::vm::typedarray::DV_SITE_DECLINE {
            return out(cx);
        }
        cx.put(cx.c(), bits);
        go(cx, cx.after(1))
    }
);

h!(
    /// `CallWithThisDv`: light handler hitting `dv_cache` directly without
    /// `heavy!` call overhead (`a` callee, `b` this DataView, `d` arg_base, `k` argc).
    #[inline(never)]
    h_call_this_dv<const GETTER: usize>,
    |cx| {
        // The decoded call owns the same verified register range as CallWithThis.
        // Only arguments below argc are read, including on aliased calls.
        let this = Value::from_bits(cx.get(cx.b()));
        let callee = Value::from_bits(cx.get(cx.a()));
        let bits = cx.vm().dataview_site_captured_cached::<GETTER>(this, callee, cx.k() as u16, |i| {
            Value::from_bits(cx.get(cx.d() + i as u32))
        });
        if bits != crate::vm::typedarray::DV_SITE_DECLINE {
            cx.put(cx.c(), bits);
            return go(cx, cx.after(1));
        }
        again!(cx, h_call_this_dv_heavy)
    }
);

h!(
    /// Light `MathOp(Imul)` on two Int32s while `Math` and `Math.imul` are the
    /// boot intrinsics (`a`: arg_base, `b`: callee, `c`: dst, `d`: this_v).
    #[inline(never)]
    h_math_imul<const OR_ZERO: usize>,
    |cx| {
        let vm = cx.vm();
        let math_slot = vm.builtin_ns_slots[0];
        let expected = vm.math_method_bits[crate::bytecode::MathFn::Imul as usize];
        if math_slot != u32::MAX
            && expected != 0
            && cx.get(cx.d()) == Value::heap(math_slot).bits()
            && cx.get(cx.b()) == expected
        {
            let (x, y) = (cx.get(cx.a()), cx.get(cx.a() + 1));
            if ints(x, y) {
                let product = int((x as i32).wrapping_mul(y as i32));
                cx.put(cx.c(), product);
                // A guarded imul already returns a signed Int32. Only the
                // intrinsic hit can fold the following coercion into two moves.
                if OR_ZERO != 0 {
                    let cast = Cx { op: cx.after(1), ..cx };
                    cast.put(cast.b(), int(0));
                    cast.put(cast.c(), product);
                    return go(cx, cx.after(3));
                }
                return go(cx, cx.after(1));
            }
        }
        again!(cx, h_math)
    }
);

h!(
    /// Light `MathOp(Floor | Trunc | Ceil | Abs)` on a single Int32 or
    /// non-negative small double without calling into `heavy!` or libm
    /// (`a`: arg_base, `b`: callee, `c`: dst, `d`: this_v, `k`: `MathFn as u64`).
    #[inline(never)]
    h_math_unary,
    |cx| {
        let vm = cx.vm();
        let math_slot = vm.builtin_ns_slots[0];
        let op = cx.k() as usize;
        let expected = vm.math_method_bits[op];
        if math_slot != u32::MAX
            && expected != 0
            && cx.get(cx.d()) == Value::heap(math_slot).bits()
            && cx.get(cx.b()) == expected
        {
            let x = cx.get(cx.a());
            if is_int(x) {
                let r = if op == crate::bytecode::MathFn::Abs as usize {
                    let ix = x as i32;
                    if ix >= 0 {
                        x
                    } else if ix == i32::MIN {
                        Value::num(2_147_483_648.0).bits()
                    } else {
                        int(-ix)
                    }
                } else {
                    x
                };
                cx.put(cx.c(), r);
                return go(cx, cx.after(1));
            }
            if is_double(x) {
                if op == crate::bytecode::MathFn::Abs as usize {
                    cx.put(cx.c(), Value::num(f64::from_bits(x & !(1u64 << 63))).bits());
                    return go(cx, cx.after(1));
                }
                if (x >> 63) == 0 {
                    let f = f64::from_bits(x);
                    if op == crate::bytecode::MathFn::Ceil as usize {
                        if f > 0.0 && f <= 2_147_483_647.0 {
                            let ti = f as i32;
                            let r = if (ti as f64) < f { ti + 1 } else { ti };
                            cx.put(cx.c(), int(r));
                            return go(cx, cx.after(1));
                        }
                    } else if f < 2_147_483_648.0 {
                        cx.put(cx.c(), int(f as i32));
                        return go(cx, cx.after(1));
                    }
                }
            }
        }
        again!(cx, h_math)
    }
);

heavy!(
    /// `StaticFn` (`Object.create`, `Object.assign`, `String.fromCharCode`,
    /// `Number.isFinite`, etc.): runs `exec_static_fn` cleanly via `finish_unit`
    /// so loops using static built-ins stay in the runner instead of striking out.
    h_static_fn,
    b_static_fn,
    |cx, go, out| {
        let vm = cx.vm();
        let Instr::StaticFn {
            dst,
            op,
            callee,
            this_v,
            arg_base,
            argc,
        } = *(vm.lite.loops.code as *const Instr).add(cx.ip())
        else {
            return out(cx);
        };
        finish_unit(cx, vm.exec_static_fn(cx.frame_base(), dst, op, callee, this_v, arg_base, argc))
    }
);

heavy!(
    /// `RegExpMethod` (`re.test`, `re.exec`, `str.match`, `str.matchAll`,
    /// `str.replace`): runs the direct RegExp lanes in-runner so regex-heavy
    /// loops (`webforai`, `defuddle`) avoid striking out into `dispatch_cold`.
    h_regexp_method,
    b_regexp_method,
    |cx, go, out| {
        let vm = cx.vm();
        let Instr::RegExpMethod {
            op,
            callee,
            this_v,
            arg_base,
            argc,
            ..
        } = *(vm.lite.loops.code as *const Instr).add(cx.ip())
        else {
            return out(cx);
        };
        let callee_v = Value::from_bits(cx.get(callee as u32));
        let this_val = Value::from_bits(cx.get(this_v as u32));
        let arg0 = if argc == 0 {
            Value::UNDEFINED
        } else {
            Value::from_bits(cx.get(arg_base as u32))
        };
        let direct = match op {
            crate::bytecode::RegExpMethod::Test | crate::bytecode::RegExpMethod::Exec
                if super::proxy_regexp::regexp_call_direct_enabled() =>
            {
                vm.regexp_call_direct(
                    callee_v,
                    this_val,
                    arg0,
                    op == crate::bytecode::RegExpMethod::Test,
                    false,
                )
            }
            crate::bytecode::RegExpMethod::MatchAll
            | crate::bytecode::RegExpMethod::Replace
            | crate::bytecode::RegExpMethod::Match
                if super::proxy_regexp::string_regexp_call_direct_enabled() =>
            {
                let replacement = if argc >= 2 {
                    Value::from_bits(cx.get((arg_base + 1) as u32))
                } else {
                    Value::UNDEFINED
                };
                vm.string_regexp_call_direct(callee_v, this_val, arg0, replacement, op, false)
            }
            _ => Ok(None),
        };
        match direct {
            Ok(Some(v)) => finish(cx, Ok(v)),
            Ok(None) => {
                let (cx, _) = settle(cx);
                out(cx)
            }
            Err(e) => finish(cx, Err(e)),
        }
    }
);

heavy!(
    /// `NewRegExp`: `c = /p/f` (`k != 0`) or `RegExp(p, f)` (`k == 0`).
    h_new_regexp,
    b_new_regexp,
    |cx, go, out| {
        let vm = cx.vm();
        let p = Value::from_bits(cx.get(cx.a()));
        let f = Value::from_bits(cx.get(cx.b()));
        let r = if cx.k() != 0 {
            vm.new_regexp_literal((u64::from(cx.d()) << 32) | cx.ip() as u64, p, f)
        } else {
            vm.new_regexp_value(p, f, false)
        };
        finish(cx, r)
    }
);

heavy!(
    /// `RegExpLitProbe`: `c = regexp_literal_test_probe(d, pat, flags)`.
    h_regexp_lit_probe,
    b_regexp_lit_probe,
    |cx, go, out| {
        let vm = cx.vm();
        let pattern = cx.k() as u32;
        let flags = (cx.k() >> 32) as u32;
        let r = vm.regexp_literal_test_probe(cx.d(), pattern, flags).map(Value::bool);
        finish(cx, r)
    }
);

heavy!(
    /// `RegExpLitTest`: `c = /p/f.test(a)` direct literal lane.
    h_regexp_lit_test,
    b_regexp_lit_test,
    |cx, go, out| {
        let vm = cx.vm();
        let a = Value::from_bits(cx.get(cx.a()));
        let pattern = cx.k() as u32;
        let flags = (cx.k() >> 32) as u32;
        let r = vm.regexp_literal_test(cx.d(), pattern, flags, a);
        finish(cx, r)
    }
);

h!(
    /// `IterPrime`: fast path for built-in iterables (`Array`/`Str`/`Map`/`Set`/`TypedArray`
    /// or non-heap) writes `undefined` inline; custom iterators and non-pristine generators
    /// tail-call `h_iter_prime_heavy`.
    h_iter_prime,
    |cx| {
        let it = Value::from_bits(cx.get(cx.a()));
        if !it.is_heap()
            || matches!(
                cx.vm().heap.get(it.heap_index()),
                HeapObj::Array(_)
                    | HeapObj::Str(_)
                    | HeapObj::Cons { .. }
                    | HeapObj::Map { .. }
                    | HeapObj::Set(_)
                    | HeapObj::TypedArray { .. }
            )
        {
            cx.put(cx.c(), Value::UNDEFINED.bits());
            return go(cx, cx.after(1));
        }
        again!(cx, h_iter_prime_heavy)
    }
);

heavy!(
    /// `IterPrime` slow path for `Object`/`Proxy`/`Iterator`/`IterHelper`/`Intl`/`Generator`.
    #[inline(never)]
    h_iter_prime_heavy,
    b_iter_prime_heavy,
    |cx, go, out| {
        let vm = cx.vm();
        let it = Value::from_bits(cx.get(cx.a()));
        let needs_next = it.is_heap()
            && (matches!(
                vm.heap.get(it.heap_index()),
                HeapObj::Object(_)
                    | HeapObj::Proxy { .. }
                    | HeapObj::Iterator { .. }
                    | HeapObj::IterHelper(_)
                    | HeapObj::Intl { .. }
            ) || (matches!(vm.heap.get(it.heap_index()), HeapObj::Generator(_))
                && !vm.gen_method_pristine(it.heap_index(), "next")));
        if needs_next {
            let r = vm.get_prop(it, "next");
            finish(cx, r)
        } else {
            cx.put(cx.c(), Value::UNDEFINED.bits());
            go(cx, cx.after(1))
        }
    }
);

heavy!(
    /// `IterToArray`: `c = [...a]` / destructuring rest (`d` count).
    h_iter_to_array,
    b_iter_to_array,
    |cx, go, out| {
        let vm = cx.vm();
        let s = Value::from_bits(cx.get(cx.a()));
        if s.is_heap() {
            vm.args_sync_dense(s.heap_index());
        }
        let r = vm.iter_to_array(s, cx.d());
        finish(cx, r)
    }
);

heavy!(
    /// `GlobalFn` (`Boolean(x)`, `String(x)`, `Number(x)`, `parseInt`, etc.):
    /// executes `global_fn_value` when the global binding is still intrinsic.
    h_global_fn,
    b_global_fn,
    |cx, go, out| {
        let vm = cx.vm();
        let Instr::GlobalFn {
            op,
            callee,
            arg_base,
            argc,
            ..
        } = *(vm.lite.loops.code as *const Instr).add(cx.ip())
        else {
            return out(cx);
        };
        let live = Value::from_bits(cx.get(callee as u32));
        if !vm.global_fn_is_intrinsic(op, live) {
            return out(cx);
        }
        let r = vm.global_fn_value(op, cx.frame_base(), arg_base, argc);
        finish(cx, r)
    }
);

heavy!(
    /// `ArrayFrom`: `Array.from(src[, mapfn])` in-runner.
    h_array_from,
    b_array_from,
    |cx, go, out| {
        let vm = cx.vm();
        let Instr::ArrayFrom {
            src,
            mapfn,
            callee,
            this_v,
            argc,
            ..
        } = *(vm.lite.loops.code as *const Instr).add(cx.ip())
        else {
            return out(cx);
        };
        let sv = Value::from_bits(cx.get(src as u32));
        let fnv = Value::from_bits(cx.get(mapfn as u32));
        let cv = Value::from_bits(cx.get(callee as u32));
        let tv = Value::from_bits(cx.get(this_v as u32));
        let r = if vm.static_builtin_is_intrinsic("Array", native::ARR_FROM, cv, tv) {
            vm.array_from(tv, sv, fnv, Value::UNDEFINED)
        } else if argc == 1 {
            vm.call_value(cv, tv, &[sv])
        } else {
            vm.call_value(cv, tv, &[sv, fnv])
        };
        finish(cx, r)
    }
);

heavy!(
    /// `JumpFinally`: route a jump through active `finally` handlers (`d` target, `k` floor).
    h_jump_finally,
    b_jump_finally,
    |cx, go, out| {
        let vm = cx.vm();
        let ip = cx.ip();
        let next = vm
            .route_jump_through_finally(cx.d(), cx.k() as usize)
            .unwrap_or(cx.d()) as usize;
        let target = (vm.lite.loops.ops as *const Op).add(next);
        if next < ip {
            vm.maybe_gc();
            if vm.heap.gc_requested()
                || stack_ptr() < vm.lite.loops.stack_floor
                || vm.lite.loops.fuel <= 1
            {
                return Done {
                    next: target as usize | LEAVE | PAUSE,
                    vm: cx.vm,
                };
            }
            vm.lite.loops.fuel -= 1;
        }
        go(cx, target)
    }
);

h!(
    /// `ThisCheck`: fast no-op when `this_tdz` and `super_this` are empty or `a`
    /// is non-heap; otherwise checks TDZ / substitutes `super()` result.
    h_this_check,
    |cx| {
        let v = Value::from_bits(cx.get(cx.a()));
        let vm = cx.vm();
        if !v.is_heap() || (vm.this_tdz.is_empty() && vm.super_this.is_empty()) {
            return go(cx, cx.after(1));
        }
        again!(cx, h_this_check_heavy)
    }
);

heavy!(
    #[inline(never)]
    h_this_check_heavy,
    b_this_check_heavy,
    |cx, go, out| {
        let vm = cx.vm();
        let v = Value::from_bits(cx.get(cx.a()));
        if v.is_heap() {
            let idx = v.heap_index();
            if vm.this_tdz.contains(&idx) {
                return raise(
                    cx,
                    Thrown::from_static(
                        "ReferenceError: must call super constructor before accessing 'this' in a derived class constructor",
                    ),
                );
            }
            if let Some(&produced) = vm.super_this.get(&idx) {
                cx.put(cx.a(), produced.bits());
            }
        }
        go(cx, cx.after(1))
    }
);

heavy!(
    /// Private `GetProp` (`obj.#field` / `obj.#method` / `obj.#getter`):
    /// memoized direct field hit without touching JS, else `private_get_slow`.
    h_get_prop_private,
    b_get_prop_private,
    |cx, go, out| {
        let vm = cx.vm();
        let o = Value::from_bits(cx.get(cx.a()));
        let name = cx.k() as u32;
        let ctx = vm.frames[vm.frames.len() - 1].callee;
        let site = super::values::private_site(cx.d(), name);
        if let Some((brand, kind, _, pid)) = vm.private_memo_hit(ctx, site) {
            if kind & 7 == 0 {
                if let Some(v) = vm.private_field_get_id(o, brand, pid) {
                    cx.put(cx.c(), v.bits());
                    return go(cx, cx.after(1));
                }
            }
        }
        let key: &str = vm.func(cx.d() as usize).string_constants[name as usize].as_str();
        match vm.private_get_slow(cx.d(), cx.ip(), name, o, key) {
            Ok(Some(v)) => finish(cx, Ok(v)),
            Ok(None) => {
                let (cx, _) = settle(cx);
                out(cx)
            }
            Err(e) => finish(cx, Err(e)),
        }
    }
);

heavy!(
    /// Private `SetProp` (`obj.#field = v`, field initializer or compound write):
    /// memoized direct field write, else `private_set_slow`.
    h_set_prop_private,
    b_set_prop_private,
    |cx, go, out| {
        let vm = cx.vm();
        let (o, v) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        let name = cx.k() as u32;
        let ctx = vm.frames[vm.frames.len() - 1].callee;
        let site = super::values::private_site(cx.d(), name);
        if let Some((brand, kind, _, pid)) = vm.private_memo_hit(ctx, site) {
            if kind & 7 == 0 && vm.private_field_set_id(o, brand, pid, v, false) {
                return go(cx, cx.after(1));
            }
        }
        let key: &str = vm.func(cx.d() as usize).string_constants[name as usize].as_str();
        match vm.private_set_slow(cx.d(), cx.ip(), name, o, key, v) {
            Ok(true) => finish_unit(cx, Ok(())),
            Ok(false) => {
                let (cx, _) = settle(cx);
                out(cx)
            }
            Err(e) => finish_unit(cx, Err(e)),
        }
    }
);

heavy!(
    /// `SetPrivate` (strict `obj.#field = v` assignment): memoized direct field
    /// write, else `private_set_strict`.
    h_set_private,
    b_set_private,
    |cx, go, out| {
        let vm = cx.vm();
        let (o, v) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        let name = cx.k() as u32;
        let ctx = vm.frames[vm.frames.len() - 1].callee;
        let site = super::values::private_site(cx.d(), name);
        if let Some((brand, kind, _, pid)) = vm.private_memo_hit(ctx, site) {
            if kind & 7 == 0 && vm.private_field_set_id(o, brand, pid, v, false) {
                return go(cx, cx.after(1));
            }
        }
        let key: &str = vm.func(cx.d() as usize).string_constants[name as usize].as_str();
        let r = vm.private_set_strict(cx.d(), cx.ip(), name, o, key, v);
        finish_unit(cx, r)
    }
);

heavy!(
    /// `MathOp` on Numbers while `Math` and the method are the builtins:
    /// the leaf the frameless callee runs (`lite::leaf_run`).
    h_math,
    b_math,
    |cx, go, out| {
        let vm = cx.vm();
        let Instr::MathOp {
            dst,
            op,
            callee,
            this_v,
            arg_base,
            argc,
        } = *(vm.lite.loops.code as *const Instr).add(cx.ip())
        else {
            return out(cx);
        };
        let intrinsic = if callee == crate::bytecode::NO_REG {
            vm.math_bare_is_intrinsic(op, this_v as u32)
        } else {
            vm.math_method_is_intrinsic(
                native::MATH_METHOD_BASE + op as u16,
                Value::from_bits(cx.get(callee as u32)),
                Value::from_bits(cx.get(this_v as u32)),
            )
        };
        let args = std::slice::from_raw_parts(cx.regs.add(arg_base as usize) as *const Value, argc as usize);
        // Numbers only: anything else's ToNumber can run code.
        if !intrinsic || !args.iter().all(|v| v.is_number()) {
            return out(cx);
        }
        let v = match (op, args) {
            (crate::bytecode::MathFn::Imul, [a, b, ..]) if a.is_int() && b.is_int() => {
                Value::int(a.as_int().wrapping_mul(b.as_int()))
            }
            _ => match vm.eval_math_args(op, args) {
                Ok(x) => Value::num(x),
                Err(_) => return out(cx),
            },
        };
        cx.put(dst as u32, v.bits());
        go(cx, cx.after(1))
    }
);

heavy!(
    /// `FuseIntSwitch` / `FuseStrSwitch`: the dispatch loops' table lookup,
    /// which answers the next position (`d` the function).
    h_switch,
    b_switch,
    |cx, go, out| {
        let vm = cx.vm();
        let ip = cx.ip();
        let running = vm.func(cx.d() as usize);
        let next = match *(vm.lite.loops.code as *const Instr).add(ip) {
            Instr::FuseIntSwitch { ldst, a, dst, n } => vm.int_switch(running, cx.frame_base(), ip, ldst, a, dst, n),
            Instr::FuseStrSwitch { ldst, a, dst, n } => {
                vm.str_switch(running, cx.d(), cx.frame_base(), ip, ldst, a, dst, n)
            }
            _ => return out(cx),
        };
        go(cx, (vm.lite.loops.ops as *const Op).add(next))
    }
);

/// `k` of a `CallMethod` position: its name is `push` and it has one
/// argument (`h_call_method`'s array append), `charCodeAt` and one, or `pop`
/// and none.
const METHOD_PUSH: u64 = 1;
const METHOD_CHAR_CODE_AT: u64 = 2;
const METHOD_POP: u64 = 3;
const METHOD_CALL: u64 = 4;

h!(
    /// Light `s.charCodeAt(i)` handler for flat ASCII strings when
    /// `%String.prototype%.charCodeAt` is pristine and diagnostics are off;
    /// split member calls must also match the function captured before
    /// argument evaluation. On a miss each form keeps its own operands.
    #[inline(never)]
    h_char_code_at<const CAPTURED: usize>,
    |cx| {
        let (obj, at) = if CAPTURED == 1 { (cx.b(), cx.d()) } else { (cx.a(), cx.b()) };
        let (recv, arg) = (Value::from_bits(cx.get(obj)), cx.get(at));
        if recv.is_heap() && is_int(arg) {
            let vm = cx.vm();
            if !vm.builtin_stats_enabled
                && !crate::vm::prof::enabled()
                && vm.str_memo_hit(super::builtins::STR_MEMO_CHAR_CODE_AT)
                && (CAPTURED == 0
                    || vm.str_intrinsic_memo[super::builtins::STR_MEMO_CHAR_CODE_AT]
                        .is_some_and(|(_, _, bits)| bits == cx.get(cx.a())))
            {
                if let HeapObj::Str(s) = vm.heap.get(recv.heap_index()) {
                    if s.is_ascii() {
                        let i = arg as i32;
                        let bytes = s.as_bytes();
                        let out_bits = if i >= 0 && (i as usize) < bytes.len() {
                            int(bytes[i as usize] as i32)
                        } else {
                            Value::num(f64::NAN).bits()
                        };
                        cx.put(cx.c(), out_bits);
                        return go(cx, cx.after(1));
                    }
                }
            }
        }
        if CAPTURED == 1 {
            again!(cx, h_call_this)
        } else {
            again!(cx, h_call_method)
        }
    }
);

h!(
    /// Light `s.toLowerCase()` no-op handler for already-lowercase flat ASCII
    /// strings; any uppercase byte or non-ASCII string tail-calls `h_call_method`.
    #[inline(never)]
    h_str_to_lower,
    |cx| {
        let recv = Value::from_bits(cx.get(cx.a()));
        if recv.is_heap() {
            let vm = cx.vm();
            if !vm.builtin_stats_enabled
                && !crate::vm::prof::enabled()
                && vm.str_memo_hit(super::builtins::STR_MEMO_TO_LOWER)
            {
                if let HeapObj::Str(s) = vm.heap.get(recv.heap_index()) {
                    if s.is_ascii() && !s.as_bytes().iter().any(|b| b.is_ascii_uppercase()) {
                        cx.put(cx.c(), recv.bits());
                        return go(cx, cx.after(1));
                    }
                }
            }
        }
        again!(cx, h_call_method)
    }
);

h!(
    /// Light `s.toUpperCase()` no-op handler for already-uppercase flat ASCII
    /// strings; any lowercase byte or non-ASCII string tail-calls `h_call_method`.
    #[inline(never)]
    h_str_to_upper,
    |cx| {
        let recv = Value::from_bits(cx.get(cx.a()));
        if recv.is_heap() {
            let vm = cx.vm();
            if !vm.builtin_stats_enabled
                && !crate::vm::prof::enabled()
                && vm.str_memo_hit(super::builtins::STR_MEMO_TO_UPPER)
            {
                if let HeapObj::Str(s) = vm.heap.get(recv.heap_index()) {
                    if s.is_ascii() && !s.as_bytes().iter().any(|b| b.is_ascii_lowercase()) {
                        cx.put(cx.c(), recv.bits());
                        return go(cx, cx.after(1));
                    }
                }
            }
        }
        again!(cx, h_call_method)
    }
);

h!(
    /// Light `IterCloseFinally` fast path: normal `for..of` completion has
    /// `kind & 3 == 0` and is a pure no-op; abrupt completion tail-calls
    /// `h_iter_close_finally_heavy`.
    #[inline(never)]
    h_iter_close_finally,
    |cx| {
        let k = cx.get(cx.b());
        if is_int(k) && (k as i32 & 3) == 0 {
            return go(cx, cx.after(1));
        }
        again!(cx, h_iter_close_finally_heavy)
    }
);

heavy!(
    #[inline(never)]
    h_iter_close_finally_heavy,
    b_iter_close_finally,
    |cx, go, out| {
        let vm = cx.vm();
        let it = Value::from_bits(cx.get(cx.a()));
        match Value::from_bits(cx.get(cx.b())).as_int() & 3 {
            1 => {
                let r = vm.iterator_close(it);
                finish_unit(cx, r)
            }
            2 => {
                let _ = vm.iterator_close(it);
                let (cx, _) = settle(cx);
                after_alloc(cx, cx.after(1))
            }
            _ => go(cx, cx.after(1)),
        }
    }
);

heavy!(
    /// `ArrayAppend` (`[a, ...b]` / spread element push): delegates to
    /// `Vm::array_append_op` via `finish_unit` so loops building spread arrays
    /// remain in the runner.
    #[inline(never)]
    h_array_append,
    b_array_append,
    |cx, go, out| {
        let vm = cx.vm();
        let aidx = Value::from_bits(cx.get(cx.a())).heap_index();
        let vv = Value::from_bits(cx.get(cx.b()));
        let r = vm.array_append_op(aidx, vv, cx.d() != 0);
        finish_unit(cx, r)
    }
);

heavy!(
    /// `ObjectSpread` (`{ ...src }`): copies own enumerable properties into
    /// `target` via `Vm::object_spread` so loops constructing spread object
    /// literals remain in the runner.
    #[inline(never)]
    h_object_spread,
    b_object_spread,
    |cx, go, out| {
        let vm = cx.vm();
        let t = Value::from_bits(cx.get(cx.a()));
        let s = Value::from_bits(cx.get(cx.b()));
        let r = vm.object_spread(t, s);
        finish_unit(cx, r)
    }
);

heavy!(
    /// `InitDataProp`: `CreateDataProperty` on a fresh object literal (`a` obj,
    /// `b` val, `d` func_id, `k` name index).
    #[inline(never)]
    h_init_data_prop,
    b_init_data_prop,
    |cx, go, out| {
        let vm = cx.vm();
        let o = Value::from_bits(cx.get(cx.a()));
        let v = Value::from_bits(cx.get(cx.b()));
        let key: &str = match vm.func(cx.d() as usize).string_constants.get(cx.k() as usize) {
            Some(s) => s.as_str(),
            None => return raise(cx, Thrown::from_static("InternalError: invalid static property name")),
        };
        if o.is_heap() {
            let oi = o.heap_index();
            if matches!(vm.heap.get(oi), HeapObj::Object(_)) {
                vm.init_data_prop_static_object(oi, key, v);
                return after_alloc(cx, cx.after(1));
            }
            let k = key.to_string();
            let r = vm.set_prop(o, &k, v, false).map(|_| ());
            return finish_unit(cx, r);
        }
        go(cx, cx.after(1))
    }
);

heavy!(
    /// `TypeOf`: `c = typeof a`.
    #[inline(never)]
    h_typeof,
    b_typeof,
    |cx, go, out| {
        let vm = cx.vm();
        let v = vm.typeof_value(Value::from_bits(cx.get(cx.a())));
        cx.put(cx.c(), v.bits());
        after_alloc(cx, cx.after(1))
    }
);

heavy!(
    /// `LoadClassValue`: inner class-name binding (`d` class_id -> `c` dst).
    #[inline(never)]
    h_load_class_value,
    b_load_class_value,
    |cx, go, out| {
        let vm = cx.vm();
        match vm.class_value_for(cx.d()) {
            Some(v) => {
                let v = match vm.heap.get(v.heap_index()) {
                    HeapObj::Class(c) => match &c.dec {
                        Some(d) if d.replacement.is_heap() => d.replacement,
                        _ => v,
                    },
                    _ => v,
                };
                cx.put(cx.c(), v.bits());
                go(cx, cx.after(1))
            }
            None => raise(
                cx,
                Thrown::from_static("ReferenceError: class binding accessed before initialization"),
            ),
        }
    }
);

heavy!(
    /// `ForInKeys`: runs the three observation-free `for..in` loop reducers
    /// first (matching `dispatch_cold.rs`), then builds the `for..in` key list.
    #[inline(never)]
    h_for_in_keys,
    b_for_in_keys,
    |cx, go, out| {
        let vm = cx.vm();
        let func_id = cx.d();
        let ip = cx.ip();
        if let Some(exit) = vm
            .try_sparse_forin_fold_reduce(func_id, ip)
            .or_else(|| vm.try_forin_count_reduce(func_id, ip))
            .or_else(|| vm.try_forin_sum_reduce(func_id, ip))
        {
            return after_alloc(cx, (vm.lite.loops.ops as *const Op).add(exit));
        }
        let o = Value::from_bits(cx.get(cx.a()));
        let r = if o.is_nullish() {
            Ok(Value::heap(vm.heap.alloc(HeapObj::Array(Vec::new()))))
        } else {
            vm.to_object(o).and_then(|obj| vm.for_in_keys(obj))
        };
        finish(cx, r)
    }
);

heavy!(
    /// `CallWithThisSpread`: `c = a.call(b, ...d)`.
    #[inline(never)]
    h_call_this_spread,
    b_call_this_spread,
    |cx, go, out| {
        let vm = cx.vm();
        let callee_v = Value::from_bits(cx.get(cx.a()));
        let this_v = Value::from_bits(cx.get(cx.b()));
        let args_v = Value::from_bits(cx.get(cx.d()));
        let arg_vec = vm.array_snapshot(args_v.heap_index());
        let r = vm.call_value(callee_v, this_v, &arg_vec);
        finish(cx, r)
    }
);

heavy!(
    /// `ObjectRest`: `{ a, b, ...rest } = src` (`a` src, `c` dst, `d` func_id,
    /// `k` `exclude_start | (exclude_count << 32)`).
    #[inline(never)]
    h_object_rest,
    b_object_rest,
    |cx, go, out| {
        let vm = cx.vm();
        let k = cx.k();
        let r = vm.object_rest_value(cx.frame_base(), cx.d(), cx.a() as u16, k as u32, (k >> 32) as u32);
        finish(cx, r)
    }
);

heavy!(
    /// `CallMethodComputed`: `c = a[b](args)` (`d` arg_base, `k` argc).
    /// Probes `keyed_memo_get` directly for plain objects before falling back to
    /// `Vm::loop_call_method_computed`.
    #[inline(never)]
    h_call_method_computed,
    b_call_method_computed,
    |cx, go, out| {
        let vm = cx.vm();
        let recv = Value::from_bits(cx.get(cx.a()));
        let key = Value::from_bits(cx.get(cx.b()));
        let ip = cx.ip();
        let (base, arg_base, argc) = (cx.frame_base(), cx.d() as u16, cx.k() as u16);
        if recv.is_heap()
            && key.is_heap()
            && matches!(vm.heap.get(recv.heap_index()), HeapObj::Object(_))
        {
            if let Some(method) = vm.keyed_memo_get(recv.heap_index(), key.heap_index()) {
                if let Some((fid, closure)) = vm.ic_plain_fn(method) {
                    if let Some(v) = vm.leaf_call(fid, closure, recv, true, base, arg_base, argc) {
                        cx.put(cx.c(), v.bits());
                        return go(cx, cx.after(1));
                    }
                    let desc = vm.loop_lean_desc(fid);
                    if let Some(first) = vm.loop_enter(
                        fid,
                        closure,
                        desc,
                        Some(recv),
                        base,
                        arg_base,
                        argc,
                        cx.c() as u16,
                        ip + 1,
                        method,
                    ) {
                        return go(cx, first);
                    }
                } else if method.is_heap() {
                    if let HeapObj::Native(id) = *vm.heap.get(method.heap_index()) {
                        let r = if vm.realm_global_objs.is_empty() && vm.realm_fns.is_empty() {
                            vm.call_native_regs(id, recv, base, arg_base, argc)
                        } else {
                            vm.call_value_regs(method, recv, base, arg_base, argc)
                        };
                        return finish(cx, r);
                    }
                }
            }
        }
        match vm.loop_call_method_computed(recv, key, base, arg_base, argc) {
            Ok(LoopMethodRes::Value(v)) => finish(cx, Ok(v)),
            Ok(LoopMethodRes::CallSettled(fid, closure, callee)) => {
                let (cx, on) = settle(cx);
                let base = cx.frame_base();
                let this_ok = vm.is_object_value(recv) || vm.func(fid as usize).is_strict;
                if on {
                    if let Some(v) = vm.leaf_call(fid, closure, recv, this_ok, base, arg_base, argc) {
                        cx.put(cx.c(), v.bits());
                        return go(cx, cx.after(1));
                    }
                    if this_ok {
                        let desc = vm.loop_lean_desc(fid);
                        if let Some(first) = vm.loop_enter(
                            fid,
                            closure,
                            desc,
                            Some(recv),
                            base,
                            arg_base,
                            argc,
                            cx.c() as u16,
                            ip + 1,
                            callee,
                        ) {
                            return go(cx, first);
                        }
                    }
                }
                let r = vm.call_value_regs(callee, recv, base, arg_base, argc);
                finish(cx, r)
            }
            Ok(LoopMethodRes::Call(_, _, _)) | Ok(LoopMethodRes::None) => out(cx),
            Err(e) => finish(cx, Err(e)),
        }
    }
);

heavy!(
    /// `CallMethod`: `c = a.<name>(args)` by the dispatch arm's steps. An
    /// ordinary object's or class instance's method, by the lite loop's
    /// entry for the site, then the method cache's ways and the cache
    /// (`Vm::loop_method_other`):
    /// a leaf run without a frame (`Vm::leaf_call`), any other in a frame
    /// the runner pushes and goes on in (`Vm::loop_enter`); an own native
    /// method. `push` with one argument and `pop` with none on an array;
    /// `charCodeAt` with one on a flat string; any other builtin's method on
    /// a string, an array, a Map or Set or a number
    /// (`Vm::loop_method_builtin`). `b` the first argument's register, `d`
    /// the function, `k` which name.
    h_call_method,
    b_call_method,
    |cx, go, out| {
        let vm = cx.vm();
        let recv = Value::from_bits(cx.get(cx.a()));
        let ip = cx.ip();
        let (base, arg_base) = (cx.frame_base(), cx.b() as u16);
        let argc = (cx.k() >> 16) as u16;
        let which = cx.k() & 0xFFFF;
        let mut at_opt: Option<&Instr> = None;
        let v = if !recv.is_heap() {
            None
        } else {
            // Fast mirror-keyed lookup for ordinary objects and class
            // instances (1-way through 8-way polymorphic sites hit in one
            // probe without loading `Heap::objs[idx]` or `code[ip]`).
            #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
            if let Some((fid, closure, callee, desc)) = vm.loop_method_hit(cx.d(), ip, recv) {
                if let Some(v) = vm.leaf_call(fid, closure, recv, true, base, arg_base, argc) {
                    cx.put(cx.c(), v.bits());
                    return go(cx, cx.after(1));
                }
                let dst = cx.c() as u16;
                return match vm.loop_enter(fid, closure, desc, Some(recv), base, arg_base, argc, dst, ip + 1, callee) {
                    Some(first) => go(cx, first),
                    None => out(cx),
                };
            }
            let at = &*(vm.lite.loops.code as *const Instr).add(ip);
            let Instr::CallMethod { name, .. } = *at else { return out(cx) };
            at_opt = Some(at);
            match vm.heap.get(recv.heap_index()) {
                HeapObj::Object(_) => 'obj_miss: {
                    // The lite loop's entry (the one layout a site
                    // usually has), then every other layout the site has
                    // seen (`Vm::loop_method_other`).
                    let hit = match vm.lite_method_entry(at, cx.d(), ip, recv) {
                        Some(hit) => Some(hit),
                        None => vm.loop_method_other(at, cx.d(), ip, recv, name),
                    };
                    let Some((fid, closure, callee, desc)) = hit else {
                        // An own native method (`Reflect.get(t, k)`), else fall
                        // through to `loop_method_builtin` for generic resolution.
                        let key: &str = vm.func(cx.d() as usize).string_constants[name as usize].as_str();
                        if let Some(id) = vm.ic_call_native(cx.d(), ip, recv, key) {
                            let r = vm.with_argv(base, arg_base, argc, |vm, argv| vm.call_native(id, recv, argv));
                            return finish(cx, r);
                        }
                        break 'obj_miss None;
                    };
                    match vm.leaf_call(fid, closure, recv, true, base, arg_base, argc) {
                        Some(v) => Some(v),
                        None => {
                            let dst = cx.c() as u16;
                            return match vm.loop_enter(fid, closure, desc, Some(recv), base, arg_base, argc, dst, ip + 1, callee) {
                                Some(first) => go(cx, first),
                                None => out(cx),
                            };
                        }
                    }
                }
                HeapObj::Func(_) | HeapObj::Closure { .. } | HeapObj::Native(_)
                    if which == METHOD_CALL
                        && vm.realm_global_objs.is_empty()
                        && vm.realm_fns.is_empty()
                        && vm.fn_call_apply_pristine(recv, "call") =>
                {
                    let (t, at, n) = if argc == 0 {
                        (Value::UNDEFINED, arg_base, 0)
                    } else {
                        (Value::from_bits(cx.get(arg_base as u32)), arg_base + 1, argc - 1)
                    };
                    if let Some((fid, closure, desc)) = vm.loop_resolve_callee(recv) {
                        let this_ok = vm.is_object_value(t) || vm.func(fid as usize).is_strict;
                        if let Some(v) = vm.leaf_call(fid, closure, t, this_ok, base, at, n) {
                            cx.put(cx.c(), v.bits());
                            return go(cx, cx.after(1));
                        }
                        if !this_ok {
                            return out(cx);
                        }
                        return match vm.loop_enter(fid, closure, desc, Some(t), base, at, n, cx.c() as u16, ip + 1, recv) {
                            Some(first) => go(cx, first),
                            None => out(cx),
                        };
                    }
                    if let HeapObj::Native(tid) = *vm.heap.get(recv.heap_index()) {
                        let r = vm.call_native_regs(tid, t, base, at, n);
                        return finish(cx, r);
                    }
                    return out(cx);
                }
                HeapObj::Array(_) if which == METHOD_PUSH => {
                    vm.interp_array_push_fast(recv, Value::from_bits(cx.get(cx.b())))
                }
                HeapObj::Array(_) if which == METHOD_POP => vm.interp_array_pop_fast(recv),
                HeapObj::Str(_) if which == METHOD_CHAR_CODE_AT => {
                    vm.interp_char_code_at_fast(recv, Value::from_bits(cx.get(cx.b())))
                }
                // A Map's, WeakMap's, or Set's direct fast lane (`get`/`set`/`has`/`add`/`delete`):
                // nothing in it runs program code, so the registers stand and
                // only a collection can be due (a `set`/`add` that grew it).
                HeapObj::Map { .. } | HeapObj::WeakMap { .. } | HeapObj::Set(_) if argc == 1 || argc == 2 => {
                    let key: &str = vm.func(cx.d() as usize).string_constants[name as usize].as_str();
                    match vm.interp_map_method_fast(recv, key, base, arg_base, argc) {
                        Ok(Some(v)) => {
                            cx.put(cx.c(), v.bits());
                            return after_alloc(cx, cx.after(1));
                        }
                        Ok(None) => None,
                        Err(e) => return raise(cx, e),
                    }
                }
                _ => None,
            }
        };
        match v {
            Some(v) => {
                cx.put(cx.c(), v.bits());
                go(cx, cx.after(1))
            }
            None => {
                let at = match at_opt {
                    Some(at) => at,
                    None => &*(vm.lite.loops.code as *const Instr).add(ip),
                };
                let Instr::CallMethod { name, .. } = *at else { return out(cx) };
                match vm.loop_method_builtin(cx.d(), ip, recv, name, base, arg_base, argc) {
                    Ok(LoopMethodRes::None) => {
                        let (cx, _) = settle(cx);
                        out(cx)
                    }
                    Ok(LoopMethodRes::Value(v)) => finish(cx, Ok(v)),
                    Ok(LoopMethodRes::Call(fid, closure, callee)) => {
                        let this_ok = vm.is_object_value(recv) || vm.func(fid as usize).is_strict;
                        if let Some(v) = vm.leaf_call(fid, closure, recv, this_ok, base, arg_base, argc) {
                            cx.put(cx.c(), v.bits());
                            return go(cx, cx.after(1));
                        }
                        if !this_ok {
                            return out(cx);
                        }
                        let desc = vm.loop_lean_desc(fid);
                        match vm.loop_enter(fid, closure, desc, Some(recv), base, arg_base, argc, cx.c() as u16, ip + 1, callee) {
                            Some(first) => go(cx, first),
                            None => out(cx),
                        }
                    }
                    Ok(LoopMethodRes::CallSettled(fid, closure, callee)) => {
                        let (cx, on) = settle(cx);
                        let base = cx.frame_base();
                        let this_ok = vm.is_object_value(recv) || vm.func(fid as usize).is_strict;
                        if on {
                            if let Some(v) = vm.leaf_call(fid, closure, recv, this_ok, base, arg_base, argc) {
                                cx.put(cx.c(), v.bits());
                                return go(cx, cx.after(1));
                            }
                            if this_ok {
                                let desc = vm.loop_lean_desc(fid);
                                if let Some(first) = vm.loop_enter(fid, closure, desc, Some(recv), base, arg_base, argc, cx.c() as u16, ip + 1, callee) {
                                    return go(cx, first);
                                }
                            }
                        }
                        let r = vm.call_value_regs(callee, recv, base, arg_base, argc);
                        finish(cx, r)
                    }
                    Err(e) => finish(cx, Err(e)),
                }
            }
        }
    }
);

heavy!(
    /// `Call`: `c = a(args)` when the callee is a plain function (leaf or
    /// runner-pushed frame) or a direct native/bound/native-closure callee
    /// (`b` the first argument's register, `d` the function, `k` the
    /// argument count).
    h_call,
    b_call,
    |cx, go, out| {
        let vm = cx.vm();
        let callee = Value::from_bits(cx.get(cx.a()));
        let ip = cx.ip();
        let (base, arg_base, argc) = (cx.frame_base(), cx.b() as u16, cx.k() as u16);
        if let Some((fid, closure, desc)) = vm.loop_resolve(cx.d(), ip, callee) {
            if let Some(v) = vm.leaf_call(fid, closure, Value::UNDEFINED, false, base, arg_base, argc) {
                cx.put(cx.c(), v.bits());
                return go(cx, cx.after(1));
            }
            return match vm.loop_enter(fid, closure, desc, None, base, arg_base, argc, cx.c() as u16, ip + 1, callee) {
                Some(first) => go(cx, first),
                None => out(cx),
            };
        }
        if callee.is_heap() {
            let cidx = callee.heap_index();
            let native_id = match vm.heap.get(cidx) {
                HeapObj::Native(id) => Some(*id),
                _ => None,
            };
            if let Some(id) = native_id {
                let r = if vm.realm_global_objs.is_empty() && vm.realm_fns.is_empty() {
                    vm.call_native_regs(id, Value::UNDEFINED, base, arg_base, argc)
                } else {
                    vm.call_value_regs(callee, Value::UNDEFINED, base, arg_base, argc)
                };
                return finish(cx, r);
            }
            let via_call_value = matches!(
                vm.heap.get(cidx),
                HeapObj::Bound { .. }
                    | HeapObj::NativeClosure { .. }
                    | HeapObj::Proxy { .. }
                    | HeapObj::Wrapped { .. }
                    | HeapObj::CombinatorResolver { .. }
            ) || matches!(vm.heap.get(cidx), HeapObj::Object(m) if m.is_ctor)
                || (vm.fn_proto != 0 && cidx == vm.fn_proto);
            if via_call_value {
                let r = vm.call_value_regs(callee, Value::UNDEFINED, base, arg_base, argc);
                return finish(cx, r);
            }
        }
        out(cx)
    }
);

heavy!(
    /// `TailCall`: proper tail call (`a` callee, `b` arg_base, `d` caller
    /// func_id, `k` argc). Runs a leaf callee framelessly and returns to the
    /// caller when inside a runner-pushed frame, or reuses the current frame
    /// in place via `loop_tail_enter` (including the entry frame when it has
    /// no active exception handlers).
    h_tail_call,
    b_tail_call,
    |cx, go, out| {
        let vm = cx.vm();
        let top = vm.frames.len() - 1;
        if !vm.frames[top].handlers.is_empty() {
            return out(cx);
        }
        let callee = Value::from_bits(cx.get(cx.a()));
        let ip = cx.ip();
        let Some((fid, closure, desc)) = vm.loop_resolve(cx.d(), ip, callee) else {
            return out(cx);
        };
        let (base, arg_base, argc) = (cx.frame_base(), cx.b() as u16, cx.k() as u16);
        if vm.loop_returns()
            && !vm.frames[top].construct_this
            && vm.frames[top].handlers.capacity() == 0
        {
            if let Some(v) = vm.leaf_call(fid, closure, Value::UNDEFINED, false, base, arg_base, argc) {
                return go(cx, vm.loop_return_now(v));
            }
        }
        match vm.loop_tail_enter(fid, closure, desc, base, arg_base, argc, callee) {
            Some(first) => go(cx, first),
            None => out(cx),
        }
    }
);

heavy!(
    /// `New`: `c = new a(…)` (`b` the first argument's register, `d` the
    /// count) by the dispatch arm's ways: a store-only constructor
    /// (`Vm::new_stored`); a plain constructor function or fieldless base
    /// class pushed directly inside the runner; otherwise `Vm::construct` via
    /// `finish` (derived classes, classes with fields, built-in constructors)
    /// so enclosing parser/DOM loops stay in the runner.
    h_new,
    b_new,
    |cx, go, out| {
        let vm = cx.vm();
        let cv = Value::from_bits(cx.get(cx.a()));
        let (arg_base, argc) = (cx.b() as u16, cx.d() as u16);
        let base = cx.frame_base();
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        if let Some(v) = vm.new_stored(cv, base, arg_base, argc) {
            cx.put(cx.c(), v.bits());
            return after_alloc(cx, cx.after(1));
        }
        let flat = match vm.flat_new_instance(cv) {
            Some((fid, closure, obj)) => Some((fid, closure, obj, cv)),
            None => match vm.flat_new_class_target(cv) {
                Some(target) if vm.loop_class_fieldless(cv) => match vm.flat_new_class_make(cv, target) {
                    Ok(made) => Some(made),
                    Err(_) => return out(cx),
                },
                _ => None,
            },
        };
        if let Some((fid, closure, obj, callee)) = flat {
            let desc = vm.loop_lean_desc(fid);
            vm.pending_new_target = cv;
            return match vm.loop_enter(fid, closure, desc, Some(obj), base, arg_base, argc, cx.c() as u16, cx.ip() + 1, callee) {
                Some(first) => {
                    let n = vm.frames.len();
                    vm.frames[n - 1].construct_this = true;
                    go(cx, first)
                }
                None => {
                    vm.pending_new_target = Value::UNDEFINED;
                    out(cx)
                }
            };
        }
        let ip = cx.ip();
        let n = argc as usize;
        let r = if n <= 8 {
            let mut small = [Value::UNDEFINED; 8];
            for (k, slot) in small[..n].iter_mut().enumerate() {
                *slot = Value::from_bits(cx.get(arg_base as u32 + k as u32));
            }
            vm.sync_top_ip(ip);
            vm.construct(cv, &small[..n])
        } else {
            let args: Vec<Value> = (0..argc)
                .map(|k| Value::from_bits(cx.get(arg_base as u32 + k as u32)))
                .collect();
            vm.sync_top_ip(ip);
            vm.construct(cv, &args)
        };
        finish(cx, r)
    }
);

heavy!(
    /// `Return` from a frame this entry pushed: the value in `a` to the
    /// caller, and on at the position after its call (`Vm::loop_return`).
    /// The return of the frame the runner entered in is the dispatch
    /// loop's.
    h_return,
    b_return,
    |cx, go, out| {
        match cx.vm().loop_return(Value::from_bits(cx.get(cx.a()))) {
            Some(next) => go(cx, next),
            None => out(cx),
        }
    }
);

heavy!(
    /// `FuseAddReturn`: `c = a + b` on two Numbers, then `Return` of `d`
    /// (`h_return`). Nothing is written unless the return is the runner's.
    h_add_return,
    b_add_return,
    |cx, go, out| {
        let vm = cx.vm();
        let (x, y) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        if !vm.loop_returns() || !(x.is_number() && y.is_number()) {
            return out(cx);
        }
        let r = if x.is_int() && y.is_int() {
            match x.as_int().checked_add(y.as_int()) {
                Some(v) => Value::int(v),
                None => Value::num(x.as_int() as f64 + y.as_int() as f64),
            }
        } else {
            Value::num(x.as_f64() + y.as_f64())
        };
        cx.put(cx.c(), r.bits());
        let v = Value::from_bits(cx.get(cx.d()));
        go(cx, vm.loop_return_now(v))
    }
);

heavy!(
    /// `CallWithThis`: `c = a.call(b, args)` in a member call's spec order,
    /// by the dispatch arm's steps. A plain function whose `this` needs no
    /// boxing (a strict callee, or an object): a leaf run without a frame,
    /// any other in a frame the runner pushes. A native callee
    /// (`s.charCodeAt(g)`, `map.get(g)`): `Vm::loop_call_this_native`. `d`
    /// the first argument's register, `k` the count under the site's name.
    h_call_this,
    b_call_this,
    |cx, go, out| {
        let vm = cx.vm();
        let (callee, this_val) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        let (base, arg_base, argc) = (cx.frame_base(), cx.d() as u16, cx.k() as u16);
        let Some((fid, closure)) = vm.ic_plain_fn(callee) else {
            // `fn.call(thisArg, ...)` on a plain function, closure, or native.
            if callee.is_heap()
                && vm.realm_global_objs.is_empty()
                && vm.realm_fns.is_empty()
                && matches!(vm.heap.get(callee.heap_index()), HeapObj::Native(id) if *id == native::FN_CALL)
            {
                let (t, at, n) = if argc == 0 {
                    (Value::UNDEFINED, arg_base, 0)
                } else {
                    (Value::from_bits(cx.get(arg_base as u32)), arg_base + 1, argc - 1)
                };
                if let Some((fid, closure, desc)) = vm.loop_resolve_callee(this_val) {
                    let this_ok = vm.is_object_value(t) || vm.func(fid as usize).is_strict;
                    if let Some(v) = vm.leaf_call(fid, closure, t, this_ok, base, at, n) {
                        cx.put(cx.c(), v.bits());
                        return go(cx, cx.after(1));
                    }
                    if !this_ok {
                        return out(cx);
                    }
                    return match vm.loop_enter(fid, closure, desc, Some(t), base, at, n, cx.c() as u16, cx.ip() + 1, this_val) {
                        Some(first) => go(cx, first),
                        None => out(cx),
                    };
                }
                if this_val.is_heap() {
                    if let HeapObj::Native(tid) = *vm.heap.get(this_val.heap_index()) {
                        let r = vm.call_native_regs(tid, t, base, at, n);
                        return finish(cx, r);
                    }
                }
            }
            let name = (cx.k() >> 32) as u32;
            // The two leaves first: nothing of theirs runs code.
            if let Some(v) = vm.captured_leaf_call(this_val, callee, base, arg_base, argc) {
                cx.put(cx.c(), v.bits());
                return go(cx, cx.after(1));
            }
            return match vm.loop_call_this_native(vm.lite.loops.func, name, callee, this_val, base, arg_base, argc) {
                Ok(LoopNativeRes::None) => {
                    let (cx, _) = settle(cx);
                    out(cx)
                }
                Ok(LoopNativeRes::Pure(v)) => {
                    cx.put(cx.c(), v.bits());
                    after_alloc(cx, cx.after(1))
                }
                Ok(LoopNativeRes::Full(v)) => finish(cx, Ok(v)),
                Err(e) => finish(cx, Err(e)),
            };
        };
        let this_ok = vm.is_object_value(this_val) || vm.func(fid as usize).is_strict;
        if let Some(v) = vm.leaf_call(fid, closure, this_val, this_ok, base, arg_base, argc) {
            cx.put(cx.c(), v.bits());
            return go(cx, cx.after(1));
        }
        if !this_ok {
            return out(cx);
        }
        let desc = vm.loop_lean_desc(fid);
        match vm.loop_enter(fid, closure, desc, Some(this_val), base, arg_base, argc, cx.c() as u16, cx.ip() + 1, callee) {
            Some(first) => go(cx, first),
            None => out(cx),
        }
    }
);

heavy!(
    /// `ReturnUndefined`: as `h_return`.
    h_return_undefined,
    b_return_undefined,
    |cx, go, out| {
        match cx.vm().loop_return(Value::UNDEFINED) {
            Some(next) => go(cx, next),
            None => out(cx),
        }
    }
);

/// Fill the running frame's relocation-safe upvalue cache on first access:
/// - `1..=3` inline captures pack into `upv_tag` (`bit 63 | (n << 32) | c0`)
///   and `upv` (`c1 | (c2 << 32)`) — zero memory load on reads, zero pointer
///   into `Heap::objs`, works for all 3 `Upvals::Inline` slots.
/// - `>= 4` heap captures store `(Vec::as_ptr(), len)` (stable across
///   `Heap::objs` growth).
#[cold]
#[inline(never)]
unsafe fn upval_list(vm: *mut c_void) -> bool {
    let vm = &mut *(vm as *mut Vm);
    let closure = vm.lite.loops.closure;
    if closure == NO_CLOSURE || closure as usize >= vm.heap.len() {
        return false;
    }
    match vm.heap.get(closure) {
        HeapObj::Closure {
            upvalues: crate::heap::Upvals::Inline { len, slots },
            ..
        } => {
            let n = *len as usize;
            if n == 0 || n > crate::heap::INLINE_UPVALS_CAP {
                return false;
            }
            if n <= 3 {
                let c1 = if n >= 2 { slots[1] as u64 } else { 0 };
                let c2 = if n >= 3 { slots[2] as u64 } else { 0 };
                vm.lite.loops.upv = c1 | (c2 << 32);
                vm.lite.loops.upv_tag = (1u64 << 63) | ((n as u64) << 32) | (slots[0] as u64);
            } else {
                vm.lite.loops.upv = 0;
                vm.lite.loops.upv_tag = (1u64 << 61) | (n as u64);
            }
            true
        }
        HeapObj::Closure {
            upvalues: crate::heap::Upvals::Vals { len, .. },
            ..
        } => {
            if *len == 0 {
                return false;
            }
            vm.lite.loops.upv = 0;
            vm.lite.loops.upv_tag = (1u64 << 62) | (*len as u64);
            true
        }
        HeapObj::Closure {
            upvalues: crate::heap::Upvals::Heap(v),
            ..
        } => {
            vm.lite.loops.upv = v.as_ptr() as usize as u64;
            vm.lite.loops.upv_tag = v.len() as u64;
            true
        }
        _ => false,
    }
}

/// The cell of the running closure's captured variable `idx`, when it holds
/// a value (a binding still in its dead zone is the dispatch arm's error).
#[inline(always)]
unsafe fn upval(cx: Cx, idx: u32) -> Option<(u32, Value)> {
    let vm = cx.vm();
    if vm.lite.loops.upv_tag == 0 && !upval_list(cx.vm) {
        return None;
    }
    let t = &vm.lite.loops;
    let tag = t.upv_tag;
    let cell = if tag & (1u64 << 63) != 0 {
        let n = ((tag >> 32) & 0x3) as u32;
        if idx >= n {
            return None;
        }
        match idx {
            0 => tag as u32,
            1 => t.upv as u32,
            _ => (t.upv >> 32) as u32,
        }
    } else if tag & (1u64 << 62) != 0 {
        let n = (tag & 0xFFFF_FFFF) as u32;
        if idx >= n {
            return None;
        }
        return Some((u32::MAX, vm.closure_upvalue_val(t.closure, idx as u16)));
    } else if tag & (1u64 << 61) != 0 {
        let n = (tag & 0xFFFF_FFFF) as u32;
        if idx >= n {
            return None;
        }
        vm.closure_upvalue(t.closure, idx as u16)
    } else {
        if idx as u64 >= tag {
            return None;
        }
        // SAFETY: `upv` is a live `Upvals::Heap` buffer pointer (`upval_list`),
        // dropped at every frame change, and `idx < len`.
        *(t.upv as usize as *const u32).add(idx as usize)
    };
    let v = vm.heap.cell_get(cell);
    (!v.is_uninitialized()).then_some((cell, v))
}

h!(
    /// `UpvalGet`: `c` = the closure's captured variable `d`.
    h_upval_get,
    |cx| {
        let Some((_, v)) = upval(cx, cx.d()) else { return out(cx) };
        cx.put(cx.c(), v.bits());
        go(cx, cx.after(1))
    }
);

h!(
    /// `FuseUpvalGetMove`: `h_upval_get`, then `b = a`.
    h_upval_get_move,
    |cx| {
        let Some((_, v)) = upval(cx, cx.d()) else { return out(cx) };
        cx.put(cx.c(), v.bits());
        cx.put(cx.b(), cx.get(cx.a()));
        go(cx, cx.after(2))
    }
);

heavy!(
    /// `UpvalSet`: the closure's captured variable `d` = `a`, unless it is
    /// a constant or a function's own name (the dispatch arm's).
    h_upval_set,
    b_upval_set,
    |cx, go, out| {
        let vm = cx.vm();
        let Some((cell, _)) = upval(cx, cx.d()) else { return out(cx) };
        if cell == u32::MAX
            || (!vm.const_cells.is_empty() && vm.const_cells.contains(&cell))
            || (!vm.fn_name_cells.is_empty() && vm.fn_name_cells.contains(&cell))
        {
            return out(cx);
        }
        vm.heap.upval_cell_set(cell, Value::from_bits(cx.get(cx.a())));
        go(cx, cx.after(1))
    }
);

h!(
    /// `CellGet`: `c` = the variable in the cell register `a` holds.
    h_cell_get,
    |cx| {
        let v = cx.vm().heap.cell_get(Value::from_bits(cx.get(cx.a())).heap_index());
        if v.is_uninitialized() {
            return out(cx);
        }
        cx.put(cx.c(), v.bits());
        go(cx, cx.after(1))
    }
);

heavy!(
    /// `CellSet`: the variable in the cell register `a` holds = `b`.
    h_cell_set,
    b_cell_set,
    |cx, go, out| {
        let cell = Value::from_bits(cx.get(cx.a())).heap_index();
        cx.vm().heap.cell_set(cell, Value::from_bits(cx.get(cx.b())));
        go(cx, cx.after(1))
    }
);

heavy!(
    /// `IterNext`, as the dispatch arm steps it. Over an array the
    /// iteration reads directly (its first case): the element at the cursor
    /// `b` of the array `a` into `c` with `d` false, or `d` true past the
    /// last. A generator the arm runs as a frame of its own loop is the
    /// arm's; every other iterator takes the arm's general step.
    h_iter_next,
    b_iter_next,
    |cx, go, out| {
        let vm = cx.vm();
        let it = Value::from_bits(cx.get(cx.a()));
        if !it.is_heap() {
            return out(cx);
        }
        let idx = it.heap_index();
        if (vm.array_js_len.is_empty() || !vm.array_js_len.contains_key(&idx)) && !vm.array_elements_overlaid(idx) {
            let cur = array_index(Value::from_bits(cx.get(cx.b()))).unwrap_or(0);
            if let HeapObj::Array(items) = vm.heap.get(idx) {
                match items.get(cur) {
                    Some(v) if !v.is_hole() => {
                        let v = *v;
                        cx.put(cx.c(), v.bits());
                        cx.put(cx.d(), Value::bool(false).bits());
                        cx.put(cx.b(), Value::int((cur + 1) as i32).bits());
                        return go(cx, cx.after(1));
                    }
                    Some(_) => {}
                    None => {
                        cx.put(cx.d(), Value::bool(true).bits());
                        return go(cx, cx.after(1));
                    }
                }
            }
        }
        let Instr::IterNext { next, .. } = *(vm.lite.loops.code as *const Instr).add(cx.ip()) else {
            return out(cx);
        };
        let base = cx.frame_base();
        if vm.iter_generator_direct(base, it, next) {
            return out(cx);
        }
        let r = vm.iter_next_step(base, it, cx.c() as u16, cx.d() as u16, cx.b() as u16, next);
        finish_unit(cx, r)
    }
);

heavy!(
    /// `NewArray`: `c` = an array of the `d` registers from `a`.
    h_new_array,
    b_new_array,
    |cx, go, out| {
        let vm = cx.vm();
        let (first, n) = (cx.a(), cx.d());
        let mut items = vm.heap.take_arr_buf(n as usize);
        for i in 0..n {
            items.push(Value::from_bits(cx.get(first + i)));
        }
        let v = Value::heap(vm.heap.alloc(HeapObj::Array(items)));
        // ArrayCreate uses the current realm's %Array.prototype%.
        vm.realm_born(v.heap_index(), vm.arr_proto);
        cx.put(cx.c(), v.bits());
        after_alloc(cx, cx.after(1))
    }
);

heavy!(
    /// `NewObject`: `c` = an empty object with room for `k` properties.
    h_new_object,
    b_new_object,
    |cx, go, out| {
        let vm = cx.vm();
        let v = Value::heap(vm.heap.alloc(HeapObj::Object(Box::new(ObjMap::with_capacity(cx.k() as usize)))));
        vm.realm_born(v.heap_index(), vm.obj_proto);
        cx.put(cx.c(), v.bits());
        after_alloc(cx, cx.after(1))
    }
);

heavy!(
    /// `FinalizeObject`: `c` = the object literal of the site's key plan
    /// over the values from `a`, as the dispatch arm builds it. `k` the
    /// plan's address, `b` the count under the plan's index, `d` the
    /// function: `decode` asked the arm's checks of the plan once, and a
    /// plan they refuse is the arm's to refuse.
    h_finalize_object,
    b_finalize_object,
    |cx, go, out| {
        let vm = cx.vm();
        // SAFETY: an entry of the function's `static_key_plans`, which lives
        // as long as the program (`'p`), and so the VM (`decode`).
        let plan: &crate::bytecode::StaticKeyPlan = &*(cx.k() as *const crate::bytecode::StaticKeyPlan);
        let (count, plan_idx) = ((cx.b() & 0xFFFF) as usize, (cx.b() >> 16) as u16);
        // Positions are rebuilt when a function's body is replaced
        // (`LoopFn::code`), so the plan is still the function's.
        debug_assert!(std::ptr::eq(plan, &vm.func(cx.d() as usize).static_key_plans[plan_idx as usize]));
        let shape = vm.finalize_shape(cx.d(), plan_idx, plan);
        // The values straight from the window: the allocation moves no
        // register file, and a recycled cell is never the window.
        let vals = std::slice::from_raw_parts(cx.regs.add(cx.a() as usize) as *const Value, count);
        let v = Value::heap(vm.alloc_finalized_site(plan, vals, shape));
        vm.realm_born(v.heap_index(), vm.obj_proto);
        cx.put(cx.c(), v.bits());
        after_alloc(cx, cx.after(1))
    }
);

heavy!(
    /// `MakeClosure` and `MakeArrow`: `c` = a closure of function `d` over
    /// the frame's cells (`k` set: an arrow, its `this` in `a`).
    h_make_closure,
    b_make_closure,
    |cx, go, out| {
        let vm = cx.vm();
        let this_reg = (cx.k() != 0).then_some(cx.a() as u16);
        let v = vm.make_closure_in_frame(vm.frames.len() - 1, cx.frame_base(), cx.d(), this_reg);
        cx.put(cx.c(), v.bits());
        after_alloc(cx, cx.after(1))
    }
);

heavy!(
    /// `MakeCell`: register `c` = a cell holding what it held; `MakeCellTdz`
    /// (`k` set): a cell in its dead zone.
    h_make_cell,
    b_make_cell,
    |cx, go, out| {
        let init = if cx.k() != 0 {
            Value::UNINITIALIZED
        } else {
            Value::from_bits(cx.get(cx.c()))
        };
        let cell = cx.vm().heap.alloc_cell(init);
        cx.put(cx.c(), Value::heap(cell).bits());
        after_alloc(cx, cx.after(1))
    }
);

heavy!(
    /// `PushHandler` and `PushFinally`: the frame's handler stack takes the
    /// instruction's `catch` or `finally`.
    h_push_handler,
    b_push_handler,
    |cx, go, out| {
        let vm = cx.vm();
        let handler = match *(vm.lite.loops.code as *const Instr).add(cx.ip()) {
            Instr::PushHandler { catch_target, catch_reg } => crate::heap::Handler::Catch {
                target: catch_target,
                reg: catch_reg,
            },
            Instr::PushFinally { target, kind_reg, val_reg } => crate::heap::Handler::Finally {
                target,
                kind_reg,
                val_reg,
            },
            _ => return out(cx),
        };
        let top = vm.frames.len() - 1;
        // A recycled buffer for the frame's first push.
        if vm.frames[top].handlers.capacity() == 0 {
            vm.frames[top].handlers = super::handler_pool::take(&mut vm.handler_pool);
        }
        vm.frames[top].handlers.push(handler);
        go(cx, cx.after(1))
    }
);

heavy!(
    /// `PopHandler`, `PopFinally` and `FusePopHandlerJump`: the frame's
    /// handler stack gives its last back, and on at `d`.
    h_pop_handler,
    b_pop_handler,
    |cx, go, out| {
        let vm = cx.vm();
        let top = vm.frames.len() - 1;
        vm.frames[top].handlers.pop();
        go(cx, cx.target())
    }
);

h!(
    /// `EndFinally` after a `finally` entered in the ordinary course (its
    /// kind register `a` holds 0): on. Any abrupt completion tail-calls
    /// `h_end_finally_heavy` (`b` is `val_reg`).
    h_end_finally,
    |cx| {
        let kind = cx.get(cx.a());
        if is_int(kind) && (kind as u32 & 3) == 0 {
            return go(cx, cx.after(1));
        }
        again!(cx, h_end_finally_heavy)
    }
);

heavy!(
    #[inline(never)]
    h_end_finally_heavy,
    b_end_finally,
    |cx, go, out| {
        let vm = cx.vm();
        let kind = cx.get(cx.a());
        if !is_int(kind) {
            return out(cx);
        }
        let raw = kind as i32;
        match raw & 3 {
            1 => {
                let v = Value::from_bits(cx.get(cx.b()));
                let top = vm.frames.len() - 1;
                if vm.frames[top]
                    .handlers
                    .iter()
                    .any(|h| matches!(h, crate::heap::Handler::Finally { .. }))
                {
                    let target = vm.route_through_finally(1, v).unwrap() as usize;
                    return go(cx, (vm.lite.loops.ops as *const Op).add(target));
                }
                let n = vm.frames.len();
                if n > vm.lite.loops.floor
                    && matches!(vm.lite.loops.fns.get(vm.frames[n - 2].func as usize), Some(Some(_)))
                {
                    vm.frames[top].handlers.clear();
                    return go(cx, vm.loop_return_now(v));
                }
                out(cx)
            }
            2 => {
                let v = Value::from_bits(cx.get(cx.b()));
                let top = vm.frames.len() - 1;
                vm.frames[top].ip = cx.ip();
                vm.pending_throw = Some(v);
                let msg = vm.throw_message(v);
                raise(cx, Thrown(msg))
            }
            3 => {
                let jump_target = Value::from_bits(cx.get(cx.b())).as_int() as u32;
                let floor = (raw >> 2) as usize;
                let ip = cx.ip();
                let next = vm
                    .route_jump_through_finally(jump_target, floor)
                    .unwrap_or(jump_target) as usize;
                let target = (vm.lite.loops.ops as *const Op).add(next);
                if next < ip {
                    vm.maybe_gc();
                    if vm.heap.gc_requested()
                        || stack_ptr() < vm.lite.loops.stack_floor
                        || vm.lite.loops.fuel <= 1
                    {
                        return Done {
                            next: target as usize | LEAVE | PAUSE,
                            vm: cx.vm,
                        };
                    }
                    vm.lite.loops.fuel -= 1;
                }
                go(cx, target)
            }
            _ => go(cx, cx.after(1)),
        }
    }
);

heavy!(
    /// `FuseTypeOfJump`: `c = (typeof a is the type k names)`, negated as
    /// `k` says, then a branch on it to `d`, or on two positions.
    h_typeof_jump,
    b_typeof_jump,
    |cx, go, out| {
        let k = cx.k();
        let m = (cx.vm().type_code(Value::from_bits(cx.get(cx.a()))) == k as u8) != (k >> 8 & 1 != 0);
        cx.put(cx.c(), Value::bool(m).bits());
        if m == (k >> 9 & 1 != 0) {
            go(cx, cx.target())
        } else {
            go(cx, cx.after(2))
        }
    }
);

slow!(s_null_jump, |cx| {
    // A heap value loosely equals `null` only as `document.all` does.
    let v = Value::from_bits(cx.get(cx.a()));
    let k = cx.k();
    let r = cx.vm().is_htmldda_index(v.heap_index()) != (k & 1 != 0);
    cx.put(cx.c(), Value::bool(r).bits());
    if r == (k & 2 != 0) {
        go(cx, cx.target())
    } else {
        go(cx, cx.after(3))
    }
});

h!(
    /// `FuseNullJump`: `b = null; c = (a == null)`, negated as `k` says,
    /// then a branch on it to `d`, or on three positions.
    h_null_jump,
    |cx| {
        cx.put(cx.b(), Value::NULL.bits());
        let v = Value::from_bits(cx.get(cx.a()));
        if v.is_heap() {
            return again!(cx, s_null_jump);
        }
        let k = cx.k();
        let r = v.is_nullish() != (k & 1 != 0);
        cx.put(cx.c(), Value::bool(r).bits());
        if r == (k & 2 != 0) {
            go(cx, cx.target())
        } else {
            go(cx, cx.after(3))
        }
    }
);

heavy!(
    /// `LooseEq` and `LooseNe` on operands that are not two Int32s: `null`
    /// and `undefined` by `loose_eq_nullish`, else the general comparison.
    h_loose_eq_any,
    b_loose_eq_any,
    |cx, go, out| {
        let vm = cx.vm();
        let (x, y) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        let ne = cx.k() != 0;
        match vm.loose_eq_nullish(x, y) {
            Some(r) => {
                cx.put(cx.c(), Value::bool(r != ne).bits());
                go(cx, cx.after(1))
            }
            None => finish(cx, vm.loose_eq(x, y).map(|r| Value::bool(r != ne))),
        }
    }
);

h!(
    /// `LooseEq` (`k` 0) and `LooseNe` (`k` 1): `c = (a == b)` on two
    /// Int32s, as `Eq` decides them.
    h_loose_eq,
    |cx| {
        let (x, y) = (cx.get(cx.a()), cx.get(cx.b()));
        if !ints(x, y) {
            return again!(cx, h_loose_eq_any);
        }
        cx.put(cx.c(), Value::bool((x == y) != (cx.k() != 0)).bits());
        go(cx, cx.after(1))
    }
);

heavy!(
    /// `StrAppendIndex`: `c = a + b[d]`, scratch register in `k`.
    h_str_append_index,
    b_str_append_index,
    |cx, go, out| {
        let vm = cx.vm();
        let av = Value::from_bits(cx.get(cx.a()));
        let ov = Value::from_bits(cx.get(cx.b()));
        let kv = Value::from_bits(cx.get(cx.d()));
        // A flat byte append may allocate, but cannot re-enter JS or move
        // the register file. Only the general indexed read needs settle.
        if let Some(v) = vm.str_append_index_ascii_fast(av, ov, kv) {
            cx.put(cx.c(), v.bits());
            return after_alloc(cx, cx.after(1));
        }
        let base = cx.frame_base();
        let scratch = cx.k() as u16;
        let r = match vm.get_index(ov, kv) {
            Ok(bv) => {
                vm.set(base, scratch, bv);
                let (av, bv) = (vm.get(base, cx.a() as u16), vm.get(base, scratch));
                match vm.str_append_inplace(av, bv) {
                    Some(r) => Ok(r),
                    None => vm.add_values(av, bv),
                }
            }
            Err(e) => Err(e),
        };
        finish(cx, r)
    }
);

heavy!(
    /// `GetIterator`: `c` = the iterator of `a`.
    h_get_iterator,
    b_get_iterator,
    |cx, go, out| {
        let v = Value::from_bits(cx.get(cx.a()));
        finish(cx, cx.vm().get_iterator(v))
    }
);

h!(
    /// `ToConcatKey`: `c = a` for primitives and strings (no user code);
    /// non-string heap values (which run `ToPrimitive`) leave to dispatch.
    h_to_concat_key,
    |cx| {
        let v = Value::from_bits(cx.get(cx.a()));
        if !v.is_heap() || cx.vm().heap.is_str_like(v.heap_index()) {
            cx.put(cx.c(), v.bits());
            return go(cx, cx.after(1));
        }
        out(cx)
    }
);

heavy!(
    /// `GetIndexConcat`: `c = a[<const d> + b]`.
    h_get_index_concat,
    b_get_index_concat,
    |cx, go, out| {
        let vm = cx.vm();
        let (o, k) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        let name = cx.d();
        let fid = vm.lite.loops.func;
        if let Some(v) = vm.try_get_index_concat_fast(o, name, k, fid) {
            cx.put(cx.c(), v.bits());
            return go(cx, cx.after(1));
        }
        finish(cx, vm.get_index_concat(o, name, k, fid))
    }
);

heavy!(
    /// `SetIndexConcat`: `a[<const d> + b] = c`.
    h_set_index_concat,
    b_set_index_concat,
    |cx, go, out| {
        let vm = cx.vm();
        let (o, k, v) = (
            Value::from_bits(cx.get(cx.a())),
            Value::from_bits(cx.get(cx.b())),
            Value::from_bits(cx.get(cx.c())),
        );
        let name = cx.d();
        let fid = vm.lite.loops.func;
        if vm.try_set_index_concat_fast(o, name, k, v, fid) {
            return go(cx, cx.after(1));
        }
        let strict = vm.func(fid as usize).is_strict;
        finish_unit(cx, vm.set_index_concat(o, name, k, v, strict, fid))
    }
);

heavy!(
    /// `DeleteIndexConcat`: `c = delete a[<const d> + b]` (`k != 0`: strict).
    h_delete_index_concat,
    b_delete_index_concat,
    |cx, go, out| {
        let vm = cx.vm();
        let (o, k) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        let fid = vm.lite.loops.func;
        finish(cx, vm.delete_index_concat(o, cx.d(), k, cx.k() != 0, fid))
    }
);

heavy!(
    /// `DeleteIndex`: `c = delete a[b]` (`k != 0`: strict).
    h_delete_index,
    b_delete_index,
    |cx, go, out| {
        let vm = cx.vm();
        let (o, k) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        let strict = cx.k() != 0;
        let r = (|| {
            let ks = vm.to_property_key(k)?;
            vm.require_object_coercible(o)?;
            let r = vm.delete_property(o, &ks)?;
            if strict && r == Value::bool(false) {
                return Err(Thrown::join3("TypeError: Cannot delete property '", &ks, "'"));
            }
            Ok(r)
        })();
        finish(cx, r)
    }
);

heavy!(
    /// `DeleteProp`: `c = delete a.<const d>` (`k != 0`: strict).
    h_delete_prop,
    b_delete_prop,
    |cx, go, out| {
        let vm = cx.vm();
        let o = Value::from_bits(cx.get(cx.a()));
        let strict = cx.k() != 0;
        let fid = vm.lite.loops.func;
        let key: &str = vm.func(fid as usize).string_constants[cx.d() as usize].as_str();
        let r = (|| {
            vm.require_object_coercible(o)?;
            let r = vm.delete_property(o, key)?;
            if strict && r == Value::bool(false) {
                return Err(Thrown::join3("TypeError: Cannot delete property '", key, "'"));
            }
            Ok(r)
        })();
        finish(cx, r)
    }
);

heavy!(
    /// `Pad2Concat`: `c = pad2_concat(a, k != 0)`.
    h_pad2_concat,
    b_pad2_concat,
    |cx, go, out| {
        let vm = cx.vm();
        let v = Value::from_bits(cx.get(cx.a()));
        finish(cx, vm.pad2_concat(v, cx.k() != 0))
    }
);

heavy!(
    /// `Pad2Conditional`: `c = pad2_conditional(a)`.
    h_pad2_cond,
    b_pad2_cond,
    |cx, go, out| {
        let vm = cx.vm();
        let v = Value::from_bits(cx.get(cx.a()));
        finish(cx, vm.pad2_conditional(v))
    }
);

heavy!(
    /// `ForInLive`: `c = forin_live(a, b)`.
    h_for_in_live,
    b_for_in_live,
    |cx, go, out| {
        let vm = cx.vm();
        let (o, k) = (Value::from_bits(cx.get(cx.a())), Value::from_bits(cx.get(cx.b())));
        let live = vm.forin_live(o, k);
        cx.put(cx.c(), Value::bool(live).bits());
        go(cx, cx.after(1))
    }
);

heavy!(
    /// `LenOf`: `c = len_of(a)`.
    h_len_of,
    b_len_of,
    |cx, go, out| {
        let vm = cx.vm();
        let o = Value::from_bits(cx.get(cx.a()));
        let v = if o.is_heap() {
            let idx = o.heap_index();
            match vm.heap.get(idx) {
                HeapObj::Array(items) => super::helpers_numeric::len_value(
                    vm.array_js_len.get(&idx).map_or(items.len(), |&n| n as usize),
                ),
                HeapObj::Str(s) => super::helpers_numeric::len_value(s.units()),
                HeapObj::Cons { len, .. } => super::helpers_numeric::len_value(*len),
                HeapObj::Map { .. } | HeapObj::Set(_) => {
                    super::helpers_numeric::len_value(vm.coll_live_len(idx))
                }
                _ => Value::int(0),
            }
        } else {
            Value::int(0)
        };
        cx.put(cx.c(), v.bits());
        go(cx, cx.after(1))
    }
);

heavy!(
    /// `MakeFunc`: `c = Func(d)`.
    h_make_func,
    b_make_func,
    |cx, go, out| {
        let vm = cx.vm();
        let v = Value::heap(vm.heap.alloc(HeapObj::Func(cx.d())));
        let top = vm.frames.len() - 1;
        if let Some(sc) = vm.ensure_frame_eval_scope(top) {
            vm.heap.clear_leaf(v.heap_index());
            vm.closure_eval_scope.insert(&mut vm.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_EVAL_SCOPE, v.heap_index(), sc);
        }
        vm.realm_tag_new(v.heap_index());
        cx.put(cx.c(), v.bits());
        after_alloc(cx, cx.after(1))
    }
);

heavy!(
    /// `TypeOfSame`: `c = (typeof a == typeof b) != (k != 0)`.
    h_typeof_same,
    b_typeof_same,
    |cx, go, out| {
        let vm = cx.vm();
        let same = vm.type_code(Value::from_bits(cx.get(cx.a())))
            == vm.type_code(Value::from_bits(cx.get(cx.b())));
        cx.put(cx.c(), Value::bool(same != (cx.k() != 0)).bits());
        go(cx, cx.after(1))
    }
);

heavy!(
    /// `TypeOfIs`: `c = (typeof a == code) != neg` (`k` packs `code | neg << 8`).
    h_typeof_is,
    b_typeof_is,
    |cx, go, out| {
        let k = cx.k();
        let m = (cx.vm().type_code(Value::from_bits(cx.get(cx.a()))) == k as u8) != ((k >> 8) != 0);
        cx.put(cx.c(), Value::bool(m).bits());
        go(cx, cx.after(1))
    }
);

heavy!(
    /// `ArrayCtor`: intrinsic `new Array(n)` / `Array(a, b, ...)` in the root
    /// realm. Non-intrinsic callee, non-int single-arg length, or other realm
    /// leaves to dispatch.
    h_array_ctor,
    b_array_ctor,
    |cx, go, out| {
        let vm = cx.vm();
        if !vm.realm_global_objs.is_empty() {
            return out(cx);
        }
        let k = cx.k();
        let has_callee = (k & 1) != 0;
        if has_callee {
            let live = Value::from_bits(cx.get(cx.b()));
            if !vm.bare_builtin_is_intrinsic(vm.array_ctor, live) {
                return out(cx);
            }
        }
        let (arg_base, argc) = (cx.a(), cx.d());
        let arr = if argc == 1 {
            let arg0 = Value::from_bits(cx.get(arg_base));
            if arg0.is_int() {
                let n = arg0.as_int();
                if n < 0 || n as usize > super::MAX_DENSE_ARRAY_LEN {
                    return out(cx);
                }
                let mut v = vm.heap.take_arr_buf(n as usize);
                v.resize(n as usize, Value::HOLE);
                v
            } else if arg0.is_double() {
                return out(cx);
            } else {
                let mut v = vm.heap.take_arr_buf(1);
                v.push(arg0);
                v
            }
        } else {
            let mut v = vm.heap.take_arr_buf(argc as usize);
            for i in 0..argc {
                v.push(Value::from_bits(cx.get(arg_base + i)));
            }
            v
        };
        let v = Value::heap(vm.heap.alloc(HeapObj::Array(arr)));
        cx.put(cx.c(), v.bits());
        after_alloc(cx, cx.after(1))
    }
);

/// The position of instruction `ip` of function `func_id`: its handler and
/// operands. An instruction with no handler, or in a shape its handler does
/// not take (two operands in one register where the handler reads after it
/// writes, a global slot past the `nglobals` there are), leaves.
fn decode(
    f: &FuncProto,
    code: &[Instr],
    ip: usize,
    func_id: u32,
    global_ok: &dyn Fn(u32) -> bool,
    proto_site: &dyn Fn(usize) -> bool,
    acc_site: &dyn Fn(usize) -> bool,
    jump_targets: &[bool],
) -> Op {
    let op = |h: Handler, a: u16, b: u16, c: u16, d: u32, k: u64| Op {
        h,
        a: a as u32,
        b: b as u32,
        c: c as u32,
        d,
        k,
    };
    // A jump's target as the byte offset from this position.
    let at = |target: u32| ((target as i64 - ip as i64) * std::mem::size_of::<Op>() as i64) as i32 as u32;
    let lit = |v: i32| INT | v as u32 as u64;
    let leave = op(h_out, 0, 0, 0, 0, 0);
    let fits = |target: u32| (target as usize) < code.len() && code.len() < (i32::MAX as usize) / 64;
    let global = |idx: u32| global_ok(idx);
    let private = |name: u32| f.string_constants.get(name as usize).is_none_or(|n| is_private_key(n));
    let named = |name: u32, text: &str| f.string_constants.get(name as usize).is_some_and(|n| n == text);
    match code[ip] {
        Instr::LoadInt { dst, val } => op(h_load, 0, 0, dst, 0, lit(val)),
        Instr::LoadBool { dst, val } => op(h_load, 0, 0, dst, 0, Value::bool(val).bits()),
        Instr::LoadNull { dst } => op(h_load, 0, 0, dst, 0, Value::NULL.bits()),
        Instr::LoadUndefined { dst } => op(h_load, 0, 0, dst, 0, Value::UNDEFINED.bits()),
        Instr::LoadConst { dst, idx } => match f.constants.get(idx as usize) {
            Some(c) if c.is_number() => op(h_load, 0, 0, dst, 0, c.bits()),
            Some(_) => op(h_load_const, 0, 0, dst, 0, idx as u64),
            None => leave,
        },
        Instr::FuseConstEqJump { ldst, idx, a, dst, when, target }
            if a != ldst && (idx as usize) < f.constants.len() && fits(target) =>
        {
            op(h_const_eq_jump, a, ldst, dst, at(target), idx as u64 | (when as u64) << 32)
        }
        Instr::Move { dst, src } => op(h_move, src, 0, dst, 0, 0),
        Instr::FuseMove2 { dst, src, dst2, src2 } => op(h_move2, src, src2, dst, dst2 as u32, 0),
        Instr::Add { dst, a, b } => op(h_add, a, b, dst, 0, 0),
        Instr::Sub { dst, a, b } => op(h_sub, a, b, dst, 0, 0),
        Instr::Mul { dst, a, b } => {
            #[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
            if let Some(&Instr::FuseLoadIntBitwise { ldst, val: 0, dst: out, a: x, b: y, op: BitwiseOp::Or }) = code.get(ip + 1) {
                if x == dst && y == ldst && dst != ldst && !jump_targets[ip + 1] {
                    return op(h_mul_trunc, a, b, dst, ldst as u32, out as u64);
                }
            }
            op(h_mul, a, b, dst, 0, 0)
        }
        Instr::Div { dst, a, b } => op(h_div, a, b, dst, 0, 0),
        Instr::Mod { dst, a, b } => op(h_mod, a, b, dst, 0, 0),
        Instr::Neg { dst, a } => op(h_neg, a, 0, dst, 0, 0),
        Instr::Not { dst, a } => op(h_not, a, 0, dst, 0, 0),
        Instr::AddInt { dst, a, imm, upd } => op(h_add_int, a, 0, dst, 0, add_lit_operand(imm, upd)),
        Instr::FuseAddIntMove { dst, a, imm, upd, mdst, msrc } => {
            op(h_add_int_move, a, msrc, dst, mdst as u32, add_lit_operand(imm, upd))
        }
        Instr::FuseAddLoadInt { ldst, val, dst, a } if a != ldst => op(h_add_load_int, a, ldst, dst, 0, lit(val)),
        Instr::Bitwise { dst, a, b, op: bop } => {
            op(bitwise_handler(bop, [h_and, h_or, h_xor, h_shl, h_shr, h_ushr]), a, b, dst, 0, 0)
        }
        Instr::FuseLoadIntBitwise { ldst, val, dst, a, b, op: bop } if b == ldst && a != ldst => {
            #[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
            if let Some(&next) = code.get(ip + 2).filter(|_| !jump_targets[ip + 2]) {
                match (bop, next) {
                    (BitwiseOp::And, Instr::Add { dst: sum, a: lhs, b: rhs })
                        if rhs == dst && lhs != dst && lhs != ldst =>
                    {
                        let h: Handler = if matches!(code.get(ip + 3),
                            Some(&Instr::FuseLoadIntBitwise { ldst: tmp, val: 0, a: x, b: y, op: BitwiseOp::Or, .. })
                                if x == sum && tmp == dst && y == tmp && x != tmp && !jump_targets[ip + 3])
                        {
                            h_mask_add::<1>
                        } else {
                            h_mask_add::<0>
                        };
                        return op(h, a, ldst, dst, lhs as u32, lit(val));
                    }
                    (BitwiseOp::And, Instr::FuseIntEqJump { ldst: tmp, a: x, target, .. }
                        | Instr::FuseIntNeJump { ldst: tmp, a: x, target, .. })
                        if x == dst && x != tmp && fits(target) && target as usize > ip + 4 =>
                    {
                        let h: Handler = if matches!(next, Instr::FuseIntEqJump { .. }) {
                            h_mask_branch::<1>
                        } else {
                            h_mask_branch::<0>
                        };
                        return op(h, a, ldst, dst, 0, lit(val));
                    }
                    (BitwiseOp::Ushr, Instr::Bitwise { dst: out, a: x, b: y, op: BitwiseOp::Xor })
                        if val & 31 != 0 && dst != a && x == a && y == dst =>
                    {
                        return op(h_shift_xor, a, ldst, dst, out as u32, lit(val));
                    }
                    _ => {}
                }
            }
            let h = bitwise_handler(bop, [h_li_and, h_li_or, h_li_xor, h_li_shl, h_li_shr, h_li_ushr]);
            op(h, a, ldst, dst, 0, lit(val))
        }
        Instr::FuseLoadIntBitwise { ldst, val, dst, a, b, op: bop }
            if a == ldst && b != ldst && matches!(bop, BitwiseOp::And | BitwiseOp::Or | BitwiseOp::Xor) =>
        {
            let h = bitwise_handler(bop, [h_li_and, h_li_or, h_li_xor, h_li_shl, h_li_shr, h_li_ushr]);
            op(h, b, ldst, dst, 0, lit(val))
        }
        Instr::Eq { dst, a, b } => op(h_eq, a, b, dst, 0, 0),
        Instr::Ne { dst, a, b } => op(h_eq, a, b, dst, 0, 1),
        Instr::Lt { dst, a, b } => op(h_lt, a, b, dst, 0, 0),
        Instr::Le { dst, a, b } => op(h_le, a, b, dst, 0, 0),
        Instr::Gt { dst, a, b } => op(h_gt, a, b, dst, 0, 0),
        Instr::Ge { dst, a, b } => op(h_ge, a, b, dst, 0, 0),
        Instr::JumpIfNotLt { a, b, target } if fits(target) && target as usize > ip => {
            op(h_jump_not_lt, a, b, 0, at(target), 0)
        }
        Instr::JumpIfNotLe { a, b, target } if fits(target) && target as usize > ip => {
            op(h_jump_not_le, a, b, 0, at(target), 0)
        }
        Instr::FuseIntCmpJump { ldst, val, a, le, target } if a != ldst && fits(target) && target as usize > ip => {
            op(if le { h_int_le_jump } else { h_int_lt_jump }, a, ldst, 0, at(target), lit(val))
        }
        Instr::FuseIntEqJump { ldst, val, a, dst, target } if a != ldst && fits(target) => {
            op(h_int_eq_jump, a, ldst, dst, at(target), lit(val))
        }
        Instr::FuseIntNeJump { ldst, val, a, dst, target } if a != ldst && fits(target) => {
            op(h_int_ne_jump, a, ldst, dst, at(target), lit(val))
        }
        Instr::FuseEqJump { dst, a, b, ne, when, target } if fits(target) => {
            op(h_eq_jump, a, b, dst, at(target), ne as u64 | (when as u64) << 1)
        }
        Instr::FuseNotJump { dst, a, when, target } if fits(target) && target as usize > ip => {
            op(h_not_jump, a, 0, dst, at(target), when as u64)
        }
        Instr::JumpIfFalse { cond, target } if fits(target) => {
            op(if target as usize > ip { h_jump_if } else { h_jump_if_back }, cond, 0, 0, at(target), 0)
        }
        Instr::JumpIfTrue { cond, target } if fits(target) => {
            op(if target as usize > ip { h_jump_if } else { h_jump_if_back }, cond, 0, 0, at(target), 1)
        }
        Instr::Jump { target } if fits(target) => {
            op(if target as usize > ip { h_jump } else { h_jump_back }, 0, 0, 0, at(target), 0)
        }
        Instr::FuseAddIntJump { dst, a, imm, upd, target } if fits(target) => {
            op(h_add_int_jump, a, 0, dst, at(target), add_lit_operand(imm, upd))
        }
        Instr::LoadGlobal { dst, idx } | Instr::LoadGlobalOrUndefined { dst, idx } if global(idx) => {
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            if let Some(&Instr::GetIndex { obj, key, dst: value }) = code.get(ip + 1) {
                if obj == dst && key != dst && !jump_targets[ip + 1] {
                    return op(h_global_index::<0>, key, value, dst, idx, 0);
                }
            }
            if let Some(&Instr::GetPropDv { obj, dst: prop, slot, .. }) = code.get(ip + 1) {
                if obj == dst && !jump_targets[ip + 1] {
                    return op(h_global_get_dv, prop, 0, dst, idx, slot as u64);
                }
            }
            op(h_load_global, 0, 0, dst, idx, 0)
        }
        Instr::StoreGlobal { idx, src } | Instr::StoreGlobalStrict { idx, src } | Instr::StoreGlobalResolved { idx, src }
            if global(idx) =>
        {
            op(h_store_global, src, 0, 0, idx, 0)
        }
        Instr::FuseLoadGlobal2 { dst, idx, dst2, idx2 } if global(idx) && global(idx2) => {
            if let Some(&Instr::JumpIfNotLt { a, b, target }) = code.get(ip + 2) {
                if a == dst && b == dst2 && dst != dst2 && !jump_targets[ip + 2]
                    && fits(target) && target as usize > ip + 2
                {
                    let k = idx2 as u64 | (((target as usize - ip) as u64) << 32);
                    return op(h_globals_lt_jump, dst2, 0, dst, idx, k);
                }
            }
            #[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
            if idx == idx2 && dst != dst2 && ip + 5 < code.len() {
                if let (
                    Instr::FuseLoadIntBitwise { ldst, val, dst: mid, a, b, op: shift },
                    Instr::Bitwise { dst: out, a: left, b: right, op: BitwiseOp::Xor },
                    Instr::StoreGlobal { idx: to, src } | Instr::StoreGlobalStrict { idx: to, src }
                        | Instr::StoreGlobalResolved { idx: to, src },
                ) = (code[ip + 2], code[ip + 4], code[ip + 5]) {
                    if a == dst2 && b == ldst && ldst != dst2 && ldst != dst && mid != dst
                        && left == dst && right == mid && out == dst && to == idx && src == out
                        && !jump_targets[ip + 2..=ip + 5].contains(&true)
                        && (shift == BitwiseOp::Shl || (shift == BitwiseOp::Ushr && val & 31 != 0))
                    {
                        let h: Handler = if shift == BitwiseOp::Shl { h_global_shift_xor::<0> } else { h_global_shift_xor::<1> };
                        return op(h, dst2, 0, dst, idx, idx2 as u64);
                    }
                }
            }
            #[cfg(all(feature = "jit", target_arch = "x86_64"))]
            if let Some(&Instr::GetIndex { obj, key, dst: value }) = code.get(ip + 2) {
                if obj == dst && key == dst2 && dst != dst2 && !jump_targets[ip + 2] {
                    return op(h_global_index::<1>, key, value, dst, idx, idx2 as u64);
                }
            }
            op(h_load_global2, dst2, 0, dst, idx, idx2 as u64)
        }
        Instr::FuseGlobalCmpJump { gdst, idx, a, le, target }
            if global(idx) && a != gdst && fits(target) && target as usize > ip =>
        {
            op(if le { h_global_le_jump } else { h_global_lt_jump }, a, 0, gdst, at(target), idx as u64)
        }
        Instr::FuseLoadGlobalAddInt { gdst, idx, dst, a, imm, upd } if global(idx) => {
            op(h_load_global_add_int, a, gdst, dst, idx, add_lit_operand(imm.into(), upd))
        }
        Instr::FuseGlobalIntCmpJump { gdst, idx, ldst, val, target }
            if global(idx as u32) && gdst != ldst && fits(target) && target as usize > ip =>
        {
            op(h_global_int_lt_jump, gdst, ldst, idx, at(target), lit(val))
        }
        Instr::FuseGlobalIncJump { reg, idx, imm, target, .. } if global(idx) && idx <= u16::MAX as u32 && fits(target) => {
            op(h_global_inc_jump, idx as u16, 0, reg, at(target), imm as i32 as u32 as u64)
        }
        Instr::FuseGlobalInc { reg, idx, imm, .. } if global(idx) && idx <= u16::MAX as u32 => {
            op(h_global_inc, idx as u16, 0, reg, 0, imm as i32 as u32 as u64)
        }
        Instr::FuseIntBitwiseStoreGlobal { ldst, val, dst, a, op: bop, idx } if global(idx) && a != ldst => {
            let h = bitwise_handler(bop, [h_st_and, h_st_or, h_st_xor, h_st_shl, h_st_shr, h_st_ushr]);
            op(h, a, ldst, dst, idx, lit(val as i32))
        }
        Instr::FuseGlobalIntBitwise { gdst, idx, ldst, val, dst, op: bop } if global(idx) && gdst != ldst => {
            let h = bitwise_handler(bop, [h_gl_and, h_gl_or, h_gl_xor, h_gl_shl, h_gl_shr, h_gl_ushr]);
            op(h, gdst, ldst, dst, idx, lit(val as i32))
        }
        Instr::GetIndex { dst, obj, key } => op(h_get_index, obj, key, dst, 0, 0),
        Instr::SetIndex { obj, key, val } => op(h_set_index, obj, key, val, 0, 0),
        // A loop whose `in` probes the arm collapses (`try_in_probe_reduce`)
        // is the arm's: entered here, the runner would run it in full.
        Instr::HasProp { dst, key, obj, brand: false } if !super::enum_stream::in_probe_hook(f, ip) => {
            op(h_has_prop, key, obj, dst, 0, 0)
        }
        Instr::ToPropKey { dst, obj, src } => op(h_to_prop_key, src, obj, dst, 0, 0),
        Instr::BitNot { dst, a } => op(h_bit_not, a, 0, dst, 0, 0),
        Instr::InstanceOfDyn { dst, val, ctor } => op(h_instance_of, val, ctor, dst, 0, 0),
        // A keys-length loop the arm collapses (`try_object_keys_len_reduce`)
        // is the arm's, as `HasProp`'s probes are.
        Instr::ObjectKeys { dst, obj, callee, this_v } if !super::enum_stream::object_keys_len_hook(f, ip) => {
            op(h_object_keys, obj, callee, dst, this_v as u32, 0)
        }
        Instr::IsArray { dst, a, callee, this_v } => op(h_is_array, a, callee, dst, this_v as u32, 0),
        Instr::New { dst, callee, arg_base, argc } => op(h_new, callee, arg_base, dst, argc as u32, 0),
        Instr::GetProp { dst, obj, name } if named(name, "length") => op(h_get_length, obj, 0, dst, func_id, 0),
        // A private name's read or write is the dispatch arm's (brand
        // checks): it fills no way of the cache these two ask.
        Instr::GetProp { dst, obj, name } if !private(name) => {
            // A site that has read through its prototype chain starts at
            // `h_get_prop_proto`; an accessor site starts at `h_get_prop_heavy`.
            let h: Handler = if proto_site(ip) {
                h_get_prop_proto
            } else if acc_site(ip) {
                h_get_prop_heavy
            } else {
                h_get_prop
            };
            #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
            {
                Op {
                    h,
                    a: obj as u32,
                    b: name,
                    c: dst as u32,
                    d: func_id,
                    k: 0,
                }
            }
            #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
            {
                let key = f.string_constants[name as usize].as_bytes();
                let mega = false;
                if key.len() <= 8 && mega {
                    op(h, obj, GETPROP_WORDS | key.len() as u16, dst, func_id, super::ic::key_words(key).0)
                } else {
                    op(h, obj, 0, dst, func_id, name as u64)
                }
            }
        }
        Instr::GetProp { dst, obj, name } if private(name) => {
            op(h_get_prop_private, obj, 0, dst, func_id, name as u64)
        }
        Instr::SetProp { obj, val, name, strict } if !private(name) => {
            op(h_set_prop, obj, val, strict as u16, func_id, name as u64)
        }
        Instr::SetProp { obj, val, name, .. } if private(name) => {
            op(h_set_prop_private, obj, val, 0, func_id, name as u64)
        }
        Instr::SetPrivate { obj, val, name } => {
            op(h_set_private, obj, val, 0, func_id, name as u64)
        }
        Instr::GetPropDv { dst, obj, slot, .. } => op(h_get_prop_dv, obj, 0, dst, func_id, slot as u64),
        Instr::CallMethodDv {
            dst,
            obj,
            arg_base,
            argc,
            slot,
            ..
        } => op(h_call_dv, obj, arg_base, dst, argc as u32, slot as u64),
        Instr::CallWithThisDv {
            dst,
            callee,
            this_v,
            arg_base,
            argc,
            name,
        } => {
            // Give each numeric getter its own read width and dispatch site.
            // The name is a hint only: the handler checks the captured native.
            let dynamic: Handler = h_call_this_dv::<{ usize::MAX }>;
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            let handler = {
                const GETTERS: [Handler; 8] = [
                    h_call_this_dv::<0>, h_call_this_dv::<1>, h_call_this_dv::<2>, h_call_this_dv::<3>,
                    h_call_this_dv::<4>, h_call_this_dv::<5>, h_call_this_dv::<6>, h_call_this_dv::<7>,
                ];
                f.string_constants
                    .get(name as usize)
                    .and_then(|s| crate::vm::typedarray::dataview_proto_slot(s))
                    .and_then(|slot| GETTERS.get(slot).copied())
                    .unwrap_or(dynamic)
            };
            #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
            let handler = {
                let _ = name;
                dynamic
            };
            op(handler, callee, this_v, dst, arg_base as u32, argc as u64)
        }
        Instr::MathOp {
            dst,
            op: mop,
            callee,
            this_v,
            arg_base,
            argc,
        } => {
            use crate::bytecode::MathFn as M;
            if callee != crate::bytecode::NO_REG {
                match (mop, argc) {
                    (M::Imul, 2) => {
                        let h: Handler = if matches!(code.get(ip + 1),
                            Some(&Instr::FuseLoadIntBitwise { ldst, val: 0, a, b, op: BitwiseOp::Or, .. })
                                if a == dst && b == ldst && a != b && !jump_targets[ip + 1])
                        {
                            h_math_imul::<1>
                        } else {
                            h_math_imul::<0>
                        };
                        op(h, arg_base, callee, dst, this_v as u32, mop as u64)
                    }
                    (M::Floor | M::Trunc | M::Ceil | M::Abs, 1) => {
                        op(h_math_unary, arg_base, callee, dst, this_v as u32, mop as u64)
                    }
                    _ => op(h_math, 0, 0, 0, 0, 0),
                }
            } else {
                op(h_math, 0, 0, 0, 0, 0)
            }
        }
        Instr::StaticFn { .. } => op(h_static_fn, 0, 0, 0, 0, 0),
        Instr::RegExpMethod { dst, .. } => op(h_regexp_method, 0, 0, dst, 0, 0),
        Instr::NewRegExp { dst, pattern, flags, is_construct } => {
            op(h_new_regexp, pattern, flags, dst, func_id, is_construct as u64)
        }
        Instr::RegExpLitProbe { dst, pattern, flags } => {
            op(h_regexp_lit_probe, 0, 0, dst, func_id, pattern as u64 | (flags as u64) << 32)
        }
        Instr::RegExpLitTest { dst, arg, pattern, flags } => {
            op(h_regexp_lit_test, arg, 0, dst, func_id, pattern as u64 | (flags as u64) << 32)
        }
        Instr::IterPrime { dst, iter } => op(h_iter_prime, iter, 0, dst, 0, 0),
        Instr::IterToArray { dst, src, count } => op(h_iter_to_array, src, 0, dst, count, 0),
        Instr::IterCloseFinally { iter, kind_reg } => op(h_iter_close_finally, iter, kind_reg, 0, 0, 0),
        Instr::ArrayAppend { arr, val, spread } => op(h_array_append, arr, val, 0, spread as u32, 0),
        Instr::ObjectSpread { target, src } => op(h_object_spread, target, src, 0, 0, 0),
        Instr::InitDataProp { obj, name, val } => op(h_init_data_prop, obj, val, 0, func_id, name as u64),
        Instr::TypeOf { dst, a } => op(h_typeof, a, 0, dst, 0, 0),
        Instr::LoadClassValue { dst, class_id } => op(h_load_class_value, 0, 0, dst, class_id, 0),
        Instr::ForInKeys { dst, obj } => op(h_for_in_keys, obj, 0, dst, func_id, 0),
        Instr::CallWithThisSpread {
            dst,
            callee,
            this_v,
            args,
        } => op(h_call_this_spread, callee, this_v, dst, args as u32, 0),
        Instr::ObjectRest {
            dst,
            src,
            exclude_start,
            exclude_count,
        } => op(
            h_object_rest,
            src,
            0,
            dst,
            func_id,
            (exclude_start as u64) | ((exclude_count as u64) << 32),
        ),
        Instr::CallMethodComputed {
            dst,
            obj,
            key,
            arg_base,
            argc,
        } => op(h_call_method_computed, obj, key, dst, arg_base as u32, argc as u64),
        Instr::GlobalFn { dst, .. } => op(h_global_fn, 0, 0, dst, 0, 0),
        Instr::ArrayFrom { dst, .. } => op(h_array_from, 0, 0, dst, 0, 0),
        Instr::JumpFinally { target, floor } if (target as usize) < code.len() => {
            op(h_jump_finally, 0, 0, 0, target, floor as u64)
        }
        Instr::ThisCheck { src } => op(h_this_check, src, 0, 0, 0, 0),
        Instr::FuseIntSwitch { .. } | Instr::FuseStrSwitch { .. } => op(h_switch, 0, 0, 0, func_id, 0),
        // A private method's call is the dispatch arm's (its brand check).
        Instr::CallMethod {
            dst,
            obj,
            name,
            arg_base,
            argc,
        } if !private(name) => {
            if argc == 1 && named(name, "charCodeAt") {
                return op(
                    h_char_code_at::<0>,
                    obj,
                    arg_base,
                    dst,
                    func_id,
                    METHOD_CHAR_CODE_AT | (1u64 << 16),
                );
            }
            if argc == 0 && named(name, "toLowerCase") {
                return op(h_str_to_lower, obj, arg_base, dst, func_id, 0);
            }
            if argc == 0 && named(name, "toUpperCase") {
                return op(h_str_to_upper, obj, arg_base, dst, func_id, 0);
            }
            let which = match argc {
                1 if named(name, "push") => METHOD_PUSH,
                0 if named(name, "pop") => METHOD_POP,
                _ if named(name, "call") => METHOD_CALL,
                _ => 0,
            };
            op(h_call_method, obj, arg_base, dst, func_id, which | (argc as u64) << 16)
        }
        Instr::Call {
            dst,
            callee,
            arg_base,
            argc,
        } => op(h_call, callee, arg_base, dst, func_id, argc as u64),
        Instr::CallWithThis {
            dst,
            callee,
            this_v,
            arg_base,
            argc,
            name,
        } => {
            let handler: Handler = if argc == 1 && named(name, "charCodeAt") {
                h_char_code_at::<1>
            } else {
                h_call_this
            };
            op(handler, callee, this_v, dst, arg_base as u32, argc as u64 | (name as u64) << 32)
        }
        Instr::FuseAddReturn { dst, a, b, src } => op(h_add_return, a, b, dst, src as u32, 0),
        Instr::Return { src } => op(h_return, src, 0, 0, 0, 0),
        Instr::ReturnUndefined => op(h_return_undefined, 0, 0, 0, 0, 0),
        Instr::UpvalGet { dst, idx } => op(h_upval_get, 0, 0, dst, idx as u32, 0),
        Instr::FuseUpvalGetMove { dst, idx, mdst, msrc } => op(h_upval_get_move, msrc, mdst, dst, idx as u32, 0),
        Instr::UpvalSet { idx, src } => op(h_upval_set, src, 0, 0, idx as u32, 0),
        Instr::CellGet { dst, cell } => op(h_cell_get, cell, 0, dst, 0, 0),
        Instr::CellSet { cell, src } => op(h_cell_set, cell, src, 0, 0, 0),
        Instr::IterNext {
            value_dst,
            done_dst,
            iter,
            idx,
            ..
        } => op(h_iter_next, iter, idx, value_dst, done_dst as u32, 0),
        Instr::NewArray { dst, arg_base, argc } => op(h_new_array, arg_base, 0, dst, argc as u32, 0),
        Instr::NewObject { dst, hint } => op(h_new_object, 0, 0, dst, 0, hint as u64),
        // The arm's checks of the plan, once: a plan they refuse is the
        // arm's to refuse. The plan's address goes in `k`.
        Instr::FinalizeObject {
            dst,
            plan,
            val_base,
            count,
        } => match f.static_key_plans.get(plan as usize) {
            Some(p)
                if p.runtime_valid()
                    && !p.is_empty()
                    && p.len() <= crate::bytecode::FINALIZE_STAGE_SLOTS
                    && p.len() == count as usize
                    && val_base as usize + count as usize <= u16::MAX as usize =>
            {
                Op {
                    h: h_finalize_object,
                    a: val_base as u32,
                    b: count as u32 | (plan as u32) << 16,
                    c: dst as u32,
                    d: func_id,
                    k: p as *const crate::bytecode::StaticKeyPlan as u64,
                }
            }
            _ => leave,
        },
        Instr::MakeClosure { dst, func_id: f } => op(h_make_closure, 0, 0, dst, f, 0),
        Instr::MakeArrow {
            dst,
            func_id: f,
            this_reg,
        } => op(h_make_closure, this_reg, 0, dst, f, 1),
        Instr::MakeCell { reg } => op(h_make_cell, 0, 0, reg, 0, 0),
        Instr::MakeCellTdz { reg } => op(h_make_cell, 0, 0, reg, 0, 1),
        Instr::PushHandler { .. } | Instr::PushFinally { .. } => op(h_push_handler, 0, 0, 0, 0, 0),
        Instr::PopHandler | Instr::PopFinally => op(h_pop_handler, 0, 0, 0, at(ip as u32 + 1), 0),
        Instr::FusePopHandlerJump { target } if fits(target) && target as usize > ip => {
            op(h_pop_handler, 0, 0, 0, at(target), 0)
        }
        Instr::EndFinally { kind_reg, val_reg } => op(h_end_finally, kind_reg, val_reg, 0, 0, 0),
        Instr::FuseTypeOfJump { dst, a, code: c, neg, when, target } if fits(target) && target as usize > ip => {
            op(h_typeof_jump, a, 0, dst, at(target), c as u64 | (neg as u64) << 8 | (when as u64) << 9)
        }
        Instr::FuseNullJump { ldst, a, dst, ne, when, target } if fits(target) && target as usize > ip => {
            op(h_null_jump, a, ldst, dst, at(target), ne as u64 | (when as u64) << 1)
        }
        Instr::LooseEq { dst, a, b } => op(h_loose_eq, a, b, dst, 0, 0),
        Instr::LooseNe { dst, a, b } => op(h_loose_eq, a, b, dst, 0, 1),
        Instr::StrConcat { dst, a, b } => op(h_add_any, a, b, dst, 0, 0),
        Instr::StrConcatChain { dst, a, b } => op(h_str_chain, a, b, dst, 0, 0),
        Instr::StrAppendInPlace { dst, a, b } => op(h_str_append, a, b, dst, 0, 0),
        Instr::ToStr { dst, a } => op(h_to_str, a, 0, dst, 0, 0),
        Instr::StrAppendIndex { dst, a, obj, key, scratch } => op(h_str_append_index, a, obj, dst, key as u32, scratch as u64),
        Instr::GetIterator { dst, src } => op(h_get_iterator, src, 0, dst, 0, 0),
        Instr::SuperBase { dst, home_class_id } => op(h_super_base, f.super_static as u16, 0, dst, home_class_id, 0),
        Instr::SuperGet { dst, home_class_id, name } => {
            if ip + 1 < code.len() && !jump_targets[ip + 1] {
                if let Instr::CallWithThis {
                    dst: cdst,
                    callee,
                    this_v,
                    arg_base,
                    argc,
                    ..
                } = code[ip + 1]
                {
                    if callee == dst
                        && dst != this_v
                        && !(dst >= arg_base && dst < arg_base.saturating_add(argc))
                    {
                        return op(
                            h_super_call,
                            this_v,
                            arg_base,
                            cdst,
                            func_id,
                            dst as u64 | (argc as u64) << 16,
                        );
                    }
                }
            }
            op(h_super_get, f.super_static as u16, 0, dst, func_id, home_class_id as u64 | (name as u64) << 32)
        }
        Instr::SuperSet { home_class_id, name, val, .. } => {
            op(h_super_set, 0, val, f.super_static as u16, func_id, home_class_id as u64 | (name as u64) << 32)
        }
        Instr::ToConcatKey { dst, src } => op(h_to_concat_key, src, 0, dst, 0, 0),
        Instr::GetIndexConcat { dst, obj, name, key } => op(h_get_index_concat, obj, key, dst, name, 0),
        Instr::SetIndexConcat { obj, name, key, val } => op(h_set_index_concat, obj, key, val, name, 0),
        Instr::DeleteIndexConcat { dst, obj, name, key, strict } => {
            op(h_delete_index_concat, obj, key, dst, name, strict as u64)
        }
        Instr::DeleteIndex { dst, obj, key, strict } => op(h_delete_index, obj, key, dst, 0, strict as u64),
        Instr::DeleteProp { dst, obj, name, strict } if !private(name) => {
            op(h_delete_prop, obj, 0, dst, name, strict as u64)
        }
        Instr::TailCall { callee, arg_base, argc } => op(h_tail_call, callee, arg_base, 0, func_id, argc as u64),
        Instr::Pad2Concat { dst, src, zero } => op(h_pad2_concat, src, 0, dst, 0, zero as u64),
        Instr::Pad2Conditional { dst, src } => op(h_pad2_cond, src, 0, dst, 0, 0),
        Instr::ForInLive { dst, obj, key } => op(h_for_in_live, obj, key, dst, 0, 0),
        Instr::LenOf { dst, obj } => op(h_len_of, obj, 0, dst, 0, 0),
        Instr::MakeFunc { dst, func_id: fid } => op(h_make_func, 0, 0, dst, fid, 0),
        Instr::TypeOfSame { dst, a, b, neg } => op(h_typeof_same, a, b, dst, 0, neg as u64),
        Instr::TypeOfIs { dst, a, code: c, neg } => op(h_typeof_is, a, 0, dst, 0, c as u64 | (neg as u64) << 8),
        Instr::ArrayCtor {
            dst,
            callee,
            arg_base,
            argc,
            ..
        } => op(
            h_array_ctor,
            arg_base,
            callee.unwrap_or(0),
            dst,
            argc as u32,
            callee.is_some() as u64,
        ),
        _ => leave,
    }
}

/// A function's positions, built at the first back-edge that asks.
struct LoopFn {
    /// The dispatched code these were built from (a function's body can be
    /// replaced: `engine::lazy_install`).
    code: usize,
    /// `Vm::global_route_epoch` when `ops` was decoded; any global op touching
    /// a shadowed slot at this epoch decoded to `h_out`.
    route_epoch: u32,
    ops: Box<[Op]>,
    /// Per position: the strikes of the entries at it (a loop's head),
    /// `MAX_STRIKES` of which leave that loop to the dispatch loop.
    strikes: Box<[u8]>,
    /// The function's loop heads (the distinct targets of its backward
    /// jumps, sorted), and how many of them the runner has given back:
    /// when that is all of them the function's back-edges stop asking
    /// (`ST_DEAD`). `open`: a loop was given back at a head not among
    /// them, so the count proves nothing.
    heads: Box<[u32]>,
    gone: u32,
    open: bool,
}

/// A callee `Vm::loop_resolve` resolved: its identity and heap version, and
/// its function, closure and frame description.
#[derive(Clone, Copy)]
struct RunCall {
    bits: u64,
    ver: u32,
    fid: u32,
    closure: u32,
    desc: u32,
}

impl RunCall {
    const EMPTY: RunCall = RunCall {
        bits: u64::MAX,
        ver: 0,
        fid: 0,
        closure: 0,
        desc: 0,
    };
}

/// `LoopTier::calls`' slots.
const RUN_CALL_SLOTS: usize = 256;

/// Shape-keyed method-call cache entry in `LoopTier::methods`: supports
/// 1-way through 8-way polymorphic call sites with one mirror-guarded probe.
#[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
#[derive(Clone, Copy)]
struct RunMethod {
    site_fid: u32,
    site_ip: u32,
    shape: u32,
    slot: u32,
    callee: u64,
    ver: u32,
    class_ver: u32,
    epoch: u32,
    fid: u32,
    closure: u32,
    desc: u32,
}

#[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
impl RunMethod {
    const EMPTY: RunMethod = RunMethod {
        site_fid: u32::MAX,
        site_ip: u32::MAX,
        shape: 0,
        slot: 0,
        callee: 0,
        ver: 0,
        class_ver: 0,
        epoch: 0,
        fid: 0,
        closure: 0,
        desc: 0,
    };
}

#[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
const RUN_METHOD_SLOTS: usize = 512;

#[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
#[inline(always)]
fn run_method_slot(func_id: u32, ip: usize, shape: u32, fid_mir: u32) -> usize {
    ((func_id.wrapping_mul(0x9E37_79B1) ^ ip as u32) ^ (shape ^ fid_mir).wrapping_mul(0x85EB_CA6B)) as usize
        & (RUN_METHOD_SLOTS - 1)
}

/// Back-edges a function's loops take in the dispatch loop before the
/// runner is asked. Building a function's positions costs about what a few
/// hundred handled instructions save, and most loops of a large program
/// never run that long: at 32 the two shorter bundles paid one to two
/// percent for positions they barely used.
const WARM_BACK_EDGES: u16 = 256;
/// The strikes at one loop's head after which that loop stays in the
/// dispatch loop. An entry is a round trip of a few hundred instructions,
/// which the handlers of an iteration or two do not save: an entry that
/// left before a back-edge (an instruction with no handler on every
/// iteration's path) is two strikes, one that took a single back-edge (a
/// loop that runs twice and returns) is one, and one that took eight or
/// more takes a strike off. An entry that left in a frame the handlers
/// pushed is dearer (the dispatch loop takes over a callee, and returns
/// through frames it did not enter) and its iterations, being calls, saved
/// less: under eight back-edges it is a strike, and only sixteen or more
/// take one off. A request loop whose every fourth request built a string
/// in a handler function, at an instruction the handlers did not run, ran
/// 17% slower entered than not and was never given back.
const MAX_STRIKES: u8 = 64;

/// A given-back loop's strikes, once it is counted in `LoopFn::gone`.
const GONE: u8 = u8::MAX;

const ST_COLD: u8 = 0;
const ST_READY: u8 = 1;
const ST_DEAD: u8 = 2;

/// Entries of the table of loops the runner gave back (`LoopTier::dead`). A
/// large program has hundreds of them, and one a collision pushes out pays
/// a call at its every back-edge until it is put back.
const DEAD_SLOTS: usize = 4096;

/// The runner's per-VM tables.
pub(crate) struct LoopTier {
    /// Per function id: `ST_*`.
    state: Vec<u8>,
    /// Per function id: back-edges counted while cold.
    warm: Vec<u16>,
    fns: Vec<Option<Box<LoopFn>>>,
    /// Loops the runner gave back, as `dead_key`s, each in the slot its key
    /// names: a back-edge of one costs the dispatch arm a load and a
    /// compare. A loop a collision pushed out is found again by its strikes.
    /// Empty until the first loop is given back (`DEAD_SLOTS` words then):
    /// a VM that never runs a loop that long carries no table.
    dead: Vec<u64>,
    /// The dispatched code of the function the runner is in (`h_math` and
    /// `h_switch` read their instruction's fields from it).
    code: usize,
    /// That function's first position (a position's index is its distance
    /// from it).
    ops: usize,
    /// The first register of the frame the runner is in, and the budget
    /// across a `heavy!` handler's body.
    regs: usize,
    fuel: u64,
    /// The closure of the frame the runner is in (its captured variables),
    /// and its function.
    closure: u32,
    func: u32,
    /// Relocation-safe upvalue cache for `closure`: `upv_tag == 0` uncached;
    /// bit 63 set = `1..=3` inline cells packed in `upv_tag` + `upv`; else `upv`
    /// holds `Upvals::Heap::as_ptr()` and `upv_tag` its length.
    upv: u64,
    upv_tag: u64,
    /// Callees the call handlers resolved (`Vm::loop_resolve`), each in the
    /// slot its heap index names. Empty until the first call.
    calls: Vec<RunCall>,
    /// Shape-keyed polymorphic method-call cache (`Vm::loop_method_hit`).
    #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
    methods: Vec<RunMethod>,
    /// Per-function cached `lean_call_desc` (`0` = uncached, `1` = known 0).
    lean_desc: Vec<u32>,
    /// Whether superinstruction fusion is enabled (latched at `loop_run` entry).
    fuse_ok: bool,
    /// `Vm::global_route_epoch` latched at `loop_run` entry.
    route_epoch: u32,
    /// The stack pointer below which a back-edge returns to the runner's
    /// loop (`back`).
    stack_floor: usize,
    /// Back-edges that found the stack below `stack_floor`.
    stack_trips: u64,
    /// Entries that ran a handler chain.
    entries: u64,
    /// The frames there were when the runner was entered: the ones past
    /// them are frames its calls pushed, which its returns pop.
    floor: usize,
    /// Frames the runner pushed, over all entries.
    pushes: u64,
    /// The error a handler's work raised (`THREW`), until the dispatch loop
    /// takes it (`Vm::loop_thrown`).
    thrown: Option<Thrown>,
}

impl Default for LoopTier {
    fn default() -> Self {
        LoopTier {
            state: Vec::new(),
            warm: Vec::new(),
            fns: Vec::new(),
            dead: Vec::new(),
            code: 0,
            ops: 0,
            regs: 0,
            fuel: 0,
            closure: 0,
            func: 0,
            upv: 0,
            upv_tag: 0,
            calls: Vec::new(),
            #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
            methods: Vec::new(),
            lean_desc: Vec::new(),
            fuse_ok: false,
            route_epoch: 0,
            stack_floor: 0,
            stack_trips: 0,
            entries: 0,
            floor: 0,
            pushes: 0,
            thrown: None,
        }
    }
}

impl LoopTier {
    /// Drop cached decoded positions and lean call descriptor for `fid` after
    /// a deferred body replaces its stub (`lite_forget`).
    pub(super) fn forget(&mut self, fid: u32) {
        let i = fid as usize;
        if let Some(slot) = self.fns.get_mut(i) {
            *slot = None;
        }
        if let Some(d) = self.lean_desc.get_mut(i) {
            *d = 0;
        }
    }
}

/// The loop headed at `head` of `func_id`, as one word.
#[inline(always)]
fn dead_key(func_id: u32, head: usize) -> u64 {
    (func_id as u64) << 32 | head as u32 as u64
}

/// The slot of [`LoopTier::dead`] a key names.
#[inline(always)]
fn dead_slot(key: u64) -> usize {
    // The function's id spread over the table, the head beside it.
    let (func, head) = ((key >> 32) as u32, key as u32);
    ((func.wrapping_mul(0x9E37_79B1) >> 20) ^ head) as usize & (DEAD_SLOTS - 1)
}

env_off_switch! {
    /// `ZIPP_NO_LOOP_RUNNER=1`: every loop stays in the dispatch loop (A/B).
    fn loop_runner_enabled() = "ZIPP_NO_LOOP_RUNNER"
}

env_off_switch! {
    /// `ZIPP_NO_LOOP_FRAMES=1`: the runner pushes no frame; a call that
    /// needs one is the dispatch loop's (A/B).
    fn loop_frames_enabled() = "ZIPP_NO_LOOP_FRAMES"
}

/// Outcome of [`Vm::loop_call_this_native`]. `Pure` ran no JavaScript code
/// (so `h_call_this` can resume via `after_alloc` without `settle`).
enum LoopNativeRes {
    None,
    Pure(Value),
    Full(Value),
}

/// Outcome of [`Vm::loop_method_builtin`]. `Call` enters a JS method resolved
/// on a non-`Object` receiver (e.g. an `Array` subclass such as `NodeList`)
/// directly inside the runner instead of exiting to the dispatch loop.
enum LoopMethodRes {
    None,
    Value(Value),
    Call(u32, u32, Value),
    /// Resolved through `get_prop` (which may have executed a getter), so the
    /// caller must `settle(cx)` before entering and fall back to
    /// `call_value_regs` rather than `out(cx)` if runner entry declines.
    CallSettled(u32, u32, Value),
}

/// What `Vm::loop_back_edge` answers when the runner left in another frame
/// than the one it was entered in (a frame a call of its pushed), whose
/// position it stored in that frame: the dispatch loop goes on from the top
/// frame, as after any call.
pub(crate) const LOOP_FRAMES: usize = usize::MAX;

/// What `Vm::loop_back_edge` answers when a handler's work raised an error:
/// the dispatch loop returns it (`Vm::loop_thrown`), as it returns one an
/// arm of its own raised. Every answer from here up is one of these two.
pub(crate) const LOOP_THROWN: usize = usize::MAX - 1;

/// Whether the environment variable `name` is set, asked once (`cell`).
fn env_latch(cell: &std::sync::atomic::AtomicU8, name: &str) -> bool {
    use std::sync::atomic::Ordering;
    match cell.load(Ordering::Relaxed) {
        0 => false,
        1 => true,
        _ => {
            let v = crate::env_var_os(name).is_some();
            cell.store(v as u8, Ordering::Relaxed);
            v
        }
    }
}

/// `ZIPP_LOOP_RUNNER_EAGER=1`: a loop is the runner's from its first
/// back-edge (for tests: every loop of a short program goes through it).
fn loop_runner_eager() -> bool {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        return false;
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        static ON: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);
        env_latch(&ON, "ZIPP_LOOP_RUNNER_EAGER")
    }
}

/// `ZIPP_LOOP_RUNNER_TRACE=1`: every entry's outcome on stderr (how many
/// back-edges it took, and the instruction it left at).
fn loop_runner_trace() -> bool {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        return false;
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        static ON: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);
        env_latch(&ON, "ZIPP_LOOP_RUNNER_TRACE")
    }
}

impl<'p> Vm<'p> {
    /// The dispatch loop has taken a back-edge to `head` in `func_id`, whose
    /// dispatched code is `code` and whose window starts at `base`: where it
    /// continues. `head` itself when the runner did not take the loop, else
    /// the position the runner left at.
    #[inline(always)]
    pub(crate) fn loop_back_edge(&mut self, func_id: u32, base: usize, head: usize, code: &'p [Instr]) -> usize {
        match self.lite.loops.state.get(func_id as usize) {
            Some(&ST_READY) => {
                let key = dead_key(func_id, head);
                if self.lite.loops.dead.get(dead_slot(key)) == Some(&key) {
                    head
                } else {
                    self.loop_run(func_id, base, head, code)
                }
            }
            Some(&ST_DEAD) => head,
            _ => self.loop_warm(func_id, head),
        }
    }

    /// A back-edge of a function the runner has not been asked about yet.
    #[cold]
    #[inline(never)]
    fn loop_warm(&mut self, func_id: u32, head: usize) -> usize {
        let i = func_id as usize;
        let t = &mut self.lite.loops;
        if t.state.len() <= i {
            t.state.resize(i + 1, ST_COLD);
            t.warm.resize(i + 1, 0);
        }
        // On x86-64 and ARM64 every handler's hand-off is checked to be a
        // jump (the unit test below). Elsewhere a hand-off that is a call
        // would nest the native stack through a recursion that takes no
        // back-edge, so the runner stays off there until the same is checked.
        if !loop_runner_enabled() || !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
            t.state[i] = ST_DEAD;
            return head;
        }
        t.warm[i] += 1;
        if t.warm[i] >= WARM_BACK_EDGES || loop_runner_eager() {
            t.state[i] = ST_READY;
        }
        head
    }

    /// Whether the global environment admits the loop runner: no evalScript
    /// `const` and no pending unresolvable strict-mode global reference.
    /// Individual shadowed own properties on `globalThis` (such as Node's
    /// lazy `process`/`URL`/`Buffer` globals) are filtered per slot at decode
    /// time keyed on `global_route_epoch` instead of disabling the whole runner.
    #[inline(always)]
    fn loop_globals_env_ok(&self) -> bool {
        self.eval_const_globals.is_empty()
            && self.strict_unresolvable_globals.is_empty()
            && self.global_route_epoch < u32::MAX
    }

    /// The runner's positions for `func_id`, whose dispatched code is
    /// `code`: built at the first ask, and again when that code or
    /// `global_route_epoch` changed.
    #[inline(always)]
    fn loop_fn(&mut self, func_id: u32, code: &'p [Instr]) -> *const Op {
        let epoch = self.global_route_epoch;
        match self.lite.loops.fns.get_mut(func_id as usize) {
            Some(Some(f)) if f.code == code.as_ptr() as usize && f.route_epoch == epoch => {
                f.ops.as_mut_ptr() as *const Op
            }
            _ => self.loop_fn_build(func_id, code),
        }
    }

    #[cold]
    #[inline(never)]
    fn loop_fn_build(&mut self, func_id: u32, code: &'p [Instr]) -> *const Op {
        let i = func_id as usize;
        if self.lite.loops.fns.len() <= i {
            self.lite.loops.fns.resize_with(i + 1, || None);
        }
        // The function's code or global routes changed: none of its loops is given back.
        if self.lite.loops.fns[i].is_some() {
            for k in self.lite.loops.dead.iter_mut() {
                if (*k >> 32) as u32 == func_id {
                    *k = u64::MAX;
                }
            }
        }
        let f = self.func(i);
        let nglobals = self.globals.len();
        let route_epoch = self.global_route_epoch;
        let global_ok = |idx: u32| {
            (idx as usize) < nglobals && (route_epoch == 0 || !self.global_real_own_route(idx))
        };
        let proto_site = |ip: usize| self.ic_way0_is_proto(func_id, ip);
        let acc_site = |ip: usize| self.ic_way0_is_acc(func_id, ip);
        // Mark every instruction position that may be entered via a jump,
        // exception handler, or switch so fused pairs (such as `h_super_call`)
        // never span a branch target.
        let mut jump_targets = vec![false; code.len()];
        let mut has_switch = false;
        for ins in code {
            if let Some(t) = super::lite::jump_target(ins) {
                if (t as usize) < jump_targets.len() {
                    jump_targets[t as usize] = true;
                }
            }
            match *ins {
                Instr::PushHandler { catch_target: t, .. }
                | Instr::PushFinally { target: t, .. }
                | Instr::JumpFinally { target: t, .. } => {
                    if (t as usize) < jump_targets.len() {
                        jump_targets[t as usize] = true;
                    }
                }
                Instr::FuseIntSwitch { .. } | Instr::FuseStrSwitch { .. } => {
                    has_switch = true;
                }
                _ => {}
            }
        }
        if has_switch {
            jump_targets.fill(true);
        }
        let mut ops: Box<[Op]> = (0..code.len())
            .map(|ip| decode(f, code, ip, func_id, &global_ok, &proto_site, &acc_site, &jump_targets))
            .collect();
        if self.interp_fuse_ok() {
            let ta_loops = self.interp_ta_loops_for(func_id);
            for l in ta_loops {
                let head = l.head_ip as usize;
                if let Some(Instr::JumpIfNotLt { a, b, target }) = code.get(head).copied() {
                    if (target as usize) < code.len() && (target as usize) > head {
                        ops[head] = Op {
                            h: h_ta_loop,
                            a: a as u32,
                            b: b as u32,
                            c: 0,
                            d: func_id,
                            k: target as u64,
                        };
                    }
                }
            }
        }
        let at = ops.as_mut_ptr() as *const Op;
        // Its loop heads: the distinct targets of its backward jumps.
        let mut heads: Vec<u32> = code
            .iter()
            .enumerate()
            .filter_map(|(ip, ins)| super::lite::jump_target(ins).filter(|&t| t as usize <= ip))
            .collect();
        heads.sort_unstable();
        heads.dedup();
        self.lite.loops.fns[i] = Some(Box::new(LoopFn {
            code: code.as_ptr() as usize,
            route_epoch,
            ops,
            strikes: vec![0; code.len()].into_boxed_slice(),
            heads: heads.into_boxed_slice(),
            gone: 0,
            open: false,
        }));
        at
    }

    /// Cached `lean_call_desc(fid)` for loop-tier calls (`0` = uncached,
    /// `1` = known 0). Avoids re-reading `FuncProto` on every call.
    #[inline(always)]
    fn loop_lean_desc(&mut self, fid: u32) -> u32 {
        match self.lite.loops.lean_desc.get(fid as usize).copied() {
            Some(d) if d > 1 => d,
            Some(1) => 0,
            _ => self.loop_lean_desc_fill(fid),
        }
    }

    #[cold]
    #[inline(never)]
    fn loop_lean_desc_fill(&mut self, fid: u32) -> u32 {
        let i = fid as usize;
        if self.lite.loops.lean_desc.len() <= i {
            self.lite.loops.lean_desc.resize(i + 1, 0);
        }
        let d = self.lean_call_desc(fid);
        self.lite.loops.lean_desc[i] = if d == 0 { 1 } else { d };
        d
    }

    /// Shape-keyed mirror-guarded method cache probe for `h_call_method`:
    /// resolves 1-way through 8-way polymorphic sites on plain objects and
    /// class instances without loading `Heap::objs[idx]`.
    #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
    #[inline(always)]
    fn loop_method_hit(&self, func_id: u32, ip: usize, recv: Value) -> Option<(u32, u32, Value, u32)> {
        if self.lite.loops.methods.is_empty() || !self.deferred_ns_state.is_empty() {
            return None;
        }
        let mir = self.heap.hot_mirror_of(recv.heap_index());
        if mir.shape == crate::shape::DICT || !crate::heap::fid_mirror_plain(mir.fid) {
            return None;
        }
        let e = &self.lite.loops.methods[run_method_slot(func_id, ip, mir.shape, mir.fid)];
        if e.site_fid != func_id || e.site_ip != ip as u32 || e.shape != mir.shape {
            return None;
        }
        let ok = if e.slot != u32::MAX {
            // SAFETY: matching shape proves `vals` is the map's live value column
            // and holds `e.slot`.
            let cur = unsafe { *(mir.vals as *const Value).add(e.slot as usize) }.bits();
            cur == e.callee && self.heap.version_of(Value::from_bits(e.callee).heap_index()) == e.ver
        } else {
            mir.fid == (crate::heap::FID_MIRROR_CLASS | e.ver)
                && self.heap.version_of(e.ver) == e.class_ver
                && self.class_proto_epoch == e.epoch
        };
        ok.then(|| (e.fid, e.closure, Value::from_bits(e.callee), e.desc))
    }

    /// `CallMethod` on an ordinary object or class instance past the lite
    /// loop's entry: the method cache's ways by the receiver's mirror, as
    /// the dispatch arm asks them (every layout the site has seen), then
    /// the cache, which fills both. Out of line: a site one layout reaches
    /// never gets here, and inline these steps grew the handler's body
    /// under it.
    #[inline(never)]
    fn loop_method_other(&mut self, at: &Instr, func_id: u32, ip: usize, recv: Value, name: u32) -> Option<(u32, u32, Value, u32)> {
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        let hit = if let Some((fid, closure, callee)) = self.ic_call_method_mirror(func_id, ip, recv) {
            let desc = self.loop_lean_desc(fid);
            Some((fid, closure, callee, desc))
        } else {
            self.lite_method(at, func_id, ip, recv, name)
        };
        #[cfg(not(all(feature = "jit", not(feature = "safe-sandbox"))))]
        let hit = self.lite_method(at, func_id, ip, recv, name);
        #[cfg(all(feature = "jit", not(feature = "safe-sandbox")))]
        if let Some((fid, closure, callee, desc)) = hit {
            if let Some((shape, own, class, class_ver, epoch)) = self.ic_method_way(func_id, ip, recv, callee) {
                if self.lite.loops.methods.is_empty() {
                    self.lite.loops.methods = vec![RunMethod::EMPTY; RUN_METHOD_SLOTS];
                }
                let ver = if own == u32::MAX {
                    class
                } else {
                    self.heap.version_of(callee.heap_index())
                };
                let fid_mir = self.heap.hot_mirror_of(recv.heap_index()).fid;
                self.lite.loops.methods[run_method_slot(func_id, ip, shape, fid_mir)] = RunMethod {
                    site_fid: func_id,
                    site_ip: ip as u32,
                    shape,
                    slot: own,
                    callee: callee.bits(),
                    ver,
                    class_ver,
                    epoch,
                    fid,
                    closure,
                    desc,
                };
            }
        }
        hit
    }

    /// Resolve a plain callable `callee` through `LoopTier::calls` (used by
    /// `h_super_call` where no `Call` site IC exists).
    #[inline(always)]
    fn loop_resolve_callee(&mut self, callee: Value) -> Option<(u32, u32, u32)> {
        if callee.is_heap() {
            let idx = callee.heap_index();
            if let Some(e) = self.lite.loops.calls.get(idx as usize & (RUN_CALL_SLOTS - 1)) {
                if e.bits == callee.bits() && e.ver == self.heap.version_of(idx) {
                    return Some((e.fid, e.closure, e.desc));
                }
            }
        }
        let (fid, closure) = self.ic_plain_fn(callee)?;
        let desc = self.loop_lean_desc(fid);
        if callee.is_heap() {
            let idx = callee.heap_index();
            if self.lite.loops.calls.is_empty() {
                self.lite.loops.calls = vec![RunCall::EMPTY; RUN_CALL_SLOTS];
            }
            self.lite.loops.calls[idx as usize & (RUN_CALL_SLOTS - 1)] = RunCall {
                bits: callee.bits(),
                ver: self.heap.version_of(idx),
                fid,
                closure,
                desc,
            };
        }
        Some((fid, closure, desc))
    }

    /// A `Call`'s plain-function callee: its function, closure and frame
    /// description (`lean_call_desc`), by the callee's identity and heap
    /// version, else the site's call cache (`ic_call`). The lite loop's
    /// cache (`lite_resolve`) keeps only the functions the lite loop runs, so
    /// a call of any other one (a closure of a function with a `try`, a
    /// generator's maker) recomputed its description from the function's
    /// record on every call.
    #[inline(always)]
    fn loop_resolve(&mut self, func_id: u32, ip: usize, callee: Value) -> Option<(u32, u32, u32)> {
        if callee.is_heap() {
            let idx = callee.heap_index();
            if let Some(e) = self.lite.loops.calls.get(idx as usize & (RUN_CALL_SLOTS - 1)) {
                if e.bits == callee.bits() && e.ver == self.heap.version_of(idx) {
                    return Some((e.fid, e.closure, e.desc));
                }
            }
        }
        self.loop_resolve_miss(func_id, ip, callee)
    }

    /// [`Self::loop_resolve`] past its cache, which it fills: the site's call
    /// cache, else the plain function itself (`ic_plain_fn`, what that cache
    /// fills from). A site that many callees reach in turn (a table of
    /// sixteen closures) disables its cache, which then answers nothing.
    #[inline(never)]
    fn loop_resolve_miss(&mut self, func_id: u32, ip: usize, callee: Value) -> Option<(u32, u32, u32)> {
        let (fid, closure) = match self.ic_call(func_id, ip, callee) {
            Some(call) => (call.fid, call.closure),
            None => self.ic_plain_fn(callee)?,
        };
        let desc = self.loop_lean_desc(fid);
        if callee.is_heap() {
            let idx = callee.heap_index();
            if self.lite.loops.calls.is_empty() {
                self.lite.loops.calls = vec![RunCall::EMPTY; RUN_CALL_SLOTS];
            }
            self.lite.loops.calls[idx as usize & (RUN_CALL_SLOTS - 1)] = RunCall {
                bits: callee.bits(),
                ver: self.heap.version_of(idx),
                fid,
                closure,
                desc,
            };
        }
        Some((fid, closure, desc))
    }

    /// `GetProp` of a heap receiver past the site's ways: the dispatch
    /// arm's steps that run no code and raise nothing, in its
    /// order (a private name is never asked here: `decode`). The cache's
    /// inherited-data hit; a receiver with no shape by its kind (a class's
    /// static, a function's own property, a prototype intrinsic), a
    /// constructor's own data property, a method of `Array.prototype` or
    /// `String.prototype` itself; then the cache. `GetAct::None`: the arm's
    /// (a Proxy's trap, the member walk).
    #[inline(never)]
    fn loop_get_prop(&mut self, func_id: u32, ip: usize, o: Value, name: u32) -> GetAct {
        let key: &'p str = self.func(func_id as usize).string_constants[name as usize].as_str();
        if let Some(v) = self.ic_get_prop_proto_hit(func_id, ip, o, key) {
            self.ic_proto_hit_settle(o);
            return GetAct::Value(v);
        }
        let idx = o.heap_index();
        let (object, ctor, proxy) = match self.heap.get(idx) {
            HeapObj::Object(m) => (true, m.is_ctor, false),
            HeapObj::Proxy { .. } => (false, false, true),
            _ => (false, false, false),
        };
        if proxy {
            return GetAct::None;
        }
        if !object {
            if let Some(v) = self.shapeless_read(o, key) {
                return GetAct::Value(v);
            }
        } else if ctor {
            if let Some(v) = self.ctor_own_data_read(o, key) {
                return GetAct::Value(v);
            }
        } else if self.arr_proto != 0
            && (idx == self.arr_proto || idx == self.str_proto)
            && self.realm_global_objs.is_empty()
            && self.active_realm.is_none()
        {
            if let Some(bits) = self.proto_intrinsic_bits(key, idx == self.arr_proto) {
                return GetAct::Value(Value::from_bits(bits));
            }
        }
        self.ic_get_prop(func_id, ip, o, key)
    }

    /// `CallWithThis` of a native callee, as the dispatch arm runs one with
    /// no other realm in existence, in its order: a Map's or Set's method on
    /// a receiver of its kind (directly without `with_argv`/`call_native` for
    /// `get`/`set`/`has`/`add`/`delete`); the captured-intrinsic lanes; the
    /// native itself. `None`, with nothing done, for anything else (`f.call`,
    /// `f.apply`, a callee that is not a native, another realm): the arm's.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn loop_call_this_native(
        &mut self,
        func_id: u32,
        name: u32,
        callee: Value,
        this_val: Value,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Result<LoopNativeRes, Thrown> {
        if !callee.is_heap() || !self.realm_global_objs.is_empty() || !self.realm_fns.is_empty() {
            return Ok(LoopNativeRes::None);
        }
        let HeapObj::Native(id) = *self.heap.get(callee.heap_index()) else {
            return Ok(LoopNativeRes::None);
        };
        if this_val.is_heap() {
            let idx = this_val.heap_index();
            match native::proto_method(id) {
                Some((mname, 3, _)) if matches!(self.heap.get(idx), HeapObj::Set(_)) => {
                    let a0 = if argc >= 1 { self.get(base, arg_base) } else { Value::UNDEFINED };
                    match mname {
                        "has" => {
                            super::builtins::builtin_stats_count(self, this_val, "has");
                            return Ok(LoopNativeRes::Pure(Value::bool(self.coll_find(idx, a0).is_some())));
                        }
                        "add" => {
                            super::builtins::builtin_stats_count(self, this_val, "add");
                            let val = if a0.is_double() && a0.as_f64() == 0.0 { Value::int(0) } else { a0 };
                            self.set_add_fast(idx, val);
                            return Ok(LoopNativeRes::Pure(this_val));
                        }
                        "delete" => {
                            super::builtins::builtin_stats_count(self, this_val, "delete");
                            let removed = if let Some(i) = self.coll_find(idx, a0) {
                                if let HeapObj::Set(items) = self.heap.get_mut(idx) {
                                    items[i] = Value::HOLE;
                                }
                                self.heap.version_step(idx);
                                self.coll_index_remove(idx, a0, i);
                                true
                            } else {
                                false
                            };
                            return Ok(LoopNativeRes::Pure(Value::bool(removed)));
                        }
                        _ => {
                            return self
                                .with_argv(base, arg_base, argc, |vm, argv| vm.call_native(id, this_val, argv))
                                .map(LoopNativeRes::Full);
                        }
                    }
                }
                Some((mname, 4, _)) if matches!(self.heap.get(idx), HeapObj::Map { .. }) => {
                    let a0 = if argc >= 1 { self.get(base, arg_base) } else { Value::UNDEFINED };
                    match mname {
                        "get" => {
                            super::builtins::builtin_stats_count(self, this_val, "get");
                            let v = match self.coll_find(idx, a0) {
                                Some(i) => match self.heap.get(idx) {
                                    HeapObj::Map { vals, .. } => vals[i],
                                    _ => Value::UNDEFINED,
                                },
                                None => Value::UNDEFINED,
                            };
                            return Ok(LoopNativeRes::Pure(v));
                        }
                        "has" => {
                            super::builtins::builtin_stats_count(self, this_val, "has");
                            return Ok(LoopNativeRes::Pure(Value::bool(self.coll_find(idx, a0).is_some())));
                        }
                        "set" => {
                            super::builtins::builtin_stats_count(self, this_val, "set");
                            let key = if a0.is_double() && a0.as_f64() == 0.0 { Value::int(0) } else { a0 };
                            let val = if argc >= 2 { self.get(base, arg_base + 1) } else { Value::UNDEFINED };
                            self.map_set_fast(idx, key, val);
                            return Ok(LoopNativeRes::Pure(this_val));
                        }
                        "delete" => {
                            super::builtins::builtin_stats_count(self, this_val, "delete");
                            let removed = if let Some(i) = self.coll_find(idx, a0) {
                                if let HeapObj::Map { keys, vals } = self.heap.get_mut(idx) {
                                    keys[i] = Value::HOLE;
                                    vals[i] = Value::UNDEFINED;
                                }
                                self.heap.version_step(idx);
                                self.coll_index_remove(idx, a0, i);
                                true
                            } else {
                                false
                            };
                            return Ok(LoopNativeRes::Pure(Value::bool(removed)));
                        }
                        _ => {
                            return self
                                .with_argv(base, arg_base, argc, |vm, argv| vm.call_native(id, this_val, argv))
                                .map(LoopNativeRes::Full);
                        }
                    }
                }
                _ => {}
            }
        }
        if name != crate::bytecode::NO_NAME {
            if let Some(v) = self.captured_intrinsic_lane(func_id, base, this_val, callee, name, arg_base, argc)? {
                return Ok(LoopNativeRes::Full(v));
            }
        }
        self.with_argv(base, arg_base, argc, |vm, argv| vm.call_native(id, this_val, argv))
            .map(LoopNativeRes::Full)
    }

    /// `CallMethod` on a receiver that is not an ordinary object, past the
    /// handler's own leaves: the dispatch arm's steps for a primitive
    /// string, an array, a Map, a Set and a number, in its order. The
    /// string, array and Map lanes; then, as for every receiver, a user's
    /// method the method cache finds (the arm's frame: `None`) before the
    /// builtin dispatcher. `None`, with nothing done, for every other
    /// receiver and for a name none of these serves: the arm's.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn loop_method_builtin(
        &mut self,
        func_id: u32,
        ip: usize,
        recv: Value,
        name: u32,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Result<LoopMethodRes, Thrown> {
        let key: &'p str = self.func(func_id as usize).string_constants[name as usize].as_str();
        let mut is_plain_obj = false;
        if recv.is_heap() {
            let idx = recv.heap_index();
            // 0 a string, 1 an array, 2 a Map or WeakMap, 3 a Set, 4 a TypedArray,
            // 5 a plain Object (already tried IC in `h_call_method`), 6 other heap objects.
            let kind = match self.heap.get(idx) {
                HeapObj::Str(_) | HeapObj::Cons { .. } => 0,
                HeapObj::Array(_) => 1,
                HeapObj::Map { .. } | HeapObj::WeakMap { .. } => 2,
                HeapObj::Set(_) => 3,
                HeapObj::TypedArray { .. } => 4,
                HeapObj::Object(_) => {
                    is_plain_obj = true;
                    5
                }
                HeapObj::DataView { .. } | HeapObj::Generator(_) => return Ok(LoopMethodRes::None),
                _ => 6,
            };
            match kind {
                0 => {
                    if argc == 1 && key == "charCodeAt" {
                        let arg = self.get(base, arg_base);
                        if let Some(v) = self.interp_char_code_at_fast(recv, arg) {
                            return Ok(LoopMethodRes::Value(v));
                        }
                    }
                    if let Some(v) = self.interp_string_method_fast(idx, key, base, arg_base, argc)? {
                        return Ok(LoopMethodRes::Value(v));
                    }
                }
                1 => {
                    if let Some(v) = self.interp_array_lane(recv, key, base, arg_base, argc) {
                        return Ok(LoopMethodRes::Value(v));
                    }
                }
                2 if argc == 1 || argc == 2 => {
                    if let Some(v) = self.interp_map_method_fast(recv, key, base, arg_base, argc)? {
                        return Ok(LoopMethodRes::Value(v));
                    }
                }
                6 => {
                    if let Some(f) = self
                        .class_static_data_read(recv, key)
                        .or_else(|| self.fn_own_data_read(recv, key))
                    {
                        if let Some((fid, closure)) = self.ic_plain_fn(f) {
                            return Ok(LoopMethodRes::Call(fid, closure, f));
                        }
                    }
                }
                _ => {}
            }
        }
        // A user's method on a subclass or prototype enters directly inside the
        // runner rather than leaving for the dispatch loop.
        if !is_plain_obj {
            if let Some((fid, closure, callee)) = self.ic_call_method(func_id, ip, recv, key) {
                return Ok(LoopMethodRes::Call(fid, closure, callee));
            }
        }
        if let Some(v) = self.try_builtin_method(recv, key, base, arg_base, argc)? {
            return Ok(LoopMethodRes::Value(v));
        }
        // Generic `get_prop` + call fallback (matches `interp_call_method_slow`):
        // covers subclass inherited builtins (`NodeList.push`, `DOMTokenList.contains`),
        // `toString`/`valueOf`, getters returning callables, `Bound`/`NativeClosure`, etc.
        let prop = match self.get_prop(recv, key) {
            Ok(v) => v,
            Err(err) => return Err(self.throw_in_fn(func_id, err)),
        };
        if let Some((fid, closure)) = self.ic_plain_fn(prop) {
            return Ok(LoopMethodRes::CallSettled(fid, closure, prop));
        }
        if prop.is_heap() {
            let pidx = prop.heap_index();
            if matches!(self.heap.get(pidx), HeapObj::Object(m) if m.is_ctor) {
                let r = self.call_value_regs(prop, Value::UNDEFINED, base, arg_base, argc)?;
                return Ok(LoopMethodRes::Value(r));
            }
            if let HeapObj::Native(id) = *self.heap.get(pidx) {
                let r = if self.realm_global_objs.is_empty() && self.realm_fns.is_empty() {
                    self.call_native_regs(id, recv, base, arg_base, argc)?
                } else {
                    self.call_value_regs(prop, recv, base, arg_base, argc)?
                };
                return Ok(LoopMethodRes::Value(r));
            }
            if matches!(
                self.heap.get(pidx),
                HeapObj::NativeClosure { .. }
                    | HeapObj::Bound { .. }
                    | HeapObj::BoundResolver { .. }
                    | HeapObj::Proxy { .. }
            ) || (self.fn_proto != 0 && pidx == self.fn_proto)
            {
                let r = self.call_value_regs(prop, recv, base, arg_base, argc)?;
                return Ok(LoopMethodRes::Value(r));
            }
        }
        let _ = self.resolve_callable_named(prop, key)?;
        let r = self.call_value_regs(prop, recv, base, arg_base, argc)?;
        Ok(LoopMethodRes::Value(r))
    }

    /// General fallback for `h_call_method_computed` (`recv[k](args)`), matching
    /// `Instr::CallMethodComputed` in `dispatch_cold.rs`.
    #[inline(never)]
    fn loop_call_method_computed(
        &mut self,
        recv: Value,
        k: Value,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Result<LoopMethodRes, Thrown> {
        let numeric_key = k.is_int() || k.is_double();
        let try_builtin = !numeric_key
            && !self.is_object_value(k)
            && !(recv.is_heap() && matches!(self.heap.get(recv.heap_index()), HeapObj::Object(_)))
            && !(k.is_heap() && matches!(self.heap.get(k.heap_index()), HeapObj::Symbol { .. }));
        let kstr = if try_builtin {
            self.display(k)
        } else {
            String::new()
        };
        if try_builtin {
            if let Some(v) = self.try_builtin_method(recv, &kstr, base, arg_base, argc)? {
                return Ok(LoopMethodRes::Value(v));
            }
        }
        let method = self.get_index(recv, k)?;
        if let Some((fid, closure)) = self.ic_plain_fn(method) {
            return Ok(LoopMethodRes::CallSettled(fid, closure, method));
        }
        if method.is_heap() {
            let midx = method.heap_index();
            if let HeapObj::Native(id) = *self.heap.get(midx) {
                let r = if self.realm_global_objs.is_empty() && self.realm_fns.is_empty() {
                    self.call_native_regs(id, recv, base, arg_base, argc)?
                } else {
                    self.call_value_regs(method, recv, base, arg_base, argc)?
                };
                return Ok(LoopMethodRes::Value(r));
            }
            if matches!(
                self.heap.get(midx),
                HeapObj::NativeClosure { .. }
                    | HeapObj::Bound { .. }
                    | HeapObj::BoundResolver { .. }
                    | HeapObj::Proxy { .. }
            ) || (self.fn_proto != 0 && midx == self.fn_proto)
            {
                let r = self.call_value_regs(method, recv, base, arg_base, argc)?;
                return Ok(LoopMethodRes::Value(r));
            }
        }
        if !try_builtin {
            match self.resolve_callable(method) {
                Ok(_) => {}
                Err(Thrown(msg)) => {
                    let name = self.display(k);
                    return Err(Thrown(format!("{msg} (property \"{name}\")")));
                }
            }
        } else {
            let _ = self.resolve_callable_named(method, &kstr)?;
        }
        let r = self.call_value_regs(method, recv, base, arg_base, argc)?;
        Ok(LoopMethodRes::Value(r))
    }

    /// The runner is in the top frame from here on: `func_id`'s, whose
    /// dispatched code starts at `code` and positions at `ops`, its window
    /// at `base`.
    #[inline(always)]
    fn loop_frame_is(&mut self, func_id: u32, closure: u32, code: usize, ops: *const Op, base: usize) {
        // SAFETY: `base` is a frame's first register, inside the file.
        let regs = unsafe { self.regs.as_mut_ptr().add(base) } as usize;
        let t = &mut self.lite.loops;
        t.code = code;
        t.ops = ops as usize;
        t.regs = regs;
        t.closure = closure;
        t.func = func_id;
        t.upv_tag = 0;
    }

    /// A call the runner makes of `fid`, which is not a leaf: push its
    /// frame, as the lite loop's call does, and answer its first position;
    /// the handlers go on there, in that frame. `None`, with nothing
    /// changed, when the push is not the lean one (`lean_push_or_decline`):
    /// the dispatch loop's call. `recv`: a method call's receiver.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn loop_enter(
        &mut self,
        fid: u32,
        closure: u32,
        desc: u32,
        recv: Option<Value>,
        base: usize,
        arg_base: u16,
        argc: u16,
        dst: u16,
        ip_next: usize,
        callee: Value,
    ) -> Option<*const Op> {
        if !loop_frames_enabled() {
            return None;
        }
        // The native stack, as at a back-edge (`back`): a recursion takes
        // none, and its calls are where a chain whose hand-offs were not
        // jumps is cut.
        if stack_ptr() < self.lite.loops.stack_floor {
            self.lite.loops.stack_trips += 1;
            return None;
        }
        let code: &'p [Instr] = if self.lite.loops.fuse_ok {
            match self.entered_code.get(fid as usize) {
                Some(&Some(c)) => c,
                _ => {
                    let p: &'p FuncProto = self.func(fid as usize);
                    self.entered_code(fid, p)
                }
            }
        } else {
            self.func(fid as usize).code.as_slice()
        };
        let new_base = self.regs.len();
        if !self.lean_push_or_decline(fid, closure, desc, recv, base, arg_base, argc, dst, ip_next, callee) {
            return None;
        }
        let ops = self.loop_fn(fid, code);
        // The dispatch loops' frame-transition safe point.
        self.maybe_gc();
        self.loop_frame_is(fid, closure, code.as_ptr() as usize, ops, new_base);
        self.lite.loops.pushes += 1;
        Some(ops)
    }

    /// Proper tail call inside a runner-pushed frame (`h_tail_call`): reuses
    /// the current frame in place when the callee takes the lean path.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn loop_tail_enter(
        &mut self,
        fid: u32,
        closure: u32,
        desc: u32,
        base: usize,
        arg_base: u16,
        argc: u16,
        callee: Value,
    ) -> Option<*const Op> {
        if !loop_frames_enabled() {
            return None;
        }
        if stack_ptr() < self.lite.loops.stack_floor {
            self.lite.loops.stack_trips += 1;
            return None;
        }
        let code: &'p [Instr] = if self.lite.loops.fuse_ok {
            match self.entered_code.get(fid as usize) {
                Some(&Some(c)) => c,
                _ => {
                    let p: &'p FuncProto = self.func(fid as usize);
                    self.entered_code(fid, p)
                }
            }
        } else {
            self.func(fid as usize).code.as_slice()
        };
        if !self.tail_reuse_for_loop(base, fid, closure, desc, callee, arg_base, argc) {
            return None;
        }
        let ops = self.loop_fn(fid, code);
        self.maybe_gc();
        self.loop_frame_is(fid, closure, code.as_ptr() as usize, ops, base);
        let t = &mut self.lite.loops;
        if t.fuel > 1 {
            t.fuel -= 1;
        }
        Some(ops)
    }

    /// Whether a `Return` in the top frame is the runner's: a frame this
    /// entry pushed (the frame the runner was entered in returns in the
    /// dispatch loop: its return may end the run), with no `finally` to pass
    /// through, whose caller's positions are built (it ran here before its
    /// call).
    #[inline(always)]
    fn loop_returns(&self) -> bool {
        let n = self.frames.len();
        n > self.lite.loops.floor
            && self.frames[n - 1].handlers.is_empty()
            && matches!(self.lite.loops.fns.get(self.frames[n - 2].func as usize), Some(Some(_)))
    }

    /// A `Return` of `v` the runner makes (`loop_returns`): pop the top
    /// frame, hand `v` to its caller, and answer the caller's next
    /// position. Counts as a back-edge does: an entry that returned from a
    /// call got somewhere.
    #[inline(always)]
    fn loop_return_now(&mut self, v: Value) -> *const Op {
        let n = self.frames.len();
        let (func, base, ip, closure) = {
            let c = &self.frames[n - 2];
            (c.func, c.base, c.ip, c.closure)
        };
        let (ops, code) = match self.lite.loops.fns.get_mut(func as usize) {
            Some(Some(f)) => (f.ops.as_mut_ptr() as *const Op, f.code),
            _ => unreachable!("the caller's positions"),
        };
        self.pop_frame_fast(v, usize::MAX);
        self.maybe_gc();
        self.loop_frame_is(func, closure, code, ops, base);
        let t = &mut self.lite.loops;
        if t.fuel > 1 {
            t.fuel -= 1;
        }
        // SAFETY: `ip` is the position after the caller's call.
        unsafe { ops.add(ip) }
    }

    /// Whether the class `cv` has no field initializer to run on a new
    /// instance (`h_new`).
    #[inline]
    fn loop_class_fieldless(&self, cv: Value) -> bool {
        matches!(self.heap.get(cv.heap_index()), HeapObj::Class(c) if c.field_thunk.is_none())
    }

    /// [`Self::loop_return_now`] when the return is the runner's, else
    /// `None` with nothing changed: the dispatch loop's return.
    #[inline(always)]
    fn loop_return(&mut self, v: Value) -> Option<*const Op> {
        if !self.loop_returns() {
            return None;
        }
        Some(self.loop_return_now(v))
    }

    /// For the trace: the kinds of the operands of the instruction `at` of
    /// `fid`, in the top frame, that the runner left at (a property's
    /// holder and name, an element's holder and key, a callee).
    #[cold]
    #[inline(never)]
    fn loop_trace_operands(&self, fid: u32, at: &Instr) -> String {
        let base = self.frames[self.frames.len() - 1].base;
        let kind = |r: u16| -> String {
            let v = self.regs[base + r as usize];
            if !v.is_heap() {
                return self.type_of(v).to_string();
            }
            // The variant's name: the head of its debug form.
            struct Head(String);
            impl std::fmt::Write for Head {
                fn write_str(&mut self, s: &str) -> std::fmt::Result {
                    for ch in s.chars() {
                        if !ch.is_alphanumeric() {
                            return Err(std::fmt::Error);
                        }
                        self.0.push(ch);
                    }
                    Ok(())
                }
            }
            let mut h = Head(String::new());
            let _ = std::fmt::write(&mut h, format_args!("{:?}", self.heap.get(v.heap_index())));
            h.0
        };
        let name = |n: u32| self.func(fid as usize).string_constants.get(n as usize).map_or("?", |s| s.as_str());
        match *at {
            Instr::GetProp { obj, name: n, .. } | Instr::SetProp { obj, name: n, .. } | Instr::CallMethod { obj, name: n, .. } => {
                format!(" [{}.{}]", kind(obj), name(n))
            }
            Instr::GetIndex { obj, key, .. } | Instr::SetIndex { obj, key, .. } => format!(" [{}[{}]]", kind(obj), kind(key)),
            Instr::Add { a, b, .. } => format!(" [{} + {}]", kind(a), kind(b)),
            Instr::Call { callee, .. } => format!(" [{}()]", kind(callee)),
            Instr::CallWithThis { callee, this_v, .. } => format!(" [{}.call({})]", kind(callee), kind(this_v)),
            Instr::IterNext { iter, .. } => format!(" [{}]", kind(iter)),
            _ => String::new(),
        }
    }

    #[inline(never)]
    fn loop_run(&mut self, func_id: u32, base: usize, head: usize, code: &'p [Instr]) -> usize {
        self.lite_ensure_tables();
        let i = func_id as usize;
        let epoch = self.global_route_epoch;
        // A loop the runner gave back stays the dispatch loop's: its every
        // back-edge comes here until the table holds it, so this is first.
        if let Some(Some(f)) = self.lite.loops.fns.get_mut(i) {
            if f.code == code.as_ptr() as usize
                && f.route_epoch == epoch
                && f.strikes[head] >= MAX_STRIKES
            {
                // Counted once (the strikes then read `GONE`); with every
                // loop of the function gone, its back-edges stop asking.
                let all = if f.strikes[head] != GONE {
                    f.strikes[head] = GONE;
                    match f.heads.binary_search(&(head as u32)) {
                        Ok(_) => f.gone += 1,
                        Err(_) => f.open = true,
                    }
                    !f.open && f.gone as usize >= f.heads.len()
                } else {
                    false
                };
                let key = dead_key(func_id, head);
                if self.lite.loops.dead.is_empty() {
                    self.lite.loops.dead = vec![u64::MAX; DEAD_SLOTS];
                }
                self.lite.loops.dead[dead_slot(key)] = key;
                if all {
                    self.lite.loops.state[i] = ST_DEAD;
                }
                return head;
            }
        }
        // A getter can change global routes and re-enter this function.
        // Rebuilding its decoded ops would free the outer handler's cursor.
        // Stay in dispatch until the outer handler settles and leaves.
        if self.lite.loops.floor != 0 && self.lite.loops.route_epoch != epoch {
            return head;
        }
        // A collection due now is the dispatch loop's to run, and under the
        // collector's stress mode every back-edge is.
        if self.heap.gc_requested() || self.gc_stress || !self.loop_globals_env_ok() {
            return head;
        }
        self.lite.loops.fuse_ok = self.interp_fuse_ok();
        #[cfg(all(feature = "jit", target_arch = "x86_64"))]
        self.refresh_ci_pristine();
        let ops = self.loop_fn(func_id, code);
        let floor = self.frames.len();
        let closure = self.frames[floor - 1].closure;
        // An entry under a handler's call (program code a native ran) puts
        // back what the handlers of the entry above it go on with.
        let outer = {
            let t = &self.lite.loops;
            (t.code, t.ops, t.regs, t.closure, t.func, t.floor, t.fuel, t.stack_floor, t.route_epoch)
        };
        self.lite.loops.route_epoch = epoch;
        self.loop_frame_is(func_id, closure, code.as_ptr() as usize, ops, base);
        let trips = self.lite.loops.stack_trips;
        let vm = self as *mut Self as *mut c_void;
        // SAFETY: the frame's window is in the register file, which no
        // handler grows (a call's push is one that fits it); a function's
        // positions are one per position of its code, and every jump target
        // `decode` kept is one of them.
        let (left, iters) = unsafe {
            let t = &mut self.lite.loops;
            t.floor = floor;
            t.stack_floor = stack_ptr().saturating_sub(STACK_SLACK);
            t.entries += 1;
            let mut op = ops.add(head);
            let mut fuel = FUEL;
            let mut iters = 0u64;
            loop {
                // The frame the chain is in now: a call or a return moved it.
                let regs = self.lite.loops.regs as *mut u64;
                let s = ((*op).h)(vm, regs, op, fuel);
                iters += fuel - s.fuel;
                if s.next & LEAVE != 0 {
                    break (s.next, iters);
                }
                op = s.next as *const Op;
                fuel = s.fuel;
                if fuel == 0 {
                    // The budget's end: the collector's poll, as the
                    // dispatch loop makes one at every back-edge.
                    if self.heap.gc_requested() {
                        break (op as usize, iters);
                    }
                    fuel = FUEL;
                }
            }
        };
        // Where the chain left: a position of the function it is in now.
        let (threw, paused) = (left & THREW != 0, left & PAUSE != 0);
        let left = left & !(LEAVE | THREW | PAUSE);
        let ip = (left - self.lite.loops.ops) / std::mem::size_of::<Op>();
        let top = self.frames.len() - 1;
        let moved = top + 1 != floor
            || self.frames[top].func != func_id
            || self.frames[top].closure != closure
            || self.frames[top].base != base;
        if moved || threw {
            self.frames[top].ip = ip;
        }
        if !threw && !paused {
            if let Some(f) = &mut self.lite.loops.fns[i] {
                let n = &mut f.strikes[head];
                // `moved`: the entry left in a frame the handlers pushed.
                *n = match (iters, moved) {
                    (0, _) => n.saturating_add(2),
                    (1, _) | (2..=7, true) => n.saturating_add(1),
                    (2..=7, false) | (8..=15, true) => *n,
                    _ => n.saturating_sub(1),
                };
            }
        }
        if loop_runner_trace() && self.lite.loops.stack_trips != trips {
            eprintln!(
                "[loop] fn{i}: the handlers grew the native stack {} times: a hand-off was a call, not a jump",
                self.lite.loops.stack_trips - trips
            );
        }
        if loop_runner_trace() {
            let (fid, strikes) = (self.lite.loops.func, self.lite.loops.fns[i].as_ref().map_or(0, |f| f.strikes[head]));
            // SAFETY: `ip` is a position of the code the chain was in.
            let at = unsafe { &*(self.lite.loops.code as *const Instr).add(ip) };
            let what = self.loop_trace_operands(fid, at);
            if iters == 0 {
                eprintln!("[loop] fn{i} head {head}: left at {ip} before a back-edge (Some({at:?})), strike {strikes}, in fn{fid}{what}");
            } else {
                eprintln!("[loop] fn{i} head {head}: {iters} back-edges, left at {ip} (Some({at:?})), in fn{fid}{what}");
            }
        }
        {
            let t = &mut self.lite.loops;
            (t.code, t.ops, t.regs, t.closure, t.func, t.floor, t.fuel, t.stack_floor, t.route_epoch) = outer;
            t.upv_tag = 0;
        }
        if threw {
            LOOP_THROWN
        } else if moved {
            LOOP_FRAMES
        } else {
            ip
        }
    }

    /// The error behind [`LOOP_THROWN`].
    #[cold]
    #[inline(never)]
    pub(crate) fn loop_thrown(&mut self) -> Thrown {
        self.lite.loops.thrown.take().unwrap_or_else(|| Thrown(String::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_getter_can_change_routes_and_reenter_its_loop() {
        let src = r#"
implicitRoute = 42;
function collect(source) {
    var out = "";
    for (var i = 0; i < 1024; ++i) out += source[0];
    return out;
}
var hits = 0, nested;
collect("a");
var result = collect({get 0() {
    if (++hits === 513) {
        delete globalThis.implicitRoute;
        nested = collect("x");
    }
    return "z";
}});
console.log(hits, result === "z".repeat(1024), nested === "x".repeat(1024), typeof implicitRoute);
"#;
        let ast = crate::front::parse_auto(src).expect("parse");
        let program = crate::compile::compile_program(&ast, src).expect("compile");
        let mut vm = Vm::new(&program);
        #[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
        vm.set_jit_enabled(false);
        let epoch = vm.global_route_epoch;
        vm.run().expect("run");
        assert!(vm.global_route_epoch > epoch);
        assert_eq!(vm.output, ["1024 true true undefined"]);
    }

    #[test]
    fn global_shift_xor_truncation_and_indexed_append_observe_fallbacks() {
        let src = r#"
var state = 123;
var hits = 0;
function step() {
  state ^= state << 7;
  state ^= state >>> 19;
  if (state === -123) state ^= state >>> 32;
  state = (state + 0x7135) | 0;
}
function collect(source, size) {
  var out = "";
  for (var i = 0; i < 12; i++) {
    step();
    var offset = (((state >>> 0) / 4294967296) * size) | 0;
    out += source[offset];
  }
  return out;
}
var hash = 0;
for (var j = 0; j < 5000; j++) {
  if (j === 4100) state = {valueOf() { hits++; return -123; }};
  var src = j === 3077 ? {get 0(){ hits++; return "z"; }} : "abcdefgh";
  var s = collect(src, j === 3077 ? 0 : 8);
  hash = (Math.imul(hash, 33) ^ s.charCodeAt(2)) | 0;
}
console.log(hash, state, hits);
"#;
        let ast = crate::front::parse_auto(src).expect("parse");
        let program = crate::compile::compile_program(&ast, src).expect("compile");
        let mut vm = Vm::new(&program);
        #[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
        vm.set_jit_enabled(false);
        vm.run().expect("run");
        assert_eq!(vm.output, ["1497884273 941563386 14"]);
    }

    #[test]
    fn masked_add_keeps_coercion_order_and_exact_overflow() {
        let src = r#"
function sum(n) {
  var s = 2147483500, hits = 0, text = "", exact = 0;
  var lhs = {valueOf(){ hits = hits * 10 + 1; return 5; }};
  var rhs = {valueOf(){ hits = hits * 10 + 2; return 7; }};
  for (var i = 0; i < n; i++) {
    var x = i === 3100 ? lhs : i === 7000 ? "9" : i === 5017 ? 2147483600 : s;
    var y = i === 3100 ? rhs : i === 4500 ? 3.5 : i;
    var v = x + (y & 255);
    if (i === 5017) exact = v;
    if (i === 7000) text = v;
    s = (x + (y & 255)) | 0;
  }
  return [s, hits, text, exact].join(",");
}
console.log(sum(9000));
"#;
        let ast = crate::front::parse_auto(src).expect("parse");
        let program = crate::compile::compile_program(&ast, src).expect("compile");
        let mut vm = Vm::new(&program);
        #[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
        vm.set_jit_enabled(false);
        vm.run().expect("run");
        assert_eq!(vm.output, ["258972,2121,988,2147483753"]);
    }

    #[test]
    fn masked_branch_and_shift_xor_keep_coercions_and_imul_overrides() {
        let src = r#"
function mix(x, i) {
  let flags = 0;
  if ((i & 31) === 17) flags++;
  if ((i & 7) === 3 || (i & 3) === 1) flags += 2;
  let y = x ^ (x >>> 13);
  return ((Math.imul(y, 101) | 0) + flags) | 0;
}
let sum = 0, n = 0;
const old = Math.imul;
for (let i = 0; i < 18000; i++) {
  if (i === 6000) Math.imul = () => 4294967301.5;
  if (i === 9000) Math.imul = old;
  let v = i === 12000 ? { valueOf() { n++; return -2; } } : i;
  sum = (sum + mix(i === 11000 ? 4294967295 : ~i, v)) | 0;
}
console.log(sum, n);
"#;
        let ast = crate::front::parse_auto(src).expect("parse");
        let program = crate::compile::compile_program(&ast, src).expect("compile");
        let mut vm = Vm::new(&program);
        #[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
        vm.set_jit_enabled(false);
        vm.run().expect("run");
        assert_eq!(vm.output, ["1475388333 3"]);
    }

    #[test]
    fn global_indexes_and_captured_char_code_preserve_fallbacks() {
        // Exercise both subscript forms and change the array type. Calls must
        // use the function captured before offset restores the prototype.
        let src = r#"
var xs = [10,20,30], index = 1, text = "Az!", sum = 0;
function localRead(k) { var n=0; for(var j=0;j<4000;j++) n+=xs[k]; return n; }
console.log(localRead(2));
for(var i=0;i<10000;i++){
    if(i===2500) xs = new Uint8Array([0,42]);
    if(i===5000) xs = {0:0, get 1(){ return 12; }};
    if(i===7500) xs = [9,1];
    sum+=xs[index];
    sum+=text.charCodeAt(xs[0] & 1);
}
console.log(sum);
var old=String.prototype.charCodeAt, acc=0;
function offset(i){ if(i===4999) String.prototype.charCodeAt=old; return 0; }
for(var i=0;i<8000;i++){
    if(i===3000) String.prototype.charCodeAt=function(){return 777;};
    acc+=text.charCodeAt(offset(i));
}
console.log(acc);
var raw = 0;
for(var j=0;j<9999;j++) raw = (raw ^ (j & 1 ? 0xffffffff : 0x80000000)) >>> 0;
console.log(raw, (-1 >>> 0), (-2147483648 >>> 0));
"#;
        let ast = crate::front::parse_auto(src).expect("parse");
        let program = crate::compile::compile_program(&ast, src).expect("compile");
        let mut vm = Vm::new(&program);
        #[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
        vm.set_jit_enabled(false);
        vm.run().expect("run");
        assert_eq!(vm.output, ["120000", "980000", "1944000", "4294967295 4294967295 2147483648"]);
    }

    #[test]
    fn dataview_loop_uses_captured_getter_and_checks_bounds() {
        // Global argument loads keep [[Get]] separate from the call. The same
        // warmed site sees a different native, then the original getter again.
        let src = r#"
var proto = DataView.prototype, saved = proto.getUint16;
var dv = new DataView(new ArrayBuffer(4)), offset = 0, sum = 0;
dv.setUint32(0, 0x80fe0102);
for (var i = 0; i < 12000; i++) {
    if (i === 4000) proto.getUint16 = proto.getInt8;
    if (i === 8000) proto.getUint16 = saved;
    sum += dv.getUint16(offset, (i & 1) === 1);
}
console.log(sum);
function change() { proto.getUint16 = proto.getUint8; return 0; }
console.log(dv.getUint16(change()), dv.getUint16(offset));
proto.getUint16 = saved;
try {
    for (var j = 0; j < 6000; j++) {
        offset = j === 5000 ? 3 : 0;
        dv.getUint16(offset);
    }
} catch (e) { console.log(e.name, j); }
var words = [0, 2147483647, 2147483648, 4294967295], total = 0;
for (var k = 0; k < 12000; k++) {
    dv.setUint32(0, words[k & 3], (k & 4) === 0);
    total += dv.getUint32(0, (k & 4) === 0);
}
console.log(total);
"#;
        let ast = crate::front::parse_auto(src).expect("parse");
        let program = crate::compile::compile_program(&ast, src).expect("compile");
        let mut vm = Vm::new(&program);
        #[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
        vm.set_jit_enabled(false);
        vm.run().expect("run");
        assert_eq!(vm.output, ["392184000", "33022 128", "RangeError 5000", "25769803770000"]);
    }

    /// Loops through every kind of handler (arithmetic on Int32s and
    /// doubles, a script's globals, typed arrays, arrays, own and inherited
    /// properties, `length`, `charCodeAt` and `push`, `Math`, integer and
    /// string switches, a captured variable, DataView accessors, calls of a
    /// function and a method that take frames), each long enough to spend
    /// the runner's budget twice: the runner takes them and pushes the
    /// calls' frames itself, the program prints what Node prints for it,
    /// and in an optimized build no back-edge found the native stack grown,
    /// which is what a handler's call of the next not being a jump would
    /// show.
    #[test]
    fn handlers_chain_without_growing_the_stack() {
        let src = r#"
function arith(n) { var s = 0, d = 0.5; for (var i = 0; i < n; i++) { s = (s + i * 3 - (i >> 1)) | 0; d = d * 1.0001 + i / 7; if (i % 5 === 0) s ^= i; } return s + (d | 0); }
var g = 0; for (var gi = 0; gi < 10000; gi++) { g = (g + (gi & 7)) | 0; }
function typed(n) { var f = new Float64Array(64), k = new Int32Array(64), s = 0; for (var i = 0; i < n; i++) { f[i & 63] = f[(i + 1) & 63] + i; k[i & 63] = (k[(i + 3) & 63] + i) | 0; s = (s + k[i & 63]) | 0; } return s + (f[5] | 0); }
function arrays(n) { var a = [1, 2, 3, 4], s = 0; for (var i = 0; i < n; i++) { a[i & 3] = a[(i + 1) & 3] + 1; s = (s + a[i & 3] + a.length) | 0; } return s; }
function props(n) { var o = { x: 1, y: 2 }, p = Object.create({ z: 3 }), s = 0; for (var i = 0; i < n; i++) { o.x = o.y + (i & 1); s = (s + o.x + p.z) | 0; } return s; }
function strs(n) { var t = "hello world", a = [], s = 0; for (var i = 0; i < n; i++) { s = (s + t.charCodeAt(i % t.length)) | 0; if ((i & 255) === 0) a.push(i); } return s + a.length; }
function maths(n) { var s = 0; for (var i = 0; i < n; i++) { s = (Math.imul(s ^ i, 31) + Math.floor(i / 3)) | 0; } return s; }
function sw(n) { var s = 0, names = ["a", "b", "c", "d", "e", "f"]; for (var i = 0; i < n; i++) { switch (i & 7) { case 0: s += 1; break; case 1: s += 2; break; case 2: s += 3; break; case 3: s += 4; break; case 4: s += 5; break; default: s += 6; } switch (names[i % 6]) { case "a": s += 1; break; case "b": s += 2; break; case "c": s += 3; break; case "d": s += 4; break; case "e": s += 5; break; default: s += 7; } } return s; }
function clos(n) { var c = 0; return (function () { for (var i = 0; i < n; i++) { c = (c + i) | 0; } return c; })(); }
function dv(n) { var v = new DataView(new ArrayBuffer(16)), s = 0; for (var i = 0; i < n; i++) { v.setUint16(i & 7, i, (i & 1) === 0); s = (s + v.getUint8(i & 15) + v.getInt16(i & 7)) | 0; } return s; }
function inner(n) { var s = 0; for (var i = 0; i < n; i++) { s = (s + i * 3) | 0; } return s; }
class Box { constructor() { this.v = 1; } step(x) { var t = this.v; for (var i = 0; i < x; i++) { t = (t + i) | 0; } this.v = t & 1023; return t; } }
function calls(n) { var s = 0, b = new Box(); for (var i = 0; i < n; i++) { s = (s + inner(i & 7) + b.step(i & 3)) | 0; } return s; }
console.log([arith(10000), g, typed(10000), arrays(10000), props(10000), strs(10000), maths(10000), sw(10000), clos(10000), dv(10000), calls(10000)].join(","));
"#;
        let ast = crate::front::parse_auto(src).expect("parse");
        let program = crate::compile::compile_program(&ast, src).expect("compile");
        let mut vm = Vm::new(&program);
        #[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
        vm.set_jit_enabled(false);
        vm.run().expect("run");
        assert_eq!(
            vm.output,
            ["134775612,35000,-1537291438,16741666,55000,1014588,271319705,77912,49995000,24265399,5238420"]
        );
        if loop_runner_enabled() && vm.lite_entry_ok() && cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
            assert!(vm.lite.loops.entries >= 10, "the runner took the loops: {}", vm.lite.loops.entries);
            if loop_frames_enabled() {
                assert!(vm.lite.loops.pushes >= 10000, "the runner pushed the calls' frames: {}", vm.lite.loops.pushes);
            }
            #[cfg(not(debug_assertions))]
            assert_eq!(vm.lite.loops.stack_trips, 0, "a handler's call of the next handler was not a jump");
        }
    }
}
