#![allow(unused_imports)]
use super::index_walk::{concat_gap, IndexWalk};
use super::*;
use crate::bytecode::{Instr, Program, UpvalSource};
use crate::heap::{
    AsyncGenState, AsyncStateData, ClassData, GenState, Handler, Heap, HeapObj,
    PromiseState, PropAttr, ReactionPair, Reactions,
};
use crate::value::Value;

env_off_switch! {
    /// `ZIPP_NO_KERNEL_UPVALS=1`: a `map`/`filter`/`reduce` callback that
    /// captures a variable takes the per-element path again, as before the
    /// fused kernels read captured values (`Vm::kernel_upvals`).
    #[cfg(jit_native)]
    fn kernel_upvals_enabled() = "ZIPP_NO_KERNEL_UPVALS"
}

env_off_switch! {
    /// `ZIPP_NO_SCAN_KERNEL=1`: `find`/`findIndex`/`some`/`every` call their
    /// predicate per element, without the fused scan kernel.
    #[cfg(jit_native)]
    fn scan_kernel_enabled() = "ZIPP_NO_SCAN_KERNEL"
}

env_off_switch! {
    /// `ZIPP_NO_ARRAY_CB_LANE=1`: a callback method of a plain Array is found
    /// through `Vm::array_method`'s routing and dispatch, as before
    /// `Vm::array_cb_lane`.
    fn array_cb_lane_enabled() = "ZIPP_NO_ARRAY_CB_LANE"
}

env_off_switch! {
    /// `ZIPP_NO_ARR_MUTATE_DIRECT=1`: `Vm::array_mutate_fast` sends `shift`
    /// and `unshift` through `array_method`, and a captured call of either
    /// goes there too, as before.
    #[cfg(not(feature = "meter-only"))]
    fn arr_mutate_direct_enabled() = "ZIPP_NO_ARR_MUTATE_DIRECT"
}

env_off_switch! {
    /// Compare against the ordinary stable merge on native builds.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn int_sub_sort_enabled() = "ZIPP_NO_INT_SUB_SORT"
}

env_off_switch! {
    /// Use the buffered join routine even when there is nothing to concatenate.
    #[cfg(not(feature = "meter-only"))]
    fn short_array_join_enabled() = "ZIPP_NO_SHORT_ARRAY_JOIN"
}

env_off_switch! {
    /// Run the full reverse search even for a match at the explicit start.
    #[cfg(any(not(feature = "meter-only"), jit_native))]
    fn last_index_start_enabled() = "ZIPP_NO_LAST_INDEX_START"
}

env_off_switch! {
    /// Defer the one-element map read and result-slot fetch until needed.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn map_one_prefetch_enabled() = "ZIPP_NO_MAP_ONE_PREFETCH"
}

env_off_switch! {
    /// Send a callback method of a short Array to the driver of any length.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    fn short_cb_enabled() = "ZIPP_NO_SHORT_ARRAY_CB"
}

/// The longest Array `Vm::array_cb_short` runs itself.
#[cfg(all(jit_native, not(feature = "safe-sandbox")))]
pub(crate) const SHORT_CB: usize = 8;

/// The elements of short Arrays a callback is called for, one by one, while
/// it has no register entry, before the fused kernels take it back.
#[cfg(jit_native)]
const SHORT_CB_WARM: u16 = 4096;

/// A callback method under way: the elements before `at` were handled, of an
/// Array of `len` when it began.
#[derive(Clone, Copy)]
pub(crate) struct CbDone<'a> {
    at: usize,
    len: usize,
    /// What `map` or `filter` kept so far, or `reduce`'s accumulator.
    kept: &'a [Value],
}

/// A callback method `Vm::array_cb_lane` sends straight to its driver.
#[derive(Clone, Copy)]
pub(crate) enum CbLane {
    /// `find` / `findIndex` / `some` / `every`: `Vm::array_scan`.
    Scan(ScanKind),
    /// `map` / `filter` / `forEach`: `Vm::array_each`.
    Each(EachMode),
    /// `reduce` takes an optional initial value in place of a receiver.
    Reduce,
}

impl CbLane {
    /// The driver a method name asks for.
    #[inline]
    pub(crate) fn of(name: &str) -> Option<Self> {
        Some(match name {
            "map" => Self::Each(EachMode::Map),
            "filter" => Self::Each(EachMode::Filter),
            "forEach" => Self::Each(EachMode::ForEach),
            "reduce" => Self::Reduce,
            _ => Self::Scan(ScanKind::of(name)?),
        })
    }
}

/// Which predicate search `Vm::array_scan` runs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScanKind {
    /// `find`
    Find,
    /// `findIndex`
    Index,
    /// `some`
    Any,
    /// `every`
    All,
}

impl ScanKind {
    /// The search a method name asks for.
    #[inline]
    pub(crate) fn of(name: &str) -> Option<Self> {
        Some(match name {
            "find" => Self::Find,
            "findIndex" => Self::Index,
            "some" => Self::Any,
            "every" => Self::All,
            _ => return None,
        })
    }

    #[inline]
    fn name(self) -> &'static str {
        match self {
            Self::Find => "find",
            Self::Index => "findIndex",
            Self::Any => "some",
            Self::All => "every",
        }
    }

    /// The answer that ends the search at element `v` of index `i`, whose
    /// predicate result was truthy (`t`) or not.
    #[inline]
    fn hit(self, t: bool, v: Value, i: usize) -> Option<Value> {
        match self {
            Self::Find if t => Some(v),
            Self::Index if t => Some(Value::int(i as i32)),
            Self::Any if t => Some(Value::bool(true)),
            Self::All if !t => Some(Value::bool(false)),
            _ => None,
        }
    }

    /// The answer when no element ended it.
    #[inline]
    fn rest(self) -> Value {
        match self {
            Self::Find => Value::UNDEFINED,
            Self::Index => Value::int(-1),
            Self::Any => Value::bool(false),
            Self::All => Value::bool(true),
        }
    }
}

/// Arrays nested in one join in the ordinary engine. The hardened profile
/// allows 4 by default and lets the host move it
/// (`SandboxCaps::array_stringify_depth`).
#[cfg(not(feature = "safe-sandbox"))]
const MAX_ARRAY_STRINGIFY_DEPTH: usize = 1_024;

/// Compare two WTF-8 strings by UTF-16 code units (IsLessThan's order). The
/// shared prefix is skipped bytewise; from the code point where they first
/// differ, the units decide — so an astral character's lead surrogate orders
/// below U+E000..U+FFFF, and a lone surrogate by its own unit value.
fn wtf8_code_unit_cmp(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    let Some(i) = a.iter().zip(b).position(|(x, y)| x != y) else {
        return a.len().cmp(&b.len());
    };
    if a[i] < 0x80 && b[i] < 0x80 {
        return a[i].cmp(&b[i]);
    }
    // Back up to the start of the code point holding the first difference;
    // the prefix is shared, so it starts at the same offset in both.
    let mut j = i;
    while j > 0 && (a[j] & 0xC0) == 0x80 {
        j -= 1;
    }
    crate::heap::wtf8_units_iter(&a[j..]).cmp(crate::heap::wtf8_units_iter(&b[j..]))
}

/// Pure numeric callbacks with a single arithmetic operation. Shape
/// recognition below admits only the exact compiler output, and every operand
/// miss falls back to the ordinary callback frame before doing any work.
#[cfg(not(jit_native))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NumericCallback {
    MapAdd(i32),
    MapAddInt(i32),
    MapMul(i32),
    FilterRemainder(i32, i32),
    ReduceAdd,
}

#[cfg(not(jit_native))]
impl NumericCallback {
    #[cfg(feature = "instrument")]
    #[inline(always)]
    const fn steps(self) -> i64 {
        match self {
            Self::MapAdd(_) | Self::MapMul(_) => 3,
            Self::FilterRemainder(..) => 5,
            Self::MapAddInt(_) | Self::ReduceAdd => 2,
        }
    }

    #[inline(always)]
    const fn registers(self) -> usize {
        match self {
            Self::MapAdd(_) | Self::MapAddInt(_) | Self::MapMul(_) => 4,
            Self::FilterRemainder(..) | Self::ReduceAdd => 5,
        }
    }
}

#[cfg(not(jit_native))]
fn exact_numeric_callback_proto(
    proto: &crate::bytecode::FuncProto,
) -> Option<NumericCallback> {
    use NumericCallback::*;
    if !proto.upvalues.is_empty()
        || proto.rest_reg.is_some()
        || proto.arguments_reg.is_some()
        || proto.is_generator
        || proto.is_async
        || !proto.non_constructable
        || !proto.lexical_this
        || !proto.simple_params
    {
        return None;
    }
    // Reject extra locals even when the emitted instructions match. The frame
    // and meter checks below assume exactly the canonical register window.
    let plan = match (proto.param_count, proto.length, proto.code.as_slice()) {
        // The compiler folds subtraction of an integer into AddInt.
        (1, 1, [Instr::AddInt { dst: 2, a: 1, imm, upd: false }, Instr::Return { src: 2 }]) => {
            MapAddInt(*imm)
        }
        (1, 1, [Instr::LoadInt { dst: 3, val }, op, Instr::Return { src: 2 }]) => match op {
            Instr::Add { dst: 2, a: 1, b: 3 } => MapAdd(*val),
            Instr::Mul { dst: 2, a: 1, b: 3 } => MapMul(*val),
            _ => return None,
        },
        (1, 1, [
            Instr::LoadInt { dst: 3, val: divisor },
            Instr::Mod { dst: 2, a: 1, b: 3 },
            Instr::LoadInt { dst: 3, val: remainder },
            Instr::Eq { dst: 4, a: 2, b: 3 },
            Instr::Return { src: 4 },
        ]) if *divisor > 0 => FilterRemainder(*divisor, *remainder),
        (2, 2, [Instr::Add { dst: 3, a: 1, b: 2 }, Instr::Return { src: 3 }]) => ReduceAdd,
        _ => return None,
    };
    (proto.reg_count as usize == plan.registers()).then_some(plan)
}

#[cfg(all(test, not(jit_native)))]
mod array_numeric_callback_shape_tests {
    use super::*;

    fn callback_proto(source: &str) -> crate::bytecode::FuncProto {
        let ast = crate::front::parse_auto(source).expect("callback source parses");
        let program =
            crate::compile::compile_main_program(&ast, source).expect("callback source compiles");
        program
            .functions
            .last()
            .expect("nested callback proto")
            .clone()
    }

    #[test]
    fn exact_numeric_callback_classifier_is_fail_closed() {
        for (source, plan) in [
            ("let callback = x => x + 17;", NumericCallback::MapAdd(17)),
            ("let callback = x => x - 4;", NumericCallback::MapAddInt(-4)),
            ("let callback = x => x % 7 === 4;", NumericCallback::FilterRemainder(7, 4)),
            (
                "let callback = x => x * 2;",
                NumericCallback::MapMul(2),
            ),
            (
                "let callback = x => x % 3 === 0;",
                NumericCallback::FilterRemainder(3, 0),
            ),
            (
                "let callback = (p, c) => p + c;",
                NumericCallback::ReduceAdd,
            ),
        ] {
            assert_eq!(
                exact_numeric_callback_proto(&callback_proto(source)), Some(plan),
                "should admit {source}"
            );
        }

        for source in [
            "let callback = x => 2 * x;",
            "let callback = x => { var unused; return x * 2; };",
            "let callback = (x, unused) => x * 2;",
            "let callback = function (x) { return x * 2; };",
            "let callback = (x = 1) => x * 2;",
            "let factor = 2; let callback = x => x * factor;",
            "let callback = async x => x * 2;",
            "let callback = x => 0 === x % 3;",
            "let callback = x => x % 3 == 0;",
            "let callback = (p, c) => c + p;",
            "let callback = (p, c, index) => p + c;",
            "let callback = x => x % 0 === 0;",
        ] {
            assert!(
                exact_numeric_callback_proto(&callback_proto(source)).is_none(),
                "should reject {source}"
            );
        }
    }

    #[test]
    fn direct_numeric_callback_ends_a_preceding_tail_reuse_streak() {
        let source = "";
        let ast = crate::front::parse_auto(source).expect("empty source parses");
        let program =
            crate::compile::compile_main_program(&ast, source).expect("empty source compiles");
        let mut vm = Vm::new(&program);

        // Model a callback reached from a frame installed by `try_tail_reuse`.
        // Seed enough frame/register backing storage that the direct callback
        // is admitted without an unrelated capacity-growth fallback.
        vm.frames.reserve(1);
        vm.regs.resize(5, Value::UNDEFINED);
        vm.regs.truncate(0);
        for (plan, a, b, expected) in [
            (
                NumericCallback::MapAdd(1),
                Value::int(i32::MAX),
                Value::UNDEFINED,
                Value::num(2147483648.0),
            ),
            (
                NumericCallback::MapAddInt(-1),
                Value::num(0.5),
                Value::UNDEFINED,
                Value::num(-0.5),
            ),
            (
                NumericCallback::ReduceAdd,
                Value::num(-0.0),
                Value::num(-0.0),
                Value::num(-0.0),
            ),
            (
                NumericCallback::MapMul(2),
                Value::int(7),
                Value::UNDEFINED,
                Value::int(14),
            ),
            (
                NumericCallback::ReduceAdd,
                Value::int(5),
                Value::int(7),
                Value::int(12),
            ),
        ] {
            vm.tail_reuse_streak = MAX_TAIL_REUSE_STREAK;
            assert_eq!(vm.try_numeric_callback(plan, a, b), Some(expected));
            assert_eq!(
                vm.tail_reuse_streak, 0,
                "an elided callback return must act like pop_frame_with"
            );
        }
    }
}

/// What `Vm::scan_kernel_run` left `find`/`findIndex`/`some`/`every`.
#[cfg(jit_native)]
enum ScanRun {
    /// The method's result: the predicate stopped, or it ran over every
    /// element without stopping.
    Answer(Value),
    /// The per-element loop goes on from this index (0: no kernel ran).
    From(usize),
}

/// Half-open bounds shared by dense, sparse and generic array searches.
/// Only an omitted fromIndex defaults to the last element on a reverse scan.
/// Keep the bounds in i64 until a dense store or a u32 array length is known.
fn search_range(len: i64, from: Option<i64>, reverse: bool) -> std::ops::Range<i64> {
    let Some(n) = from else { return 0..len };
    let at = if n < 0 { len + n } else { n.min(len) };
    if reverse {
        0..(at + 1).clamp(0, len)
    } else {
        at.max(0)..len
    }
}

/// Units of native work for each element an array's `join` spells.
const JOIN_UNITS: u64 = 4;

impl<'p> Vm<'p> {
    /// `find`/`findIndex`/`some`/`every` (`name`) on Array `idx` with
    /// predicate `cb`: its scan kernel over the elements while each result
    /// is a Bool short of the one that answers (`compile_scan_kernel`), when
    /// `cb` is eligible, there is no `thisArg` and no index overlay. The
    /// predicate runs no code that could change the array, so the elements
    /// are read in place.
    #[cfg(jit_native)]
    fn scan_kernel_run(&mut self, name: &str, idx: u32, cb: Value, this_arg: Value, len: usize) -> ScanRun {
        if !scan_kernel_enabled()
            || !this_arg.is_undefined()
            || !self.jit_fused_ok()
            || self.jit_recurse_depth != 0
            || !cb.is_heap()
            || len == 0
            || len > i32::MAX as usize
            || !matches!(
                self.heap.get(idx),
                HeapObj::Array(items) if items.first().is_some_and(|v| v.is_number())
            )
            || self.arr_props.contains_key(&idx)
        {
            return ScanRun::From(0);
        }
        let Some((fid, ups)) = self.heap.as_callable(cb.heap_index()) else {
            return ScanRun::From(0);
        };
        let Some((upv, n_up)) = self.kernel_upvals(ups) else {
            return ScanRun::From(0);
        };
        let proto: *const crate::bytecode::FuncProto = self.func(fid as usize);
        // SAFETY: program functions are immutable during execution (as the
        // map/filter drivers).
        let proto_ref = unsafe { &*proto };
        // The array (3rd) parameter and `arguments` would see the receiver.
        if proto_ref.param_count >= 3 || proto_ref.arguments_reg.is_some() {
            return ScanRun::From(0);
        }
        let stop_on = name != "every";
        let Some(entry) = self.jit.scan_kernel(fid, proto_ref, stop_on) else {
            return ScanRun::From(0);
        };
        let upv_base = crate::codegen::kernel_upv_base(proto_ref);
        let win = self.regs.len();
        if self.regs_would_overflow(win + upv_base + n_up) {
            return ScanRun::From(0);
        }
        self.regs.resize(win + upv_base + n_up, Value::UNDEFINED);
        for (k, &v) in upv[..n_up].iter().enumerate() {
            self.regs[win + upv_base + k] = v;
        }
        let (elems, n) = match self.heap.get(idx) {
            HeapObj::Array(items) => (items.as_ptr() as *const u64, items.len().min(len)),
            _ => (std::ptr::null(), 0),
        };
        let mut status: u64 = 2;
        let mut reached = 0usize;
        if n != 0 {
            let window_ptr = unsafe { self.regs.as_mut_ptr().add(win) } as *mut u64;
            // SAFETY: `entry` is a scan kernel of this callback's code; the
            // window holds its registers and captured values; `elems` points
            // at `n` live elements that nothing moves while the call-free
            // kernel runs.
            #[cfg(target_arch = "aarch64")]
let kernel = |a0: *mut u64, a1: *const u64, a2: usize, a3: *mut u64| -> usize { #[allow(unused_unsafe)] unsafe { crate::codegen::a64::enter(entry as usize, [a0 as u64, a1 as u64, a2 as u64, a3 as u64, 0, 0, 0]) as usize } };
#[cfg(not(target_arch = "aarch64"))]
let kernel: extern "efiapi" fn(*mut u64, *const u64, usize, *mut u64) -> usize =
                unsafe { core::mem::transmute(entry) };
            reached = kernel(window_ptr, elems, n, &mut status);
        }
        self.regs.truncate(win);
        match status {
            0 => ScanRun::Answer(match name {
                "find" => match self.heap.get(idx) {
                    HeapObj::Array(items) => items[reached],
                    _ => Value::UNDEFINED,
                },
                "findIndex" => Value::int(reached as i32),
                "some" => Value::bool(true),
                _ => Value::bool(false),
            }),
            1 if n == len => ScanRun::Answer(match name {
                "find" => Value::UNDEFINED,
                "findIndex" => Value::int(-1),
                "some" => Value::bool(false),
                _ => Value::bool(true),
            }),
            1 => ScanRun::From(n),
            _ => ScanRun::From(reached),
        }
    }

    /// The values of a fused kernel callback's captured cells (`ups`), which
    /// its driver stores past the callback's registers
    /// (`codegen::kernel_upv_base`): the kernel body reads them and runs
    /// nothing that could assign one. `None` (the per-element path) for more
    /// than eight, or for one still in its temporal dead zone, whose read
    /// throws.
    #[cfg(jit_native)]
    fn kernel_upvals(&self, ups: Option<&crate::heap::Upvals>) -> Option<([Value; 8], usize)> {
        let Some(ups) = ups else {
            return Some(([Value::UNDEFINED; 8], 0));
        };
        if ups.len() > 8 || !kernel_upvals_enabled() && !ups.is_empty() {
            return None;
        }
        let mut out = [Value::UNDEFINED; 8];
        match ups {
            crate::heap::Upvals::Vals { len, vals } => {
                let n = *len as usize;
                out[..n].copy_from_slice(&vals[..n]);
                Some((out, n))
            }
            _ => {
                let cells = ups.as_cells()?;
                for (slot, &cell) in out.iter_mut().zip(cells) {
                    let v = self.heap.cell_get(cell);
                    if v.is_uninitialized() {
                        return None;
                    }
                    *slot = v;
                }
                Some((out, cells.len()))
            }
        }
    }

    /// Recognise one exact, capture-free arrow callback.  Requiring both the
    /// immutable proto metadata and the live callable's empty upvalue vector
    /// keeps this fail-closed for defaults/rest/arguments/eval, generators,
    /// async functions, ordinary functions, and capturing closures.
    #[cfg(not(jit_native))]
    fn numeric_callback_fid(&self, cb: Value) -> Option<u32> {
        if !cb.is_heap() {
            return None;
        }
        let (fid, live_upvalues) = self.heap.as_callable(cb.heap_index())?;
        if live_upvalues.is_some_and(|u| !u.is_empty()) {
            return None;
        }
        Some(fid)
    }

    #[cfg(not(jit_native))]
    fn numeric_callback_plan(&self, cb: Value) -> Option<NumericCallback> {
        exact_numeric_callback_proto(self.func(self.numeric_callback_fid(cb)? as usize))
    }

    /// A Promise reaction has just one argument. The same pure arrow bodies
    /// as array callbacks need no frame here either. Missing operands (e.g.
    /// the second parameter of an addition) decline before charging any work.
    #[cfg(not(jit_native))]
    pub(super) fn try_unary_numeric_callback(
        &mut self,
        cb: Value,
        arg: Value,
        previous: &mut Option<(u32, NumericCallback)>,
    ) -> Option<Value> {
        if !arg.is_number()
            || self.pending_eval_frame
            || !self.pending_new_target.is_undefined()
            || !self.realm_global_objs.is_empty()
        {
            return None;
        }
        // Only the immutable bytecode check is shared. Each live callback
        // must still be callable with no captures and pay its own meter cost.
        let fid = self.numeric_callback_fid(cb)?;
        let plan = match *previous {
            Some((id, plan)) if id == fid => plan,
            _ => {
                let plan = exact_numeric_callback_proto(self.func(fid as usize))?;
                *previous = Some((fid, plan));
                plan
            }
        };
        self.try_numeric_callback(plan, arg, Value::UNDEFINED)
    }

    /// Evaluate an admitted callback for already-numeric operands.  A finite
    /// meter must be able to pay for the COMPLETE tiny body before it runs; if
    /// not, the caller enters the real frame, which preserves the exact opcode
    /// at which exhaustion occurs.  Ordinary tracing/abort instrumentation also
    /// uses the real frame so it retains one trace row and abort poll per op.
    #[cfg(not(jit_native))]
    #[inline(always)]
    fn try_numeric_callback(
        &mut self,
        plan: NumericCallback,
        a: Value,
        b: Value,
    ) -> Option<Value> {
        // A real callback would reject at these boundaries before executing its
        // first opcode.  Also require its register window to fit the current
        // allocation: otherwise the ordinary call must get the chance to grow
        // (and memory-preflight) that storage.  After one fallback grows it,
        // later numeric elements may use the direct path.
        let needed = self.regs.len().checked_add(plan.registers())?;
        if self.frames.len() >= MAX_FRAMES
            || self.reentry_exhausted()
            // A real callback would push and later pop one Frame.  If that
            // push would grow the retained frame Vec, let the ordinary path do
            // it so heap accounting and a tight memory ceiling stay identical;
            // later elements can use the direct path once capacity exists.
            || self.frames.len() == self.frames.capacity()
            || needed > self.regs.capacity()
        {
            return None;
        }
        if !a.is_number() || (plan == NumericCallback::ReduceAdd && !b.is_number()) {
            return None;
        }

        #[cfg(all(feature = "instrument", not(feature = "meter-only")))]
        if self.instr_rec.is_some() {
            return None;
        }
        #[cfg(feature = "meter-only")]
        if let Some(rec) = self.instr_rec.as_ref() {
            let steps = plan.steps();
            if rec.exhaustion.is_some() || rec.remaining_now(self.meter_hot()) < steps {
                return None;
            }
        }

        // Both operands are proven Numbers. Keep exact integer additions
        // tagged, and widen on overflow or for a floating-point operand.
        let add = |rhs: Value| {
            if a.is_int() && rhs.is_int() {
                if let Some(sum) = a.as_int().checked_add(rhs.as_int()) {
                    return Value::int(sum);
                }
            }
            Value::num(a.as_number_f64() + rhs.as_number_f64())
        };
        let result = match plan {
            NumericCallback::MapAdd(n) | NumericCallback::MapAddInt(n) => add(Value::int(n)),
            NumericCallback::ReduceAdd => add(b),
            NumericCallback::MapMul(n) => Value::num(a.as_number_f64() * n as f64),
            NumericCallback::FilterRemainder(divisor, remainder) => {
                Value::bool(if a.is_int() {
                    a.as_int() % divisor == remainder
                } else {
                    a.as_number_f64() % divisor as f64 == remainder as f64
                })
            }
        };
        #[cfg(feature = "instrument")]
        self.charge_steps(plan.steps());
        // The real callback would return through `pop_frame_with`, ending any
        // preceding proper-tail-call reuse streak.  The direct callback must
        // preserve that safety state even though it elides the frame and pop.
        self.tail_reuse_streak = 0;
        Some(result)
    }

    /// [`Vm::with_array_stringify_guard`] with the receiver rooted: an
    /// element's `toString` can drop the last other reference to the array.
    fn with_rooted_stringify_guard<F>(
        &mut self,
        idx: u32,
        stringify: F,
    ) -> Result<Option<Value>, Thrown>
    where
        F: FnOnce(&mut Self) -> Result<Option<Value>, Thrown>,
    {
        self.with_host_roots(&[Value::heap(idx)], |vm| vm.with_array_stringify_guard(idx, stringify))
    }

    /// Run an Array join/toString/toLocaleString operation with a shared active
    /// path. Self/mutual recursion contributes an empty element (the established
    /// Array join behaviour), while a deep acyclic graph fails before exhausting
    /// the native or WebAssembly stack. The closure guarantees cleanup on every
    /// ordinary error path.
    fn with_array_stringify_guard<F>(
        &mut self,
        idx: u32,
        stringify: F,
    ) -> Result<Option<Value>, Thrown>
    where
        F: FnOnce(&mut Self) -> Result<Option<Value>, Thrown>,
    {
        if !self.enter_array_stringify(idx)? {
            return Ok(Some(Value::heap(crate::heap::INTERN_EMPTY)));
        }
        let result = stringify(self);
        let popped = self.array_stringify_active.pop();
        debug_assert_eq!(popped, Some(idx));
        result
    }

    /// [`Vm::with_array_stringify_guard`]'s entry, out of the generic body:
    /// `false` when `idx` is already being stringified (its element reads as
    /// empty), else `idx` pushed onto the active path after the depth and
    /// allocation checks.
    #[inline(never)]
    fn enter_array_stringify(&mut self, idx: u32) -> Result<bool, Thrown> {
        if self.array_stringify_active.contains(&idx) {
            return Ok(false);
        }
        #[cfg(feature = "safe-sandbox")]
        let max_depth = self.sandbox_caps.array_stringify_depth;
        #[cfg(not(feature = "safe-sandbox"))]
        let max_depth = MAX_ARRAY_STRINGIFY_DEPTH;
        if self.array_stringify_active.len() >= max_depth {
            return Err(Thrown::from_static(
                "RangeError: array stringification nesting limit exceeded",
            ));
        }
        self.array_stringify_active
            .try_reserve(1)
            .map_err(|_| Thrown::from_static("RangeError: array stringification allocation failed"))?;
        self.array_stringify_active.push(idx);
        Ok(true)
    }

    /// Admit `additional` more bytes onto a guest-visible join buffer: the
    /// string byte cap, the host heap ceiling, a fallible reservation. The
    /// WTF-8 twin of `append_guest_string`'s checks.
    pub(crate) fn reserve_guest_wtf8(
        &mut self,
        out: &mut Vec<u8>,
        additional: usize,
    ) -> Result<(), Thrown> {
        let total = out
            .len()
            .checked_add(additional)
            .filter(|&n| n <= MAX_STRING_BYTES)
            .ok_or_else(|| Thrown::from_static("RangeError: Invalid string length"))?;
        #[cfg(feature = "instrument")]
        self.instrument_preflight_builder_growth(total, additional)
            .map_err(|message| Thrown(message.into()))?;
        #[cfg(not(feature = "instrument"))]
        let _ = total;
        out.try_reserve(additional)
            .map_err(|_| Thrown::from_static("RangeError: string allocation failed"))
    }

    /// ToString(v) as WTF-8 bytes, lone surrogates intact. A string is copied
    /// as stored; an object goes through ToPrimitive first, so a `toString`
    /// returning a lone surrogate keeps it. `to_js_string` decodes to a Rust
    /// `String`, which turns each surrogate half into U+FFFD.
    pub(crate) fn to_wtf8_string(&mut self, v: Value) -> Result<Vec<u8>, Thrown> {
        let p = if self.is_object_value(v) {
            self.to_primitive_string(v)?
        } else {
            v
        };
        if p.is_heap() && self.heap.is_str_like(p.heap_index()) {
            return Ok(self
                .heap
                .str_wtf8_cow(p.heap_index())
                .map(|c| c.into_owned())
                .unwrap_or_default());
        }
        Ok(self.to_js_string(p)?.into_bytes())
    }

    /// Allocate a finished WTF-8 buffer (a join, or any builder that kept
    /// lone surrogates) as a string value.
    pub(crate) fn alloc_wtf8_str(&mut self, out: Vec<u8>) -> Value {
        Value::heap(self.heap.alloc_js(crate::heap::JsStr::from_wtf8(out)))
    }

    /// The interpreter's `arr.m(…)` for the methods compiled code calls
    /// directly ([`Self::array_mutate_fast`], [`Self::array_read_fast`]), past
    /// the builtin call chain the interpreter otherwise takes for them: the
    /// arguments copied out of the registers (which keep them rooted), the
    /// same declines, the same arms. `None` for any other method, or a
    /// decline, having done nothing. Out of line, as the loop's other
    /// receiver-kind leaves are.
    ///
    /// Only in a VM whose JIT is off (`ZIPP_NOJIT`, and every large program,
    /// which runs interpreted): with it on, the sites taken here before their
    /// function compiled left the compiled `shift`/`unshift` a third slower
    /// (32 -> 48 ns), the route below being what the compiler plans from.
    #[cfg(not(feature = "meter-only"))]
    #[inline(never)]
    pub(crate) fn interp_array_lane(
        &mut self,
        recv: Value,
        key: &str,
        base: usize,
        arg_base: u16,
        argc: u16,
    ) -> Option<Value> {
        let op = super::helpers_misc::arr_mutate_op(key, argc);
        let memo = match op {
            Some(_) => 0,
            None => super::helpers_misc::arr_lane_memo(key, argc)?,
        };
        if argc > 8 {
            return None;
        }
        let mut buf = [Value::UNDEFINED; 8];
        for (k, slot) in buf.iter_mut().enumerate().take(argc as usize) {
            *slot = self.get_arg(base, arg_base + k as u16);
        }
        let args = &buf[..argc as usize];
        match op {
            Some(op) => self.array_mutate_fast(recv, op, args),
            None => self.array_read_fast(recv, memo, args),
        }
    }

    /// The Array methods called past the builtin call chain
    /// (`jit_method_builtin_fallback` / `try_builtin_method` /
    /// `dispatch_builtin_method_inner`), by compiled code (`jit_str_method`'s
    /// Array half) and the interpreter (`interp_array_lane`): `memo` is the
    /// method's intrinsic-memo slot ([`super::helpers_misc::arr_lane_memo`]).
    /// `array_method` runs directly for a plain array of the main realm (no
    /// own named property, %Array.prototype% its prototype, no indexed
    /// property on the prototypes for a hole to read through, the default
    /// species for `slice`/`concat`) when the method is still the boot
    /// intrinsic and no argument can run user code: a search element of any
    /// kind (compared, never coerced), a number or `undefined` for every
    /// position, for `concat` primitives or plain arrays, and for `join` a
    /// string separator over primitive elements. `None`, having done nothing,
    /// otherwise: the caller takes the chain.
    #[cfg(not(feature = "meter-only"))]
    pub(crate) fn array_read_fast(&mut self, recv: Value, memo: u8, args: &[Value]) -> Option<Value> {
        let name = super::helpers_misc::arr_lane_name(memo)?;
        if !recv.is_heap() || !self.realm_global_objs.is_empty() {
            return None;
        }
        let idx = recv.heap_index();
        #[cfg(jit_native)]
        if name == "slice" {
            if let Some(v) = super::helpers_misc::arr_slice_of(self, idx, args) {
                return Some(v);
            }
        }
        if !matches!(self.heap.get(idx), HeapObj::Array(_))
            || self.array_proto_has_index
            || self.proto_of.contains_key(&idx)
            || self.arr_props.contains_key(&idx)
            || self.arguments_objs.contains_key(&idx)
        {
            return None;
        }
        if !self.array_memo_is_intrinsic(memo as usize, name) {
            return None;
        }
        if name == "join" && crate::vm::array_join_fast_enabled() {
            if self.array_is_virtual(idx) {
                return None;
            }
            // No separator bytes are needed for zero or one element. Its
            // ToString still precedes any element read, so only skip it for
            // undefined and primitive strings. Keep conversions, throws and
            // larger joins on their existing paths.
            if short_array_join_enabled() {
                let HeapObj::Array(items) = self.heap.get(idx) else { return None };
                if items.len() <= 1 {
                    let sep = args.first().copied().unwrap_or(Value::UNDEFINED);
                    if sep != Value::UNDEFINED
                        && !(sep.is_heap() && self.heap.is_str_like(sep.heap_index()))
                    {
                        return None;
                    }
                    let v = items.first().copied().unwrap_or(Value::UNDEFINED);
                    if v.is_nullish() || v.is_hole() {
                        return Some(Value::heap(crate::heap::INTERN_EMPTY));
                    }
                    if v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::Str(_)) {
                        return Some(v);
                    }
                }
            }
            return self.array_join_dense_fast(idx, args);
        }
        let numeric = |v: &Value| v.is_number() || *v == Value::UNDEFINED;
        let ok = match name {
            "indexOf" | "includes" | "lastIndexOf" => {
                if self.array_is_virtual(idx) {
                    return None;
                }
                return self.array_search_dense(idx, name, args);
            }
            "at" => args.iter().all(numeric),
            "slice" => args.iter().all(numeric) && self.array_species_is_default(recv),
            // A separator ToString'd without code, and elements whose
            // ToString runs none: primitives only (a hole reads `undefined`
            // here, as no prototype holds an index). A Symbol element
            // throws, having done nothing, and the chain then throws it.
            "join" => {
                args.iter().all(|a| *a == Value::UNDEFINED || (a.is_heap() && self.heap.is_str_like(a.heap_index())))
                    && match self.heap.get(idx) {
                        HeapObj::Array(items) => items.iter().all(|v| !self.is_object_value(*v)),
                        _ => false,
                    }
            }
            _ => {
                self.array_species_is_default(recv)
                    && args.iter().all(|a| {
                        !a.is_heap() || self.heap.is_str_like(a.heap_index()) || self.array_spreadable_by_default(*a)
                    })
            }
        };
        if !ok {
            return None;
        }
        if name == "slice" {
            if let Some(v) = self.array_slice_dense(idx, args) {
                return Some(v);
            }
        }
        match self.array_method(idx, name, args) {
            Ok(Some(v)) => Some(v),
            _ => None,
        }
    }

    /// Single-pass dense `Array.prototype.join` for plain non-virtual arrays
    /// (`array_read_fast` already proved default prototype, no `arr_props`, no
    /// indexed prototype properties, single realm, and intrinsic `join`).
    /// Accumulates into a 128-byte stack buffer first (zero heap allocation
    /// for `<= 23B` ASCII) and spills once into a pooled `Vec<u8>` without
    /// re-scanning earlier elements. Returns `None` with zero side effects on
    /// any non-trivial separator/element, surrogate seam, or size/budget limit.
    #[cfg(not(feature = "meter-only"))]
    fn array_join_dense_fast(&mut self, idx: u32, args: &[Value]) -> Option<Value> {
        let sep_arg = args.first().copied().unwrap_or(Value::UNDEFINED);
        let (sep_idx, sep_bytes_len, sep_units, sep_ascii, sep_has_sur) =
            if sep_arg == Value::UNDEFINED {
                (None, 1usize, 1usize, true, false)
            } else if sep_arg.is_heap() {
                let si = sep_arg.heap_index();
                match self.heap.get(si) {
                    HeapObj::Str(js) if js.is_wellformed() => {
                        let b = js.as_bytes();
                        let ascii = js.is_ascii();
                        let has_sur = !ascii && js.has_surrogate();
                        (Some(si), b.len(), js.units(), ascii, has_sur)
                    }
                    _ => return None,
                }
            } else {
                return None;
            };

        let len = match self.heap.get(idx) {
            HeapObj::Array(items) => items.len(),
            _ => return None,
        };
        if len == 0 {
            return Some(Value::heap(crate::heap::INTERN_EMPTY));
        }
        if len == 1 {
            let v = match self.heap.get(idx) {
                HeapObj::Array(items) => items[0],
                _ => return None,
            };
            if v.is_nullish() || v.is_hole() {
                return Some(Value::heap(crate::heap::INTERN_EMPTY));
            }
            if v.is_heap() {
                return matches!(self.heap.get(v.heap_index()), HeapObj::Str(_)).then_some(v);
            }
            if v.is_int() {
                let (buf, start) = super::coerce::fmt_i32_buf(v.as_int());
                let s = &buf[start..];
                if s.len() == 1 {
                    return Some(Value::heap(s[0] as u32));
                }
                self.preflight_guest_string_size(s.len()).ok()?;
                let js = crate::heap::JsStr::from_ascii_slice(s);
                return Some(Value::heap(self.heap.alloc_str_settled_packed_ascii(js)));
            }
            if v.is_bool() {
                let s: &[u8] = if v.as_bool() { b"true" } else { b"false" };
                self.preflight_guest_string_size(s.len()).ok()?;
                let js = crate::heap::JsStr::from_ascii_slice(s);
                return Some(Value::heap(self.heap.alloc_str_settled_packed_ascii(js)));
            }
            return None;
        }

        let _ = self.charge_native_work((len as u64).saturating_mul(JOIN_UNITS));
        const STACK_CAP: usize = 128;
        let mut stack = [0u8; STACK_CAP];
        let mut stack_len = 0usize;
        let mut total_units = 0usize;
        let mut all_ascii = sep_ascii;
        let mut has_sur = sep_has_sur;
        let mut spill_k: Option<usize> = None;

        {
            let sep: &[u8] = match sep_idx {
                None => b",",
                Some(si) => match self.heap.get(si) {
                    HeapObj::Str(js) => js.as_bytes(),
                    _ => return None,
                },
            };
            let HeapObj::Array(items) = self.heap.get(idx) else {
                return None;
            };
            for (k, &v) in items.iter().enumerate() {
                let add_sep = if k != 0 { sep_bytes_len } else { 0 };
                let mut int_buf = [0u8; 16];
                let (elem, e_units, e_ascii, e_sur): (&[u8], usize, bool, bool) =
                    if v.is_nullish() || v.is_hole() {
                        (&[], 0, true, false)
                    } else if v.is_heap() {
                        match self.heap.get(v.heap_index()) {
                            HeapObj::Str(js) if js.is_wellformed() => {
                                let b = js.as_bytes();
                                let ascii = js.is_ascii();
                                let sur = !ascii && js.has_surrogate();
                                (b, js.units(), ascii, sur)
                            }
                            _ => return None,
                        }
                    } else if v.is_int() {
                        let (b, start) = super::coerce::fmt_i32_buf(v.as_int());
                        let slen = b.len() - start;
                        int_buf[..slen].copy_from_slice(&b[start..]);
                        (&int_buf[..slen], slen, true, false)
                    } else if v.is_bool() {
                        if v.as_bool() {
                            (b"true", 4, true, false)
                        } else {
                            (b"false", 5, true, false)
                        }
                    } else {
                        return None;
                    };
                let add_total = add_sep + elem.len();
                if stack_len + add_total > STACK_CAP {
                    spill_k = Some(k);
                    break;
                }
                if add_sep != 0 {
                    stack[stack_len..stack_len + add_sep].copy_from_slice(sep);
                    stack_len += add_sep;
                    total_units += sep_units;
                }
                if !elem.is_empty() {
                    stack[stack_len..stack_len + elem.len()].copy_from_slice(elem);
                    stack_len += elem.len();
                    total_units += e_units;
                    all_ascii &= e_ascii;
                    has_sur |= e_sur;
                }
            }
        }

        let Some(k_spill) = spill_k else {
            if stack_len == 0 {
                return Some(Value::heap(crate::heap::INTERN_EMPTY));
            }
            if stack_len == 1 && all_ascii {
                return Some(Value::heap(stack[0] as u32));
            }
            self.preflight_guest_string_size(stack_len).ok()?;
            if all_ascii && stack_len <= crate::heap::STR_INLINE_CAP {
                let js = crate::heap::JsStr::from_ascii_slice(&stack[..stack_len]);
                return Some(Value::heap(self.heap.alloc_str_settled_packed_ascii(js)));
            }
            let mut out = self.heap.take_byte_buf(stack_len);
            out.extend_from_slice(&stack[..stack_len]);
            let js = crate::heap::JsStr::from_utf8_known(out, total_units, all_ascii, has_sur);
            return Some(Value::heap(self.heap.alloc_str_settled(js)));
        };

        let avg = if k_spill > 0 {
            (stack_len / k_spill).max(4)
        } else {
            32
        };
        let est = stack_len
            .saturating_add(avg.saturating_mul(len - k_spill))
            .max(256)
            .min(self.heap.string_room(0));
        if self.preflight_guest_string_size(est).is_err() {
            return None;
        }
        let mut out: Vec<u8> = if est <= crate::heap::BYTE_POOL_MAX_CAP {
            self.heap.take_byte_buf(est)
        } else {
            let mut v = Vec::new();
            if v.try_reserve(est).is_err() {
                return None;
            }
            v
        };
        out.extend_from_slice(&stack[..stack_len]);

        let mut ok = true;
        {
            let sep: &[u8] = match sep_idx {
                None => b",",
                Some(si) => match self.heap.get(si) {
                    HeapObj::Str(js) => js.as_bytes(),
                    _ => {
                        ok = false;
                        b""
                    }
                },
            };
            if ok {
                if let HeapObj::Array(items) = self.heap.get(idx) {
                    for (offset, &v) in items[k_spill..].iter().enumerate() {
                        let k = k_spill + offset;
                        let add_sep = if k != 0 { sep_bytes_len } else { 0 };
                        let mut int_buf = [0u8; 16];
                        let (elem, e_units, e_ascii, e_sur): (&[u8], usize, bool, bool) =
                            if v.is_nullish() || v.is_hole() {
                                (&[], 0, true, false)
                            } else if v.is_heap() {
                                match self.heap.get(v.heap_index()) {
                                    HeapObj::Str(js) if js.is_wellformed() => {
                                        let b = js.as_bytes();
                                        let ascii = js.is_ascii();
                                        let sur = !ascii && !has_sur && b.iter().any(|&c| c >= 0xF0);
                                        (b, js.units(), ascii, sur)
                                    }
                                    _ => {
                                        ok = false;
                                        break;
                                    }
                                }
                            } else if v.is_int() {
                                let (b, start) = super::coerce::fmt_i32_buf(v.as_int());
                                let slen = b.len() - start;
                                int_buf[..slen].copy_from_slice(&b[start..]);
                                (&int_buf[..slen], slen, true, false)
                            } else if v.is_bool() {
                                if v.as_bool() {
                                    (b"true", 4, true, false)
                                } else {
                                    (b"false", 5, true, false)
                                }
                            } else {
                                ok = false;
                                break;
                            };
                        // (The sum of two string lengths does not overflow.)
                        if !crate::heap::text_fits(&mut out, add_sep + elem.len(), self.heap.string_room(0)) {
                            ok = false;
                            break;
                        }
                        if add_sep != 0 {
                            out.extend_from_slice(sep);
                            total_units += sep_units;
                        }
                        if !elem.is_empty() {
                            out.extend_from_slice(elem);
                            total_units += e_units;
                            all_ascii &= e_ascii;
                            has_sur |= e_sur;
                        }
                    }
                } else {
                    ok = false;
                }
            }
        }

        if !ok || self.preflight_guest_string_size(out.len()).is_err() {
            self.heap.return_byte_buf(out);
            return None;
        }
        let js = crate::heap::JsStr::from_utf8_known(out, total_units, all_ascii, has_sur);
        Some(Value::heap(self.heap.alloc_str_settled(js)))
    }

    /// The dense mutators called past the builtin call chain, by compiled
    /// code (`jit_array_mutate`) and the interpreter (`interp_array_lane`):
    /// `op` is [`super::helpers_misc::arr_mutate_op`]'s. `array_method`'s
    /// dense arm (`splice`'s through [`Self::array_splice_dense`]), or
    /// `None`, having done nothing, wherever the chain could do anything else
    /// or the arm could run user code: not a plain Array, the method shadowed
    /// or replaced, any side table (attribute overrides, frozen, sealed,
    /// non-extensible), an arguments object, a virtual or non-writable
    /// length, an indexed or replaced prototype, a second realm, for
    /// `splice` a start or count that is not a Number or `undefined`
    /// (ToIntegerOrInfinity would run `valueOf`) or a non-default species,
    /// and for `fill` such a start or end. With those excluded the arm cannot
    /// throw, so an error is a decline before any effect too.
    #[cfg(not(feature = "meter-only"))]
    pub(crate) fn array_mutate_fast(&mut self, arr: Value, op: u8, args: &[Value]) -> Option<Value> {
        // The method's name and its intrinsic-memo slot (`builtins::arr_memo_id`'s
        // numbering, asserted in `arr_mutate_memo_tests`): a match of the name
        // against thirty memoised ones was a call per compiled `splice`.
        let (name, memo) = match op {
            0 => ("shift", 6),
            1 => ("unshift", 19),
            2 => ("splice", 18),
            3 => ("reverse", 17),
            4 => ("fill", 21),
            _ => return None,
        };
        if !arr.is_heap() {
            return None;
        }
        let idx = arr.heap_index();
        if !matches!(self.heap.get(idx), HeapObj::Array(_)) {
            return None;
        }
        if !self.realm_global_objs.is_empty()
            || self.arr_props.contains_key(&idx)
            || self.array_js_len.contains_key(&idx)
            || self.array_length_nonwritable.contains(&idx)
            || self.array_proto_has_index
            || self.proto_of.contains_key(&idx)
            || self.arguments_objs.contains_key(&idx)
            || !self.array_memo_is_intrinsic(memo, name)
        {
            return None;
        }
        if op == 2 {
            if !args.iter().take(2).all(|a| a.is_number() || *a == Value::UNDEFINED)
                || !self.array_species_is_default(arr)
            {
                return None;
            }
            let removed = self.array_splice_dense(idx, args);
            #[cfg(jit_native)]
            if removed.is_some() {
                self.heap.repair_arr_mirror(idx);
            }
            return removed;
        }
        // `fill(value, start, end)`: the positions' ToIntegerOrInfinity.
        if op == 4 && !args.iter().skip(1).all(|a| a.is_number() || *a == Value::UNDEFINED) {
            return None;
        }
        // `shift` and `unshift` are `array_method`'s dense arms, written out:
        // every question it asks of the name before them (a non-Array or
        // virtual receiver, a frozen, sealed or non-extensible one, a fixed
        // length, a side table, an indexed or replaced
        // prototype) is declined above. A parser's tag stack is unshifted and
        // shifted once an element.
        //
        // The store was changed through `get_mut`, which drops the array's
        // mirror entry, and compiled code reads elements, the length and the
        // prototype's methods of an array through that entry: with it gone
        // the next `stack[0]` or `stack.unshift` after every shift went to
        // its slow path to settle it again. The declines above are the
        // conditions an entry is settled under (`settle_arr_mirror_after_store`),
        // so it is settled here.
        if op == 0 && arr_mutate_direct_enabled() {
            self.charge_array_move(idx);
            let value = match self.heap.get_mut(idx) {
                HeapObj::Array(items) if !items.is_empty() => match items.remove(0) {
                    // No prototype has an index to answer for it.
                    v if v.is_hole() => Value::UNDEFINED,
                    v => v,
                },
                _ => Value::UNDEFINED,
            };
            // Shifting can remove the old last index (and move holes).
            self.heap.bump_version(idx);
            #[cfg(jit_native)]
            self.heap.repair_arr_mirror(idx);
            return Some(value);
        }
        if op == 1 && arr_mutate_direct_enabled() {
            self.charge_array_move(idx);
            // Nursery barrier (see `push`).
            for &a in args {
                self.heap.write_barrier_val(idx, a);
            }
            let len = match self.heap.get_mut(idx) {
                HeapObj::Array(items) => {
                    if let [one] = args {
                        items.insert(0, *one);
                    } else {
                        items.splice(0..0, args.iter().copied());
                    }
                    items.len()
                }
                _ => return None,
            };
            self.heap.bump_version(idx);
            #[cfg(jit_native)]
            self.heap.repair_arr_mirror(idx);
            return Some(len_value(len));
        }
        match self.array_method(idx, name, args) {
            Ok(Some(v)) => Some(v),
            _ => None,
        }
    }

    /// Search a plain dense store without running user code. The caller has
    /// excluded indexed overlays and inherited elements. Decline before any
    /// potentially observable fromIndex coercion.
    #[cfg(any(not(feature = "meter-only"), jit_native))]
    #[inline]
    pub(crate) fn array_search_dense(&mut self, idx: u32, name: &str, args: &[Value]) -> Option<Value> {
        let HeapObj::Array(items) = self.heap.get(idx) else {
            return None;
        };
        let reverse = name == "lastIndexOf";
        let from = match args.get(1).copied() {
            None => None,
            Some(v) if v.is_undefined() => Some(0),
            Some(v) if v.is_int() => {
                let i = v.as_int();
                // Stack searches often hit at their logical top, before
                // the end of the backing array. Only this first slot can
                // prove the answer without comparing intervening values.
                if reverse && i >= 0 && last_index_start_enabled() {
                    let target = args[0];
                    if (target.is_heap() || target.is_int())
                        && items.get(i as usize).is_some_and(|item| item.bits() == target.bits())
                    {
                        return Some(v);
                    }
                }
                Some(i64::from(i))
            }
            // Rust's saturating cast truncates, sends NaN to zero and clamps
            // either infinity beyond the largest array length.
            Some(v) if v.is_double() => Some(v.as_f64() as i64),
            Some(v) if v.is_null() || v.is_bool()
                || (v.is_heap() && self.heap.is_str_like(v.heap_index())) =>
            {
                Some(self.to_number(v).ok()? as i64)
            }
            _ => return None,
        };
        let bounds = search_range(items.len() as i64, from, reverse);
        let start = bounds.start as usize;
        let slice = &items[start..bounds.end as usize];
        let target = args.first().copied().unwrap_or(Value::UNDEFINED);
        let (found, read) = self.search_slice(slice, start, name, target);
        // (A spent budget is terminal: the next instruction reports it.)
        let _ = self.charge_native_work(read as u64);
        Some(found)
    }

    /// The caller has proved that each hole in this range is absent. Returns
    /// the answer and how many elements were read for it.
    #[inline]
    fn search_slice(&self, slice: &[Value], start: usize, name: &str, target: Value) -> (Value, usize) {
        if name == "includes" {
            // A hole reads as undefined. Other keys use SameValueZero,
            // including NaN.
            let pos = if target.is_undefined() {
                slice.iter().position(|v| v.is_undefined() || v.is_hole())
            } else {
                super::collections::svz_position(&self.heap, slice, target)
            };
            return (Value::bool(pos.is_some()), pos.unwrap_or(slice.len()));
        }
        let reverse = name == "lastIndexOf";
        match super::collections::strict_eq_position(&self.heap, slice, target, reverse) {
            Some(p) => (len_value(p + start), if reverse { slice.len() - p } else { p }),
            None => (Value::int(-1), slice.len()),
        }
    }

    /// `slice(start, end)` of the plain dense array `idx`, its positions
    /// Numbers or `undefined`, when its range is hole-free: the dense arm's
    /// copy, past `array_method`'s gates and its second species proof. The
    /// caller (`array_read_fast`) has proved what the gates would: no side
    /// table, the default species, no indexed or replaced prototype, the
    /// intrinsic method. `None`, having done nothing, for a virtual length or
    /// a hole in the range (read through the prototype by the dense arm).
    #[cfg(not(feature = "meter-only"))]
    pub(crate) fn array_slice_dense(&mut self, idx: u32, args: &[Value]) -> Option<Value> {
        if self.array_is_virtual(idx) {
            return None;
        }
        let HeapObj::Array(items) = self.heap.get(idx) else {
            return None;
        };
        let len = items.len() as f64;
        // ToIntegerOrInfinity of a Number (or the default for `undefined`),
        // then the relative clamp, in f64 so ±Infinity saturate.
        let pos = |v: Option<&Value>, dflt: f64| match v {
            Some(v) if *v != Value::UNDEFINED => {
                let f = v.as_f64();
                let t = if f.is_nan() { 0.0 } else { f.trunc() };
                if t < 0.0 {
                    (len + t).max(0.0)
                } else {
                    t.min(len)
                }
            }
            _ => dflt,
        };
        let start = pos(args.first(), 0.0) as usize;
        let end = pos(args.get(1), len) as usize;
        let count = items.len();
        let slice_len = end.saturating_sub(start);
        // (A refusal is terminal: the caller's own path reports it.)
        if self.admit_bulk(slice_len, std::mem::size_of::<Value>()).is_err() {
            return None;
        }
        if slice_len <= super::helpers_misc::SHORT_LIST && self.native_callee_realm.is_none() && self.obj_realm.is_empty() {
            let HeapObj::Array(items) = self.heap.get(idx) else { return None };
            let mut few = [Value::UNDEFINED; super::helpers_misc::SHORT_LIST];
            let few = &mut few[..slice_len];
            few.copy_from_slice(&items[start..start + slice_len]);
            if Value::any_hole(few) {
                return None;
            }
            return Some(super::helpers_misc::rest_array(&mut self.heap, true, few));
        }
        // Full slices can clone directly into a recycled array. A foreign
        // callee still needs alloc_array_current_realm to install its prototype.
        #[cfg(not(target_arch = "wasm32"))]
        if start == 0 && end == count && self.native_callee_realm.is_none() {
            return self.heap.clone_dense_array_pooled(idx).map(Value::heap);
        }
        let HeapObj::Array(items) = self.heap.get(idx) else {
            return None;
        };
        if slice_len > 0 && Value::any_hole(&items[start..end]) {
            return None;
        }
        let mut out = if slice_len > 0 {
            self.heap.take_arr_buf(slice_len)
        } else {
            Vec::new()
        };
        if slice_len > 0 {
            if let HeapObj::Array(items) = self.heap.get(idx) {
                out.extend_from_slice(&items[start..end]);
            }
        }
        Some(self.alloc_array_current_realm(out))
    }

    /// `splice(start, deleteCount, ...items)` of the plain dense array `idx`
    /// whose start and count are Numbers or `undefined` (at least the start
    /// is given): the dense arm's mutation and result, past `array_method`'s
    /// gates and its second species proof. The caller (`array_mutate_fast`)
    /// has proved what the gates would (no side table, a writable and
    /// non-virtual length, no indexed or replaced prototype, the default
    /// species, the intrinsic method), so nothing here can run code or throw.
    /// A pure removal drains, an equal-count replacement overwrites in place,
    /// and only a resize takes `Vec::splice`.
    #[cfg(not(feature = "meter-only"))]
    pub(crate) fn array_splice_dense(&mut self, idx: u32, args: &[Value]) -> Option<Value> {
        let len = match self.heap.get(idx) {
            HeapObj::Array(items) => items.len(),
            _ => return None,
        };
        // ToIntegerOrInfinity of a Number (`undefined` is 0), in f64 so
        // ±Infinity saturate.
        let int = |v: Value| {
            if v == Value::UNDEFINED {
                0.0
            } else {
                let f = v.as_f64();
                if f.is_nan() {
                    0.0
                } else {
                    f.trunc()
                }
            }
        };
        let lenf = len as f64;
        let s = int(*args.first()?);
        let start = if s < 0.0 { (lenf + s).max(0.0) } else { s.min(lenf) } as usize;
        let del = match args.get(1) {
            None => len - start,
            Some(&d) => int(d).clamp(0.0, (len - start) as f64) as usize,
        };
        let insert = args.get(2..).unwrap_or(&[]);
        if self.admit_splice(idx, len - start - del, del, insert.len()).is_err() {
            return None;
        }
        for &v in insert {
            self.heap.write_barrier_val(idx, v);
        }
        let mut removed = if del > 0 {
            self.heap.take_arr_buf(del)
        } else {
            Vec::new()
        };
        match self.heap.get_mut(idx) {
            HeapObj::Array(items) => {
                let end = start + del;
                if insert.is_empty() {
                    removed.extend(items.drain(start..end));
                } else if insert.len() == del {
                    removed.extend_from_slice(&items[start..end]);
                    items[start..end].copy_from_slice(insert);
                } else {
                    removed.extend_from_slice(&items[start..end]);
                    items.splice(start..end, insert.iter().copied());
                }
            }
            _ => return None,
        };
        self.heap.bump_version(idx); // length/contents changed
        Some(self.alloc_array_current_realm(removed))
    }

    /// Shared driver for `map`/`filter`/`forEach` (callback args = [element,
    /// index]). Uses the native callback fast path when the callback is a
    /// compiled non-capturing function: a single reused register window, a direct
    /// native call per element. Falls back to `call_value` per element otherwise.
    /// The window is always released (truncate) before returning — including on a
    /// callback error — so a thrown callback never leaks register slots.
    pub(crate) fn array_each(
        &mut self,
        idx: u32,
        cb: Value,
        mode: EachMode,
        this_arg: Value,
    ) -> Result<Option<Value>, Thrown> {
        self.array_each_inner(idx, cb, mode, this_arg, false, false, None)
    }

    pub(crate) fn array_each_plain<const SHORT_EXIT: bool>(
        &mut self,
        idx: u32,
        cb: Value,
        mode: EachMode,
        this_arg: Value,
    ) -> Result<Option<Value>, Thrown> {
        let plain = crate::vm::array_cb_fast_path_enabled();
        #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
        if plain
            && matches!(mode, EachMode::Map)
            && self.heap.arr_mirror_len_fast(idx) == Some(1)
        {
            // Read from the same live mirror as the length check. Only the
            // non-observable species proof and D3 guards may use this copy.
            // Warm the output slot without reserving it across the callback.
            let first = if map_one_prefetch_enabled() {
                if !SHORT_EXIT {
                    self.heap.prefetch_ready_array();
                }
                self.heap.arr_mirror_get_fast(idx, 0)
            } else {
                None
            };
            if self.array_species_proto_is_default() {
                // A compiled D3 entry also proves the callback is callable.
                let _gc = self.gc_lock_guard();
                let mut deopted = false;
                if let Some(value) = self.map_one_d3(idx, cb, this_arg, first, &mut deopted) {
                    // Only the proven length-exit caller can discard the array.
                    // A callback can grow its input. If it did, or the mirror
                    // went stale, publish its result without replaying the call.
                    if SHORT_EXIT && self.heap.arr_mirror_len_fast(idx) == Some(1) {
                        return Ok(Some(Value::UNDEFINED));
                    }
                    return Ok(Some(Value::heap(self.heap.alloc_array_single_thin(value))));
                }
                drop(_gc);
                return self.array_each_inner(idx, cb, mode, this_arg, true, deopted, None);
            }
        }
        self.array_each_inner(idx, cb, mode, this_arg, plain, false, None)
    }

    /// A callback method of plain Array `idx`, of at most [`SHORT_CB`]
    /// elements, over a callback with a register entry (`d3_cb_target`): a
    /// loop of those calls, without the fused kernel, the buffer, the window
    /// and the roots the drivers of any length set up (the callback of a
    /// `some` over three elements was a fifth of its time). An element that
    /// cannot go that way sends the rest to those drivers. `None`: nothing
    /// ran, and they do it all. `second` is `reduce`'s seed, or `thisArg`.
    /// The answer is `jit_array_callback`'s, in a register: a `Result` goes
    /// through memory, written in parts and read whole.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    #[inline]
    pub(crate) fn array_cb_short(
        &mut self,
        idx: u32,
        lane: CbLane,
        cb: Value,
        second: Option<Value>,
    ) -> Option<u64> {
        let len = self.heap.arr_mirror_len_fast(idx).filter(|&n| n <= SHORT_CB)?;
        if !cb.is_heap() || !short_cb_enabled() || self.native_callee_realm.is_some() {
            return None;
        }
        let fid = self.heap.hot_mirror_of(cb.heap_index()).fid;
        if len == 0 {
            // Nothing to call, but only a function may be asked to.
            if fid >= crate::heap::FID_MIRROR_FUNC_MAX {
                return None;
            }
            return Some(
                match lane {
                    CbLane::Scan(kind) => kind.rest(),
                    CbLane::Each(EachMode::ForEach) => Value::UNDEFINED,
                    CbLane::Each(_) if self.array_species_proto_is_default() => {
                        Value::heap(self.heap.alloc_array_ready(&[])?)
                    }
                    CbLane::Each(_) => return None,
                    CbLane::Reduce => second?,
                }
                .bits(),
            );
        }
        if self.jit.d3_table.get(fid as usize).is_none_or(|&e| e == 0) {
            return None;
        }
        let (bridge, entry, cb_idx) = self.d3_cb_target(cb)?;
        // `map` and `filter` make their result before the first call, by a
        // species lookup nothing can observe here.
        if matches!(lane, CbLane::Each(EachMode::Map | EachMode::Filter)) && !self.array_species_proto_is_default() {
            return None;
        }
        let reduce = matches!(lane, CbLane::Reduce);
        let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
        let recv = Value::heap(idx);
        let mut kept = [Value::UNDEFINED; SHORT_CB];
        let (mut n, mut at) = (0usize, 0usize);
        let this_bits = if reduce { Value::UNDEFINED } else { second.unwrap_or(Value::UNDEFINED) }.bits();
        if reduce {
            n = 1;
            kept[0] = match second {
                Some(seed) => seed,
                None => {
                    at = 1;
                    self.heap.arr_mirror_get_fast(idx, 0)?
                }
            };
        }
        let gc = self.gc_lock_guard();
        while at < len {
            let Some(v) = self.array_live_element(idx, at).filter(|_| !self.heap.gc_requested()) else { break };
            let i = Value::int(at as i32).bits();
            let r = if reduce {
                bridge(entry, vm_ptr, this_bits, cb_idx, kept[0].bits(), v.bits(), i)
            } else {
                bridge(entry, vm_ptr, this_bits, cb_idx, v.bits(), i, recv.bits())
            };
            if r == crate::codegen::SELF_CALL_DEOPT {
                break;
            }
            let r = Value::from_bits(r);
            match lane {
                CbLane::Reduce => kept[0] = r,
                CbLane::Each(EachMode::ForEach) => {}
                CbLane::Each(EachMode::Map) => {
                    kept[at & (SHORT_CB - 1)] = r;
                    n = at + 1;
                }
                CbLane::Each(EachMode::Filter) => {
                    kept[n & (SHORT_CB - 1)] = v;
                    n += self.truthy(r) as usize;
                }
                CbLane::Scan(kind) => {
                    if let Some(answer) = kind.hit(self.truthy(r), v, at) {
                        return Some(answer.bits());
                    }
                }
            }
            at += 1;
        }
        let kept = &kept[..n.min(SHORT_CB)];
        if at < len {
            drop(gc);
            return Some(self.array_cb_rest(idx, lane, cb, this_bits, CbDone { at, len, kept }));
        }
        let answer = match lane {
            CbLane::Reduce => kept[0],
            CbLane::Each(EachMode::ForEach) => Value::UNDEFINED,
            CbLane::Each(_) => {
                let ready = if n <= crate::heap::READY_ARRAY_CAP { self.heap.alloc_array_ready(kept) } else { None };
                Value::heap(ready.unwrap_or_else(|| {
                    let out = self.heap.take_arr_from_slice(kept);
                    self.heap.alloc_array_settled(out)
                }))
            }
            CbLane::Scan(kind) => kind.rest(),
        };
        Some(answer.bits())
    }

    /// Whether a fused kernel may run `cb` over an Array of `len`. Making one
    /// ready costs more than a register entry's calls over a short Array, and
    /// a callback only ever fused is never called, so it never gets that
    /// entry: over short Arrays it is called until it has one, or has had
    /// [`SHORT_CB_WARM`] elements.
    #[cfg(jit_native)]
    fn cb_kernel_ok(&mut self, cb: Value, len: usize) -> bool {
        #[cfg(not(feature = "safe-sandbox"))]
        if len <= SHORT_CB && short_cb_enabled() && cb.is_heap() {
            let fid = self.heap.hot_mirror_of(cb.heap_index()).fid;
            let seen = &mut self.short_cb_warm[(fid & 255) as usize];
            if *seen < SHORT_CB_WARM && self.jit.d3_table.get(fid as usize).is_none_or(|&e| e == 0) {
                *seen += len as u16;
                return false;
            }
        }
        let _ = (cb, len);
        true
    }

    /// The elements `array_cb_short` left.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    #[cold]
    #[inline(never)]
    fn array_cb_rest(
        &mut self,
        idx: u32,
        lane: CbLane,
        cb: Value,
        this_bits: u64,
        done: CbDone,
    ) -> u64 {
        let this_arg = Value::from_bits(this_bits);
        let answer = match lane {
            CbLane::Reduce => self.array_reduce(idx, &[cb], Some(done)),
            CbLane::Scan(kind) => self.array_scan(idx, kind, &[cb, this_arg], Some(done)),
            CbLane::Each(mode) => self.array_each_inner(idx, cb, mode, this_arg, true, true, Some(done)),
        };
        match answer {
            Ok(v) => v.expect("a callback method under way answers").bits(),
            Err(t) => self.jit_thrown_to_sentinel(t),
        }
    }

    /// Return the single mapped element. The caller holds the GC lock and
    /// proved a one-element default-species map.
    #[cfg(jit_native)]
    #[inline(always)]
    fn map_one_d3(
        &mut self,
        idx: u32,
        cb: Value,
        this_arg: Value,
        first: Option<Value>,
        deopted: &mut bool,
    ) -> Option<Value> {
        if self.native_callee_realm.is_some() || !crate::vm::array_arm_plain_fast_enabled() {
            return None;
        }
        let (bridge, entry, cb_idx) = self.d3_cb_target(cb)?;
        let elem = first.or_else(|| self.array_live_element(idx, 0))?;
        let bits = bridge(
            entry,
            self as *mut Vm as *mut core::ffi::c_void,
            this_arg.bits(),
            cb_idx,
            elem.bits(),
            Value::int(0).bits(),
            Value::heap(idx).bits(),
        );
        if bits == crate::codegen::SELF_CALL_DEOPT {
            *deopted = true;
            return None;
        }
        Some(Value::from_bits(bits))
    }

    fn array_each_inner(
        &mut self,
        idx: u32,
        cb: Value,
        mode: EachMode,
        this_arg: Value,
        plain_proto: bool,
        _map_one_deopted: bool,
        done: Option<CbDone>,
    ) -> Result<Option<Value>, Thrown> {
        // IsCallable(callback) precedes iteration: map/filter/forEach on an EMPTY
        // array with a non-callable callback must still throw TypeError.
        if !self.is_callable(cb) {
            let m = match mode {
                EachMode::Map => "map",
                EachMode::Filter => "filter",
                EachMode::ForEach => "forEach",
            };
            return Err(Thrown::join3("TypeError: ", &*m, " callback is not a function"));
        }
        // `out` (and, on the native-kernel path, the snapshot) hold values not
        // reachable from the GC roots: the lock covers this driver's own work
        // (the kernels, the species target's defines, the result's
        // allocation). Each callback runs with it released, the working set
        // rooted first (`callback_roots` below, `Vm::gc_unlock`).
        let _gc = self.gc_lock_guard();
        // The interpreter tail reads every element live below, and the call-free
        // fused kernels below borrow the dense `HeapObj::Array` slice directly
        // under `_gc`. Only the initial length is captured here (no throwaway
        // `array_snapshot` clone). The callback-family routing gate admits only a
        // real, non-overlaid, non-virtual Array. Holes are handled live.
        let snapshot_len = match (done, self.heap.get(idx)) {
            (Some(d), _) => d.len,
            (None, HeapObj::Array(items)) => items.len(),
            _ => 0,
        };
        // The receiver passed to the callback as its 3rd argument.
        let receiver = Value::heap(idx);
        // Preserve the generic path's map result bound and incremental
        // filter allocation for exceptionally large sparse inputs.
        if (usize::BITS > 32 && snapshot_len > i32::MAX as usize)
            || (snapshot_len > MAX_EAGER_ITER_RESULT && self.array_has_holes(idx))
        {
            let name = match mode {
                EachMode::Map => "map",
                EachMode::Filter => "filter",
                EachMode::ForEach => "forEach",
            };
            drop(_gc);
            return self.array_like_iterate(receiver, name, &[cb, this_arg]);
        }
        // map/filter step 5: ArraySpeciesCreate(O, len | 0) runs BEFORE the first
        // callback, so the `constructor`/@@species Gets and the species
        // constructor observe the array as it was; each result element is then
        // defined on the target as it is produced. Ordinary arrays AND clean
        // 1-hop ctor-less `Array` subclasses (e.g. DOM `NodeList`) both stay on
        // the dense `out` Vec + `d3_cb_target` fast path (since
        // `CreateDataPropertyOrThrow` on a fresh Array never observes inherited
        // accessors on `Sub.prototype`); only arbitrary custom species yield a
        // pre-allocated `species_target`.
        let (species_target, species_sub_proto) = match mode {
            // `array_cb_short` proved the default species when it began.
            _ if done.is_some() => (None, None),
            EachMode::ForEach => (None, None),
            EachMode::Map | EachMode::Filter => {
                let slen = if matches!(mode, EachMode::Map) {
                    snapshot_len as u64
                } else {
                    0
                };
                let default_species = if plain_proto {
                    self.array_species_proto_is_default()
                } else {
                    self.array_species_is_default(receiver)
                };
                if default_species {
                    (None, None)
                } else if !plain_proto {
                    if let Some(sp) = self.array_clean_subclass_species_proto(receiver, slen) {
                        (None, Some(sp))
                    } else {
                        (self.array_species_create(receiver, slen)?, None)
                    }
                } else {
                    (self.array_species_create(receiver, slen)?, None)
                }
            }
        };
        // ArrayCreate uses the builtin's realm, except for a clean subclass
        // whose result inherits from the subclass prototype.
        let finish = |vm: &mut Vm, out| {
            if matches!(mode, EachMode::ForEach) {
                return Value::UNDEFINED;
            }
            if let Some(target) = species_target {
                return target;
            }
            let arr = vm.alloc_array_current_realm(out);
            if let Some(sp) = species_sub_proto {
                vm.note_array_custom_proto(arr.heap_index(), false);
                vm.proto_of.insert(arr.heap_index(), sp);
            }
            arr
        };
        if snapshot_len == 0 {
            return Ok(Some(finish(self, Vec::new())));
        }
        // Fast pure-Rust lanes for common builtin identity/predicate callbacks
        // (`arr.filter(Boolean)` and all-string `arr.map(String)`): zero JS
        // callback dispatch, zero register window, zero rooting overhead.
        if species_target.is_none()
            && done.is_none()
            && matches!(mode, EachMode::Filter)
            && self.global_fn_is_intrinsic(crate::bytecode::GlobalFn::Boolean, cb)
            && !self.array_elements_overlaid(idx)
            && !self.array_proto_has_index
            && !self.proto_of.contains_key(&idx)
        {
            let mut filtered = self.heap.take_arr_buf(snapshot_len);
            if let HeapObj::Array(items) = self.heap.get(idx) {
                let n = snapshot_len.min(items.len());
                for &v in &items[..n] {
                    if !v.is_hole() && self.truthy(v) {
                        filtered.push(v);
                    }
                }
            }
            return Ok(Some(finish(self, filtered)));
        }
        if species_target.is_none()
            && done.is_none()
            && matches!(mode, EachMode::Map)
            && self.global_fn_is_intrinsic(crate::bytecode::GlobalFn::String, cb)
            && !self.array_elements_overlaid(idx)
        {
            let all_strs = match self.heap.get(idx) {
                HeapObj::Array(items) if items.len() >= snapshot_len => items[..snapshot_len]
                    .iter()
                    .all(|&v| v.is_heap() && self.heap.is_str_like(v.heap_index())),
                _ => false,
            };
            if all_strs {
                let mut mapped = self.heap.take_arr_buf(snapshot_len);
                if let HeapObj::Array(items) = self.heap.get(idx) {
                    mapped.extend_from_slice(&items[..snapshot_len]);
                }
                return Ok(Some(finish(self, mapped)));
            }
        }
        // Non-plain receivers can first prove default species in the general
        // driver. Never retry a failed direct callback in the dense loop below.
        #[cfg(jit_native)]
        let mut single_d3_deopted = _map_one_deopted;
        #[cfg(jit_native)]
        if !single_d3_deopted
            && snapshot_len == 1
            && matches!(mode, EachMode::Map)
            && species_target.is_none()
            && species_sub_proto.is_none()
        {
            if let Some(value) = self.map_one_d3(idx, cb, this_arg, None, &mut single_d3_deopted) {
                return Ok(Some(Value::heap(self.heap.alloc_array_single_thin(value))));
            }
        }
        // The fused kernels inline the callback over (element, index) only and run
        // with `this`=undefined, so they cannot honour a thisArg, a 3rd "array"
        // parameter, or `arguments`. Disable them when the callback could observe
        // any of those (the per-element path below handles every case correctly).
        // A species target also rules them out: they fill `out` densely instead of
        // running CreateDataPropertyOrThrow per element.
        #[cfg(jit_native)]
        let kernel_ok = this_arg.is_undefined() && species_target.is_none() && done.is_none();
        let collect = matches!(mode, EachMode::Map | EachMode::Filter);
        let mut out: Vec<Value> = if collect && species_target.is_none() {
            self.heap.take_arr_buf(snapshot_len)
        } else {
            Vec::new()
        };
        if let Some(d) = done {
            out.extend_from_slice(d.kept);
        }
        #[cfg(not(jit_native))]
        let numeric_callback = if species_target.is_none() {
            use NumericCallback::*;
            self.numeric_callback_plan(cb).filter(|plan| matches!(
                (mode, plan),
                (EachMode::Map, MapAdd(_) | MapAddInt(_) | MapMul(_))
                    | (EachMode::Filter, FilterRemainder(..))
            ))
        } else {
            // Keep callback accounting around observable species writes.
            None
        };

        // Fused native map kernel: inline the callback into a native loop over
        // the snapshot for numeric elements — eliminating the
        // per-element call boundary (the gap to V8, which inlines callbacks). Map
        // only (dense, ordered store). On a type-guard bail the kernel returns
        // the index it reached, having written results `[0, start)`; the
        // per-element loop below finishes `[start, len)` correctly (handling
        // coercions and other non-numeric inputs), so a mixed array can never give a wrong answer.
        #[cfg(jit_native)]
        let mut start = done.map_or(0, |d| d.at);
        #[cfg(not(jit_native))]
        let start = done.map_or(0, |d| d.at);
        // A species getter can install indexed descriptors. The kernels
        // borrow raw elements, so check overlays after that getter. Both
        // kernels guard number operands individually and accept doubles,
        // including the results of an earlier map.
        #[cfg(jit_native)]
        let first_is_number = kernel_ok
            && snapshot_len >= 2
            && !matches!(mode, EachMode::ForEach)
            && matches!(self.heap.get(idx), HeapObj::Array(items) if items.first().is_some_and(|v| v.is_number()))
            && !self.array_elements_overlaid(idx)
            && self.cb_kernel_ok(cb, snapshot_len);
        #[cfg(jit_native)]
        if matches!(mode, EachMode::Map)
            && first_is_number
            && self.jit_fused_ok()
            && self.jit_recurse_depth == 0
            && cb.is_heap()
            && snapshot_len <= i32::MAX as usize
        {
            if let Some((fid, ups)) = self.heap.as_callable(cb.heap_index()) {
                if let Some((upv, n_up)) = self.kernel_upvals(ups) {
                    let proto: *const crate::bytecode::FuncProto = self.func(fid as usize);
                    // SAFETY: program functions are immutable during execution;
                    // the raw ptr dodges the self.jit (&mut) vs self.program (&)
                    // borrow conflict (same pattern as native_cb_entry).
                    let proto_ref = unsafe { &*proto };
                    // The callback's registers, then its captured values.
                    let upv_base = crate::codegen::kernel_upv_base(proto_ref);
                    let reg_count = upv_base + n_up;
                    // A callback that declares the 3rd (array) param or uses
                    // `arguments` must see the receiver — not the kernel's path.
                    let kernel_entry =
                        if proto_ref.param_count >= 3 || proto_ref.arguments_reg.is_some() {
                            None
                        } else {
                            self.jit.map_kernel(fid, proto_ref)
                        };
                    if let Some(entry) = kernel_entry {
                        let win = self.regs.len();
                        if !self.regs_would_overflow(win + reg_count) {
                            self.regs.resize(win + reg_count, Value::UNDEFINED);
                            for (k, &v) in upv[..n_up].iter().enumerate() {
                                self.regs[win + upv_base + k] = v;
                            }
                            let len = snapshot_len;
                            let snap_ptr = match self.heap.get(idx) {
                                HeapObj::Array(items) if items.len() >= len
                                    && !Value::any_hole(&items[..len]) => {
                                    Some(items.as_ptr() as *const u64)
                                }
                                _ => None,
                            };
                            if let Some(snap_ptr) = snap_ptr {
                                let window_ptr =
                                    unsafe { self.regs.as_mut_ptr().add(win) } as *mut u64;
                                let out_ptr = out.as_mut_ptr() as *mut u64;
                                // SAFETY: `entry` is a valid win64 map kernel; the
                                // window holds `reg_count` slots; `out` has capacity
                                // `len` ≥ the returned count; the kernel is call-free
                                // so none of these pointers move during the call.
                                #[cfg(target_arch = "aarch64")]
let kernel = |a0: *mut u64, a1: *const u64, a2: usize, a3: *mut u64| -> usize { #[allow(unused_unsafe)] unsafe { crate::codegen::a64::enter(entry as usize, [a0 as u64, a1 as u64, a2 as u64, a3 as u64, 0, 0, 0]) as usize } };
#[cfg(not(target_arch = "aarch64"))]
let kernel: extern "efiapi" fn(
                                    *mut u64,
                                    *const u64,
                                    usize,
                                    *mut u64,
                                ) -> usize = unsafe { core::mem::transmute(entry) };
                                let processed = kernel(window_ptr, snap_ptr, len, out_ptr);
                                // The kernel wrote `out[0..processed]` densely.
                                unsafe { out.set_len(processed) };
                                start = processed;
                            }
                            self.regs.truncate(win);
                        }
                    }
                }
            }
        }

        // Fused native filter kernel: inline the predicate over the snapshot for
        // the leading numeric run, compacting kept elements into `out`. The
        // predicate result must be a Bool (a comparison); a non-Bool result bails
        // that element to the per-element tail (which evaluates JS truthiness).
        #[cfg(jit_native)]
        if matches!(mode, EachMode::Filter)
            && first_is_number
            && self.jit_fused_ok()
            && self.jit_recurse_depth == 0
            && cb.is_heap()
            && snapshot_len <= i32::MAX as usize
        {
            if let Some((fid, ups)) = self.heap.as_callable(cb.heap_index()) {
                if let Some((upv, n_up)) = self.kernel_upvals(ups) {
                    let proto: *const crate::bytecode::FuncProto = self.func(fid as usize);
                    // SAFETY: as the map branch above.
                    let proto_ref = unsafe { &*proto };
                    // The callback's registers, then its captured values.
                    let upv_base = crate::codegen::kernel_upv_base(proto_ref);
                    let reg_count = upv_base + n_up;
                    // Skip the kernel when the predicate could observe the 3rd
                    // (array) param or `arguments` (see the map branch).
                    let kernel_entry =
                        if proto_ref.param_count >= 3 || proto_ref.arguments_reg.is_some() {
                            None
                        } else {
                            self.jit.filter_kernel(fid, proto_ref)
                        };
                    if let Some(entry) = kernel_entry {
                        let win = self.regs.len();
                        if !self.regs_would_overflow(win + reg_count) {
                            self.regs.resize(win + reg_count, Value::UNDEFINED);
                            for (k, &v) in upv[..n_up].iter().enumerate() {
                                self.regs[win + upv_base + k] = v;
                            }
                            let len = snapshot_len;
                            let snap_ptr = match self.heap.get(idx) {
                                HeapObj::Array(items) if items.len() >= len
                                    && !Value::any_hole(&items[..len]) => {
                                    Some(items.as_ptr() as *const u64)
                                }
                                _ => None,
                            };
                            if let Some(snap_ptr) = snap_ptr {
                                let window_ptr =
                                    unsafe { self.regs.as_mut_ptr().add(win) } as *mut u64;
                                let out_ptr = out.as_mut_ptr() as *mut u64;
                                let mut kept: usize = 0;
                                // SAFETY: valid win64 filter kernel; window has
                                // reg_count slots; `out` capacity `len` ≥ kept; the
                                // kernel is call-free so the pointers don't move.
                                #[cfg(target_arch = "aarch64")]
let kernel = |a0: *mut u64, a1: *const u64, a2: usize, a3: *mut u64, a4: *mut usize| -> usize { #[allow(unused_unsafe)] unsafe { crate::codegen::a64::enter(entry as usize, [a0 as u64, a1 as u64, a2 as u64, a3 as u64, a4 as u64, 0, 0]) as usize } };
#[cfg(not(target_arch = "aarch64"))]
let kernel: extern "efiapi" fn(
                                    *mut u64,
                                    *const u64,
                                    usize,
                                    *mut u64,
                                    *mut usize,
                                ) -> usize = unsafe { core::mem::transmute(entry) };
                                let scanned = kernel(
                                    window_ptr,
                                    snap_ptr,
                                    len,
                                    out_ptr,
                                    &mut kept as *mut usize,
                                );
                                // The kernel wrote `kept` elements into `out[0..kept]`.
                                unsafe { out.set_len(kept) };
                                start = scanned;
                            }
                            self.regs.truncate(win);
                        }
                    }
                }
            }
        }

        // Zero-window D3 direct callback fast path for `map` / `filter` / `forEach`
        // when `cb` is already a D3-compiled Tier-O body: skips `open_cb_window`,
        // register-window resize/clear, activation push/pop, and per-element GC
        // unlock/re-rooting. On any deopt (`SELF_CALL_DEOPT`), GC request, or hole,
        // stops cleanly at `start = i` and lets the windowed tail finish `[i, len)`.
        #[cfg(jit_native)]
        if !single_d3_deopted
            && start < snapshot_len
            && species_target.is_none()
            && snapshot_len <= i32::MAX as usize
        {
            if let Some((bridge, d3_entry, cb_idx)) = self.d3_cb_target(cb) {
                let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
                let this_bits = this_arg.bits();
                let recv_bits = receiver.bits();
                let mut i = start;
                while i < snapshot_len {
                    if self.heap.gc_requested() {
                        break;
                    }
                    let Some(v) = self.array_live_element(idx, i) else {
                        break;
                    };
                    let r_bits = bridge(
                        d3_entry,
                        vm_ptr,
                        this_bits,
                        cb_idx,
                        v.bits(),
                        Value::int(i as i32).bits(),
                        recv_bits,
                    );
                    if r_bits == crate::codegen::SELF_CALL_DEOPT {
                        break;
                    }
                    let r = Value::from_bits(r_bits);
                    match mode {
                        EachMode::Map => out.push(r),
                        EachMode::Filter => {
                            if self.truthy(r) {
                                out.push(v);
                            }
                        }
                        EachMode::ForEach => {}
                    }
                    i += 1;
                }
                start = i;
            }
        }

        // Per-element path for `[start, len)` — the whole array when no kernel
        // ran, or just the tail after a kernel bail (or nothing if it completed).
        if start >= snapshot_len {
            return Ok(Some(finish(self, out)));
        }
        let (native, win) = self.open_cb_window(cb, this_arg);
        let mut err = None;
        // The next index to write on the result: `out.len()` when buffering, and
        // the same count when a kernel already filled the head of `out`.
        let mut n = out.len();
        // What this driver holds across a callback, rooted for the collections
        // that may now run inside one: the callback, its `this`, the receiver,
        // a species target, and what a kernel already wrote to `out`. A value
        // kept later is rooted as it is kept (`out` is a Rust Vec).
        let callback_roots = self.host_result_roots.len();
        if let Err(e) = self.reserve_host_roots(5 + out.len()) {
            err = Some(e);
        } else {
            for held in [
                cb,
                this_arg,
                receiver,
                species_target.unwrap_or(Value::UNDEFINED),
                species_sub_proto.unwrap_or(Value::UNDEFINED),
            ] {
                self.push_host_root(held);
            }
            self.host_result_roots
                .extend(out.iter().copied().filter(|v| v.is_heap()));
        }
        for i in start..snapshot_len {
            if err.is_some() {
                break;
            }
            // Live read (the callback may have mutated this element or shortened the
            // array): a present index uses its current value; an index now past the
            // live length is absent — `map` skips it but still advances the result
            // index (the gap stays a hole), `filter`/`forEach` skip it entirely.
            let v = match self.array_iter_get(receiver, i) {
                Ok(Some(v)) => v,
                Ok(None) => {
                    if matches!(mode, EachMode::Map) {
                        if species_target.is_none() {
                            out.push(Value::HOLE);
                        }
                        n += 1;
                    }
                    continue;
                }
                Err(e) => {
                    err = Some(e);
                    break;
                }
            };
            // The element, across its callback: `filter` keeps it after one
            // that may have removed it from the array.
            let element_root = self.host_result_roots.len();
            if let Err(e) = self.reserve_host_roots(1) {
                err = Some(e);
                break;
            }
            // An admitted numeric map/filter has no species target and both
            // its argument and result are immediate values. Keep the root
            // reservation above to preserve the normal memory preflight.
            #[cfg(not(jit_native))]
            if let Some(result) = numeric_callback
                .and_then(|plan| self.try_numeric_callback(plan, v, Value::UNDEFINED))
            {
                if matches!(mode, EachMode::Map) {
                    out.push(result);
                } else if result == Value::TRUE {
                    out.push(v);
                }
                // Only a custom species observes the destination index.
                continue;
            }
            self.push_host_root(v);
            let callback_result = {
                let args = [v, Value::int(i as i32), receiver];
                let _open = self.gc_unlock(1);
                self.run_cb_elem(&native, win, cb, &args, this_arg)
            };
            match callback_result {
                Ok(r) => {
                    let keep = match mode {
                        EachMode::Map => Some(r),
                        EachMode::Filter => {
                            if self.truthy(r) {
                                Some(v)
                            } else {
                                None
                            }
                        }
                        EachMode::ForEach => None,
                    };
                    // The element's root goes, and the kept value's stays
                    // while `out` holds it (a species target holds its own).
                    self.host_result_roots.truncate(element_root);
                    if let Some(val) = keep {
                        match species_target {
                            Some(a) => {
                                if let Err(e) = self.create_data_property_or_throw(a, n as u64, val) {
                                    err = Some(e);
                                    break;
                                }
                            }
                            None => {
                                out.push(val);
                                self.push_host_root(val);
                            }
                        }
                        n += 1;
                    }
                }
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        }
        if native.is_some() {
            self.regs.truncate(win); // release the reused window (success or error)
        }
        self.host_result_roots.truncate(callback_roots);
        if let Some(e) = err {
            return Err(e);
        }
        Ok(Some(finish(self, out)))
    }

    /// Allocate a built-in iterator over a snapshot of `items` with prototype `proto`.
    pub(crate) fn make_iterator(&mut self, items: Vec<Value>, proto: u32) -> Value {
        let main_proto = proto;
        let proto = self.native_home(main_proto);
        let idx = self.heap.alloc(HeapObj::Iterator {
            items,
            index: 0,
            proto,
            live: None,
        });
        if proto != main_proto {
            if let Some(r) = self.native_callee_realm {
                self.obj_realm.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_OBJ_REALM, idx, r);
            }
        }
        Value::heap(idx)
    }

    /// Allocate a LIVE Map/Set iterator over the backing collection `coll` (its heap
    /// index) with prototype `proto`. `kind`: 0 = keys, 1 = values, 2 = entries. Each
    /// `.next()` steps the live collection (skipping deleted/tombstoned slots), so a
    /// delete/add performed after the iterator is created is reflected.
    pub(crate) fn make_live_iterator(&mut self, coll: u32, kind: u8, proto: u32) -> Value {
        let main_proto = proto;
        let proto = self.native_home(main_proto);
        let idx = self.heap.alloc(HeapObj::Iterator {
            items: Vec::new(),
            index: 0,
            proto,
            live: Some((coll, kind)),
        });
        if proto != main_proto {
            if let Some(r) = self.native_callee_realm {
                self.obj_realm.insert(&mut self.heap.hot.jit_slow_flags, crate::heap::JIT_SLOW_OBJ_REALM, idx, r);
            }
        }
        Value::heap(idx)
    }

    /// Fast check for a clean 1-hop ctor-less `class Sub extends Array {}`
    /// subclass (e.g. DOM `NodeList`) whose `Sub.prototype.constructor` is `Sub`
    /// and which inherits pristine `%Array%[@@species]`. Returns
    /// `Some(Sub.prototype)` when `ArraySpeciesCreate(original, len)` is
    /// guaranteed to construct an ordinary `Array` with `[[Prototype]] = Sub.prototype`
    /// without observable getters or custom constructor code.
    pub(crate) fn array_clean_subclass_species_proto(
        &mut self,
        original: Value,
        len: u64,
    ) -> Option<Value> {
        #[cfg(jit_native)]
        {
            if original.is_heap()
                && len <= u32::MAX as u64
                && self.obj_realm.is_empty()
                && self.native_callee_realm.is_none()
                && self.arr_proto != 0
                && self.array_ctor != 0
            {
                let oidx = original.heap_index();
                if matches!(self.heap.get(oidx), HeapObj::Array(_))
                    && (self.arr_props.is_empty()
                        || !self.arr_props.has(oidx)
                        || self
                            .arr_props
                            .get(&oidx)
                            .is_none_or(|m| m.pos("constructor").is_none()))
                {
                    let sub_proto_bits = self.proto_of.raw_bits(oidx);
                    if sub_proto_bits != 0 {
                        let sub_proto = Value::from_bits(sub_proto_bits);
                        let sub_ci = if sub_proto.is_heap() {
                            match self.heap.get(sub_proto.heap_index()) {
                                HeapObj::Object(sp) => sp.pos("constructor").and_then(|slot| {
                                    (!sp.is_accessor_at(slot))
                                        .then(|| sp.val_at(slot))
                                        .filter(|v| v.is_heap())
                                        .map(Value::heap_index)
                                }),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        if let Some(ci) = sub_ci {
                            let no_own_species = match self.heap.get(ci) {
                                HeapObj::Class(c) => {
                                    c.parent == Some(self.array_ctor)
                                        && c.statics.pos("@@species").is_none()
                                        && !c.static_getters.iter().any(|(k, _)| k == "@@species")
                                        && !c.static_setters.iter().any(|(k, _)| k == "@@species")
                                        && (self.arr_props.is_empty() || !self.arr_props.has(ci))
                                }
                                _ => false,
                            };
                            if no_own_species && self.array_ctor_species_is_default() {
                                if let Some((_, entry)) = self.resolve_ctor_chain_cached(ci) {
                                    if entry.kind == 3 && entry.target_val.bits() == sub_proto_bits {
                                        return Some(sub_proto);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            None
        }
        #[cfg(not(jit_native))]
        {
            let _ = (original, len);
            None
        }
    }

    /// ArraySpeciesCreate(originalArray, length), but returns `None` to signal that
    /// the caller should keep its existing fast dense-array path — the constructor is
    /// the intrinsic `%Array%`, is absent/undefined, or carries no custom `@@species`.
    /// `Some(target)` is a species-constructed object the caller must populate with
    /// CreateDataPropertyOrThrow. A non-object (non-undefined) constructor, or a
    /// non-constructor `@@species`, throws a TypeError (matching the spec step
    /// "If IsConstructor(C) is false, throw a TypeError exception").
    ///
    /// `len` is u64: a generic receiver's ToLength runs to 2^53-1, which a
    /// `usize` cannot hold on a 32-bit host (wasm32, armv7).
    pub(crate) fn array_species_create(
        &mut self,
        original: Value,
        len: u64,
    ) -> Result<Option<Value>, Thrown> {
        if self.array_species_is_default(original) {
            return Ok(None);
        }
        if let Some(sub_proto) = self.array_clean_subclass_species_proto(original, len) {
            let aidx = if len == 0 {
                #[cfg(not(feature = "safe-sandbox"))]
                {
                    match self.heap.alloc_array_ready(&[]) {
                        Some(idx) => idx,
                        None => self.heap.alloc_array_settled(Vec::new()),
                    }
                }
                #[cfg(feature = "safe-sandbox")]
                {
                    self.heap.alloc_array_settled(Vec::new())
                }
            } else if len as usize > crate::vm::MAX_DENSE_ARRAY_LEN {
                let idx = self.heap.alloc_array_settled(Vec::new());
                self.array_js_len.insert(idx, len as u32);
                idx
            } else {
                self.heap
                    .alloc_array_settled(vec![Value::HOLE; len as usize])
            };
            self.note_array_custom_proto(aidx, false);
            self.proto_of.insert(aidx, sub_proto);
            return Ok(Some(Value::heap(aidx)));
        }
        // ArraySpeciesCreate step 1-2: if IsArray(originalArray) is false, return
        // ArrayCreate(length) — `constructor`/`@@species` are NOT consulted for a
        // non-array receiver (e.g. `Array.prototype.map.call(typedArray | plainObj)`).
        if !self.value_is_array_throwing(original)? {
            return Ok(None);
        }
        let ctor = self.get_prop(original, "constructor")?;
        let species = if ctor == Value::UNDEFINED {
            return Ok(None);
        } else if !self.is_object_value(ctor) {
            // A non-object, non-undefined `constructor` can never be a constructor,
            // so ArraySpeciesCreate reaches the IsConstructor(C)-false throw.
            return Err(Thrown::from_static(
                "TypeError: Array species constructor is not an object",
            ));
        } else {
            // ArraySpeciesCreate step 6.c.i: a constructor that is ANOTHER realm's
            // %Array% intrinsic is treated as undefined — so its @@species getter is
            // NOT consulted (cross-realm).
            if self.is_constructor(ctor)
                && self.get_function_realm(ctor) != 0
                && self.realm_ctor_main.get(&ctor.heap_index()) == Some(&self.array_ctor)
            {
                return Ok(None);
            }
            let s = self.get_prop(ctor, "@@species")?;
            if s == Value::NULL {
                Value::UNDEFINED
            } else {
                s
            }
        };
        if species == Value::UNDEFINED {
            return Ok(None);
        }
        // `%Array%` itself as the species is observably identical to ArrayCreate(len),
        // so keep the fast dense path (and avoid running the Array constructor).
        if species.is_heap() && self.array_ctor != 0 && species.heap_index() == self.array_ctor {
            return Ok(None);
        }
        if !self.is_constructor(species) {
            return Err(Thrown::from_static(
                "TypeError: Array species constructor is not a constructor",
            ));
        }
        Ok(Some(self.construct(species, &[Value::num(len as f64)])?))
    }

    /// Whether ArraySpeciesCreate on `original` is ArrayCreate with nothing
    /// observable run: a plain array of the main realm with no own named
    /// property and no prototype of its own, %Array.prototype%'s
    /// `constructor` a data slot holding %Array%, and %Array%'s @@species the
    /// default getter (which answers its receiver). Every `slice`, `map`,
    /// `filter`, `splice` and `concat` read both by name and called the
    /// getter: a recursion through `f(...rest.slice(0, 3))` spent a fifth of
    /// its time there.
    #[inline]
    pub(crate) fn array_species_is_default(&self, original: Value) -> bool {
        if !original.is_heap() || self.arr_proto == 0 || self.array_ctor == 0 {
            return false;
        }
        let idx = original.heap_index();
        if !matches!(self.heap.get(idx), HeapObj::Array(_))
            || self.proto_of.contains_key(&idx)
            || self.arr_props.contains_key(&idx)
        {
            return false;
        }
        self.array_species_proto_is_default()
    }

    /// [`Self::array_species_proto_is_default`]'s proof, for compiled code.
    #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
    pub(crate) fn array_species_snap(&self) -> Option<crate::codegen::ArraySpeciesSnap> {
        if !self.array_species_proto_is_default() {
            return None;
        }
        let w = self.species_witness.get();
        let holds = w.ctor_slot_ptr != 0
            && w.ap_ver == self.heap.version_of(self.arr_proto)
            && w.ctor_ver == self.heap.version_of(self.array_ctor);
        holds.then_some(crate::codegen::ArraySpeciesSnap {
            ctor: self.array_ctor,
            ctor_ver: w.ctor_ver,
            ctor_slot: w.ctor_slot_ptr as u64,
            species_slot: w.species_slot_ptr as u64,
            species_bits: w.species_bits,
        })
    }

    /// Prototype/constructor half of [`Self::array_species_is_default`] when the
    /// caller already proved the receiver is a plain `HeapObj::Array` with no own
    /// `arr_props` and `[[Prototype]] === %Array.prototype%`.
    #[inline]
    pub(crate) fn array_species_proto_is_default(&self) -> bool {
        if self.arr_proto == 0 || self.array_ctor == 0 {
            return false;
        }
        let (ap_ver, ctor_ver) = (
            self.heap.version_of(self.arr_proto),
            self.heap.version_of(self.array_ctor),
        );
        #[cfg(not(feature = "safe-sandbox"))]
        if crate::vm::array_cb_fast_path_enabled() {
            // SAFETY: single-threaded VM; witness pointers belong to `arr_proto`
            // and `array_ctor` pinned below `gc_floor`, whose value columns cannot
            // move or change data/accessor kind while their heap versions stand.
            let w = unsafe { &*self.species_witness.as_ptr() };
            if w.ctor_slot_ptr != 0
                && w.ap_ver == ap_ver
                && w.ctor_ver == ctor_ver
                && unsafe { *(w.ctor_slot_ptr as *const u64) } == Value::heap(self.array_ctor).bits()
                && unsafe { *(w.species_slot_ptr as *const u64) } == w.species_bits
            {
                return true;
            }
        }
        let (HeapObj::Object(ap), HeapObj::Object(ctor)) =
            (self.heap.get(self.arr_proto), self.heap.get(self.array_ctor))
        else {
            return false;
        };
        let (mv, ms, cv, cs, getter) = self.species_memo.get();
        if mv == ap_ver && cv == ctor_ver {
            // The slots are where the last full check found them; their
            // values and kinds are read again (an in-place write bumps no
            // version), and the getter is still the SPECIES_GET native.
            let (ms, cs) = (ms as usize, cs as usize);
            let g = Value::from_bits(getter);
            let ok = ap.val_get_ref(ms).is_some_and(|v| *v == Value::heap(self.array_ctor))
                && !ap.is_accessor_at(ms)
                && ctor.val_get_ref(cs).is_some_and(|v| v.bits() == getter)
                && ctor.is_accessor_at(cs)
                && matches!(self.heap.get(g.heap_index()), HeapObj::Native(id) if *id == native::SPECIES_GET);
            #[cfg(not(feature = "safe-sandbox"))]
            if ok
                && crate::vm::array_cb_fast_path_enabled()
                && self.gc_floor != 0
                && self.arr_proto < self.gc_floor
                && self.array_ctor < self.gc_floor
                && g.heap_index() < self.gc_floor
            {
                let sz = core::mem::size_of::<Value>();
                self.species_witness.set(crate::vm::ArraySpeciesWitness {
                    ap_ver,
                    ctor_ver,
                    ctor_slot_ptr: ap.vals_ptr_raw() as usize + ms * sz,
                    species_slot_ptr: ctor.vals_ptr_raw() as usize + cs * sz,
                    species_bits: getter,
                });
            }
            return ok;
        }
        let Some(ms) = ap.pos("constructor").filter(|&slot| {
            !ap.attr_at(slot).accessor && ap.val_at(slot) == Value::heap(self.array_ctor)
        }) else {
            return false;
        };
        let Some(cs) = ctor.pos("@@species").filter(|&slot| {
            let getter = ctor.val_at(slot);
            ctor.attr_at(slot).accessor
                && getter.is_heap()
                && matches!(self.heap.get(getter.heap_index()), HeapObj::Native(id) if *id == native::SPECIES_GET)
        }) else {
            return false;
        };
        let g = ctor.val_at(cs);
        self.species_memo.set((ap_ver, ms as u32, ctor_ver, cs as u32, g.bits()));
        #[cfg(not(feature = "safe-sandbox"))]
        if crate::vm::array_cb_fast_path_enabled()
            && self.gc_floor != 0
            && self.arr_proto < self.gc_floor
            && self.array_ctor < self.gc_floor
            && g.heap_index() < self.gc_floor
        {
            let sz = core::mem::size_of::<Value>();
            self.species_witness.set(crate::vm::ArraySpeciesWitness {
                ap_ver,
                ctor_ver,
                ctor_slot_ptr: ap.vals_ptr_raw() as usize + ms * sz,
                species_slot_ptr: ctor.vals_ptr_raw() as usize + cs * sz,
                species_bits: g.bits(),
            });
        }
        true
    }

    /// True iff `%Array%[@@species]` is still the intrinsic `SPECIES_GET` accessor
    /// (reusing `species_memo` so repeated subclass species checks do zero `ObjMap::pos`).
    #[cfg(jit_native)]
    #[inline]
    fn array_ctor_species_is_default(&self) -> bool {
        if self.array_ctor == 0 {
            return false;
        }
        let HeapObj::Object(ctor) = self.heap.get(self.array_ctor) else {
            return false;
        };
        let ctor_ver = self.heap.version_of(self.array_ctor);
        let (_, _, cv, cs, getter) = self.species_memo.get();
        if cv == ctor_ver && getter != 0 {
            let cs = cs as usize;
            let g = Value::from_bits(getter);
            return ctor.val_get_ref(cs).is_some_and(|v| v.bits() == getter)
                && ctor.is_accessor_at(cs)
                && matches!(self.heap.get(g.heap_index()), HeapObj::Native(id) if *id == native::SPECIES_GET);
        }
        ctor.pos("@@species").is_some_and(|slot| {
            let g = ctor.val_at(slot);
            ctor.attr_at(slot).accessor
                && g.is_heap()
                && matches!(self.heap.get(g.heap_index()), HeapObj::Native(id) if *id == native::SPECIES_GET)
        })
    }

    /// Append one concat element at the running index `n`: define it on the
    /// species target immediately (its [[DefineOwnProperty]] is observable), or
    /// buffer it for the dense ArrayCreate result. A HOLE marks an ABSENT source
    /// index — it is never defined, but `n` still advances so the gap survives.
    fn concat_emit(
        &mut self,
        target: Option<Value>,
        out: &mut Vec<Value>,
        n: &mut usize,
        v: Value,
    ) -> Result<(), Thrown> {
        match target {
            Some(a) => {
                if !v.is_hole() {
                    self.create_data_property_or_throw(a, *n as u64, v)?;
                }
            }
            None => out.push(v),
        }
        *n += 1;
        Ok(())
    }

    /// CreateDataPropertyOrThrow(O, ToString(index), value): install a fresh
    /// enumerable, writable, configurable data property (overwriting a configurable
    /// existing one), throwing a TypeError when the define fails — a non-extensible
    /// target, or a non-configurable existing property. `index` is u64 for the
    /// same reason as `array_species_create`'s length.
    pub(crate) fn create_data_property_or_throw(
        &mut self,
        target: Value,
        index: u64,
        value: Value,
    ) -> Result<(), Thrown> {
        // CreateDataProperty starts with a descriptor record. A temporary
        // JS object would also read inherited "get" and "set" properties.
        let fields = (Some(value), None, None, Some(true), Some(true), Some(true));
        self.define_property_record(target, &index.to_string(), &fields)
    }

    /// Finish a species-aware `Array.prototype` method: build the result array from
    /// `out`, honouring a custom `@@species` constructor. `species_len` is the length
    /// ArraySpeciesCreate is invoked with (0 for filter/concat/flat/flatMap, the
    /// source length for map, the element count for slice/splice). The common
    /// ordinary-array case takes the fast dense path unchanged; only a custom species
    /// constructs a target and receives each element via CreateDataPropertyOrThrow.
    /// `out` becomes a held list for a custom species, whose constructor and
    /// setters are user code.
    ///
    /// `set_length`: slice/splice end with Set(A,'length',n,true) per spec;
    /// map/filter only define elements.
    pub(crate) fn array_from_species_len(
        &mut self,
        original: Value,
        out: Vec<Value>,
        species_len: usize,
        set_length: bool,
    ) -> Result<Value, Thrown> {
        self.with_host_roots(&[original], |vm| {
            let held = vm.held_list(out);
            let target = vm.array_species_create(original, species_len as u64)?;
            let out = vm.held_take(held);
            let Some(target) = target else {
                // ArrayCreate in the CURRENT realm — see alloc_array_current_realm.
                return Ok(vm.alloc_array_current_realm(out));
            };
            vm.push_host_root(target);
            let n = out.len();
            vm.held_list(out.clone());
            for (i, v) in out.into_iter().enumerate() {
                // A HOLE marks an ABSENT source index: it is skipped (not
                // defined as undefined) — the result keeps the gap.
                if !v.is_hole() {
                    vm.create_data_property_or_throw(target, i as u64, v)?;
                }
            }
            if set_length {
                vm.set_prop(target, "length", Value::num(n as f64), true)?;
            }
            Ok(target)
        })
    }

    /// FlattenIntoArray (23.1.3.13.1): walk `source` per index with the spec
    /// HasProperty+Get protocol, applying `mapper` at the TOP level only
    /// (flatMap), spreading array elements (proxy-piercing IsArray) up to
    /// `depth` levels. Absent indices are SKIPPED (the mapper never runs on a
    /// hole and nothing is appended for it).
    fn flatten_into_array(
        &mut self,
        out: u32,
        source: Value,
        source_len: u64,
        depth: i64,
        mapper: Option<(Value, Value)>,
    ) -> Result<(), Thrown> {
        let mut work = 0u64;
        // A compiled mapper runs over one reused window (`open_cb_window`).
        let (native, win) = match mapper {
            Some((cb, this_arg)) => self.open_cb_window(cb, this_arg),
            None => (None, self.regs.len()),
        };
        let r = self.flatten_into_array_at(out, source, source_len, depth, mapper, 0, &mut work, &native, win);
        self.regs.truncate(win);
        r
    }

    /// `flat` / `flatMap`: FlattenIntoArray into `target` (the ArraySpeciesCreate
    /// result, or `None` for a plain current-realm array).
    ///
    /// The receiver may be a Rust-owned apply argument and a species `target` a
    /// fresh constructor result, so both stay on the host-root stack throughout.
    ///
    /// The walk collects into a held list, so what the element getters, Proxy
    /// traps and the mapper leave behind is reclaimed as it goes. The list
    /// holds the elements ONCE (`[bigArray, bigArray, …].flat()` must not need
    /// twice the memory: that trapped the WASM instance at its linear-memory
    /// wall before the heap ceiling could refuse it), and its block becomes
    /// the result array's. A species target receives the elements only
    /// afterwards, through CreateDataPropertyOrThrow — a setter or a
    /// defineProperty trap — read from the list, reachable the whole time.
    fn flatten_into_array_result(
        &mut self,
        source: Value,
        source_len: u64,
        depth: i64,
        mapper: Option<(Value, Value)>,
        target: Option<Value>,
    ) -> Result<Value, Thrown> {
        let target_root = target.unwrap_or(Value::UNDEFINED);
        self.with_host_roots(&[source, target_root], |vm| {
            let out = vm.held_list(Vec::new());
            vm.flatten_into_array(out, source, source_len, depth, mapper)?;
            let Some(a) = target else {
                let items = vm.held_take(out);
                return Ok(vm.alloc_array_current_realm(items));
            };
            let n = match vm.heap.get(out) {
                HeapObj::Array(items) => items.len(),
                _ => 0,
            };
            for i in 0..n {
                let v = match vm.heap.get(out) {
                    HeapObj::Array(items) => items[i],
                    _ => Value::UNDEFINED,
                };
                vm.create_data_property_or_throw(a, i as u64, v)?;
            }
            Ok(a)
        })
    }

    /// [`Vm::reserve_array_result`] for `extra` more elements of a held list.
    fn reserve_held_result(&mut self, out: u32, extra: usize) -> Result<(), Thrown> {
        let mut items = self.held_take(out);
        let r = self.reserve_array_result(&mut items, extra, false);
        // The same values it held: no barrier.
        if let HeapObj::Array(slot) = self.heap.get_mut(out) {
            *slot = items;
        }
        r
    }

    /// Append the elements of `source` to the held list `out` as one block when
    /// that is all its walk would do: a [`Vm::flatten_dense`] array, `source_len`
    /// long with every index present, flattened no further. No user code runs.
    fn flatten_append_block(&mut self, out: u32, source: u32, source_len: u64) -> Result<bool, Thrown> {
        let clean = matches!(self.heap.get(source), HeapObj::Array(items)
                if items.len() as u64 == source_len && !Value::any_hole(items));
        if !clean {
            return Ok(false);
        }
        let mut result = self.held_take(out);
        // (`clean` proved it the length of a Vec, so it fits.)
        self.reserve_array_result(&mut result, source_len as usize, false)?;
        if let HeapObj::Array(items) = self.heap.get(source) {
            result.extend_from_slice(items);
        }
        if let HeapObj::Array(slot) = self.heap.get_mut(out) {
            *slot = result;
        }
        self.heap.write_barrier(out);
        Ok(true)
    }

    /// Is every `HasProperty`+`Get` the flatten walk does on `v` exactly "the
    /// dense slot at that index, when it is not a hole"? True only for a real
    /// Array (an arguments object records a `proto_of`) with no side table to
    /// shadow an element or `length`, its default [[Prototype]], and no integer
    /// key on the shared prototypes — the same proof `array_iter_get`'s two
    /// fast paths make per call. Re-proved after anything that can run guest
    /// code, since that code can add any of them.
    fn flatten_dense(&self, v: Value) -> bool {
        crate::codegen::hole_absent_fast_enabled()
            && !self.array_proto_has_index
            && v.is_heap()
            && !self.arr_props.contains_key(&v.heap_index())
            && !self.proto_of.contains_key(&v.heap_index())
            && matches!(self.heap.get(v.heap_index()), HeapObj::Array(_))
    }

    /// `source_len` is a ToLength (up to 2^53-1), so the walk counts in u64;
    /// only a dense store is indexed by `usize`.
    #[allow(clippy::too_many_arguments)]
    fn flatten_into_array_at(
        &mut self,
        out: u32,
        source: Value,
        source_len: u64,
        depth: i64,
        mapper: Option<(Value, Value)>,
        active_depth: u32,
        work: &mut u64,
        native: &Option<super::misc_methods::NativeCb>,
        win: usize,
    ) -> Result<(), Thrown> {
        let before = *work;
        *work = work
            .checked_add(source_len)
            .ok_or_else(|| Thrown::from_static("RangeError: native builtin iteration limit exceeded"))?;
        self.preflight_native_iteration_work(*work)?;
        // Charged at eight units an element, by the chunk of the whole walk:
        // a small array visited a million times is no charge by itself.
        const CHUNK: u64 = 1024;
        let chunks = *work / CHUNK - before / CHUNK;
        if chunks != 0 {
            self.charge_native_work(chunks.saturating_mul(8 * CHUNK))?;
        }
        // Hoisted out of the loop: `array_iter_get`'s per-element side-table
        // probe is the whole cost of a plain `[1,2,3].flat()`.
        let mut dense = self.flatten_dense(source);
        let sidx = if source.is_heap() { source.heap_index() } else { 0 };
        // A plain array flattened no further, with every index present: its
        // elements go in as one block. (Every Get and HasProperty the walk
        // below would do is unobservable here.)
        if depth <= 0 && mapper.is_none() && dense && self.flatten_append_block(out, sidx, source_len)? {
            return Ok(());
        }
        let walk = IndexWalk::new(0, source_len, false);
        for k in walk.indices() {
            let got = if dense {
                match self.heap.get(sidx) {
                    HeapObj::Array(items) => usize::try_from(k)
                        .ok()
                        .and_then(|k| items.get(k))
                        .copied()
                        .filter(|v| !v.is_hole()),
                    _ => None,
                }
            } else {
                self.array_walk_get(source, k, &walk)?
            };
            let Some(got) = got else {
                continue;
            };
            // (Without a mapper, a plain element goes straight to the list.)
            let v = match mapper {
                Some((cb, ta)) => {
                    let r = self.run_cb_elem(native, win, cb, &[got, Value::num(k as f64), source], ta)?;
                    dense = self.flatten_dense(source);
                    r
                }
                None => got,
            };
            // The common nested element, a plain array at the last level, goes in
            // as one block and needs no root.
            if depth == 1 && active_depth < 64 && self.flatten_dense(v) {
                let n = self.js_array_len(v.heap_index()) as u64;
                let total = work.saturating_add(n);
                self.preflight_native_iteration_work(total)?;
                if self.flatten_append_block(out, v.heap_index(), n)? {
                    *work = total;
                    continue;
                }
            }
            // `is_heap` first: IsArray is a chain walk, and the elements of a
            // numeric array are never spreadable.
            if depth > 0 && v.is_heap() && self.value_is_array_throwing(v)? {
                // A mapper-made nested array is only a Rust local while its
                // own length/element Gets run, and only for as long: an array
                // nested many times over (`b = [b, b]`) left one root behind
                // per visit, gigabytes of them.
                let roots = self.host_result_roots.len();
                self.push_host_root(v);
                // A plain Array's `length` is an own non-configurable data
                // property no overlay redefines, so `js_array_len` IS its Get.
                // (The walk's work budget bounds how much of it is read.)
                let n = if self.flatten_dense(v) {
                    self.js_array_len(v.heap_index()) as u64
                } else {
                    let lv = self.get_prop(v, "length")?;
                    let lf = self.to_number_strict(lv)?;
                    if lf.is_nan() || lf <= 0.0 {
                        0u64
                    } else {
                        lf.trunc().min(9_007_199_254_740_991.0) as u64
                    }
                };
                let next_depth = active_depth.checked_add(1).ok_or_else(|| {
                    Thrown::from_static("RangeError: array flattening nesting limit exceeded")
                })?;
                #[cfg(feature = "safe-sandbox")]
                if next_depth > 64 {
                    return Err(Thrown::from_static(
                        "RangeError: array flattening nesting limit exceeded",
                    ));
                }
                self.with_builtin_call_guard(|vm| {
                    vm.flatten_into_array_at(out, v, n, depth - 1, None, next_depth, work, &None, win)
                })?;
                self.host_result_roots.truncate(roots);
                // The nested walk's Gets can be Proxy traps or accessors.
                dense = self.flatten_dense(source);
            } else {
                // Admit the result's growth before the store reallocates: its
                // size is the sum of the elements visited, which for an array
                // of N references to one big array is N times that array.
                let full = match self.heap.get(out) {
                    HeapObj::Array(items) => items.len() == items.capacity(),
                    _ => false,
                };
                if full {
                    self.reserve_held_result(out, 1)?;
                }
                self.held_push(out, v);
            }
        }
        Ok(())
    }

    /// Live read of index `k` for the iteration protocol: `Some(value)` if the
    /// index is PRESENT (HasProperty), `None` if absent (a hole / out of range).
    /// Re-reads the receiver each call so a mutation during a callback (a deleted
    /// index, a shrunk length, a changed element) is observed. The common case — a
    /// real array with no side table — reads the dense slot directly (no get_index/
    /// has_property dispatch), keeping the iterator methods at dense-snapshot speed;
    /// an array-like object, or an array with accessor/override indices, falls back
    /// to the general HasProperty + Get protocol (invoking inherited/accessor getters).
    #[inline]
    pub(crate) fn array_iter_get(
        &mut self,
        this: Value,
        k: usize,
    ) -> Result<Option<Value>, Thrown> {
        // Fast path: only a PRESENT (non-hole, in-range) own element of a real array
        // with no side table. A hole or out-of-range index is NOT resolved here — it
        // falls through to the general HasProperty+Get protocol below, which walks the
        // prototype chain (a prototype-inherited index at a hole must still be visited).
        if this.is_heap() {
            if let Some(v) = self.array_live_element(this.heap_index(), k) {
                return Ok(Some(v));
            }
        }
        self.array_iter_get_slow(this, k)
    }

    // Keep prototype and accessor handling out of the dense callback loop.
    #[inline(never)]
    fn array_iter_get_slow(&mut self, this: Value, k: usize) -> Result<Option<Value>, Thrown> {
        // W19 (M1): ABSENT-INDEX FAST ANSWER — the other half of the fast path
        // above. A hole (or an index past the dense end) is PROVABLY absent when
        // nothing in the receiver's chain can supply an integer index, and then
        // `has_property_dyn` below can only return `false` — after formatting the
        // index into a fresh `String`, probing `arr_props`, and walking the
        // prototype chain. That walk is the per-hole cost every element-visiting
        // builtin pays: measured 64.5 ns/hole through `concat` on a 4096-element
        // array (0 holes 12.3 µs/call → 2048 holes 144.3 µs/call, dead linear),
        // against node's flat 1.0 µs. One hole anywhere also flips the whole
        // receiver off `concat`'s bulk-copy arm (:2001) and `slice`'s (:2105), so
        // this predicate is what those two fall back ONTO.
        //
        // The predicate is `has_property_jit`'s, verbatim (values.rs:1049-1062),
        // and the invalidation story is that one's:
        //   * `array_proto_has_index` is the sticky indexed-prototype protector
        //     (vm/mod.rs:743-762) — set, never cleared, by `note_array_proto_index`
        //     (props/array_len.rs:376) when an integer-like key is defined on
        //     Array.prototype/Object.prototype, and by
        //     `invalidate_indexed_proto_protector` when either is re-prototyped.
        //     It is read PER CALL here, not cached in compiled code, so a program
        //     that invalidates it mid-run sees the very next element visit take
        //     the full protocol.
        //   * `proto_of` excludes a `setPrototypeOf`'d receiver — and every
        //     arguments object, which always records one (values.rs:1385-1387),
        //     so its mapped/`length` shapes never reach here.
        //   * the side table is asked for this one index (`hole_index_absent`):
        //     a `defineProperty`'d or sparse element is present, and a sealed or
        //     frozen array holds the same elements as before.
        // A Proxy receiver, or a Proxy on the chain, is not a `HeapObj::Array` and
        // is not reached — the `has` trap below still runs and may still throw.
        if crate::codegen::hole_absent_fast_enabled()
            && !self.array_proto_has_index
            && this.is_heap()
        {
            let idx = this.heap_index();
            if let HeapObj::Array(items) = self.heap.get(idx) {
                if items.get(k).map_or(true, |v| v.is_hole()) && self.hole_index_absent(idx, k) {
                    return Ok(None);
                }
            }
        }
        let kv = Value::num(k as f64);
        // Proxy-aware HasProperty (a has trap must dispatch and may throw).
        if self.has_property_dyn(this, kv)? {
            Ok(Some(self.get_index(this, kv)?))
        } else {
            Ok(None)
        }
    }

    /// `array_iter_get` for an index of the generic array-like protocol, whose
    /// ToLength runs to 2^53-1. An index past `usize` (only on a 32-bit host:
    /// wasm32, armv7) addresses no dense store, so it is the plain HasProperty
    /// + Get; a `k as usize` there truncated, and `slice`/`findLast` near
    /// 2^53 read index 2^32-1 instead. On a 64-bit host this IS `array_iter_get`.
    pub(crate) fn array_iter_get_u64(
        &mut self,
        this: Value,
        k: u64,
    ) -> Result<Option<Value>, Thrown> {
        if let Ok(k) = usize::try_from(k) {
            return self.array_iter_get(this, k);
        }
        let kv = Value::num(k as f64);
        if self.has_property_dyn(this, kv)? {
            Ok(Some(self.get_index(this, kv)?))
        } else {
            Ok(None)
        }
    }

    /// A snapshot that resolves every index through the `[[Get]]` protocol, so a hole
    /// reads its PROTOTYPE-inherited value (or `undefined` when truly absent) exactly as
    /// `fromValue = Get(O, from)` requires. The change-by-copy methods (toReversed /
    /// toSorted / toSpliced / with) build a dense result this way, so a hole over a
    /// `Array.prototype[k]` is not silently dropped to `undefined`. The fast path inside
    /// `array_iter_get` keeps a dense, side-table-free array at plain-snapshot speed; the
    /// length is read once up front (per LengthOfArrayLike) so a getter that mutates the
    /// array mid-read still yields exactly `len` elements.
    pub(crate) fn array_snapshot_get(&mut self, idx: u32) -> Result<Vec<Value>, Thrown> {
        let len = match self.heap.get(idx) {
            HeapObj::Array(items) => items.len(),
            _ => return Ok(Vec::new()),
        };
        let this = Value::heap(idx);
        let mut out = self.bulk_vec(len)?;
        for k in 0..len {
            out.push(self.array_iter_get(this, k)?.unwrap_or(Value::UNDEFINED));
        }
        Ok(out)
    }

    /// The hole-skipping iteration methods (forEach/map/filter/some/every/reduce/
    /// reduceRight) run against an array-like *object* OR a real array by visiting
    /// only indices where HasProperty is true (via `array_iter_get`) — unlike the
    /// raw Vec reads, this honours inherited properties and indexed overrides.
    pub(crate) fn array_like_iterate(
        &mut self,
        this: Value,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, Thrown> {
        // O = ToObject(this value): a primitive receiver (e.g. a string passed via
        // `Array.prototype.forEach.call("abc", …)`) is boxed, so iteration reads the
        // wrapper's indexed properties AND the callback's 3rd argument is the object
        // (`obj instanceof String`), per every method's step 1.
        let this = self.to_object(this)?;
        self.with_host_roots(&[this], |vm| {
            vm.with_host_roots(args, |vm| vm.array_like_iterate_object(this, name, args))
        })
    }

    /// [`Vm::array_like_iterate`] on the receiver object, which the caller
    /// roots with the arguments.
    fn array_like_iterate_object(
        &mut self,
        this: Value,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, Thrown> {
        let lv = self.get_prop(this, "length")?;
        let lenf = self.to_number_strict(lv)?;
        // ToLength. The ascending probe loops MUST use the full length: this is
        // the path every hole-sensitive callback method takes for an array with
        // a sparse overlay (elements past `MAX_DENSE_ARRAY_LEN` are stored in
        // `arr_props`, not the dense `items` Vec), so clamping the bound to
        // `MAX_DENSE_ARRAY_LEN` silently skipped every element beyond 2^20 —
        // `some()` returned false while `find()` found a match on the SAME
        // array, and `filter()` dropped the tail. Probing an absent index is
        // just a miss, so the full bound is also what V8 does (measurably: it
        // is O(length) on a sparse array too).
        // The length and every index are u64, never `usize`: ToLength runs to
        // 2^53-1, and on a 32-bit host (wasm32, armv7) a `usize` bound
        // saturated at 2^32-1 — `findLast` on a 2^53-1 length started at
        // index 2^32-2, and `map` constructed its species with 2^32-1.
        let len: u64 = if lenf > 0.0 {
            lenf.trunc().min(9_007_199_254_740_991.0) as u64
        } else {
            0
        };
        let cb = args.first().copied().unwrap_or(Value::UNDEFINED);
        if !self.is_callable(cb) {
            return Err(Thrown::join3("TypeError: ", &*name, " callback is not a function"));
        }
        let this_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        self.preflight_native_iteration_work(len)?;
        // A compiled callback runs over one reused window, as the dense
        // path's does (`open_cb_window`); `reduce` calls it with no `this`.
        let bind_this = if name.starts_with("reduce") { Value::UNDEFINED } else { this_arg };
        let (native, win) = self.open_cb_window(cb, bind_this);
        let out = self.array_like_iterate_each(this, name, args, len, lenf, cb, this_arg, &native, win);
        self.regs.truncate(win);
        out
    }

    /// [`Vm::array_like_iterate`]'s visit, each callback through
    /// [`Vm::run_cb_elem`] over the window the caller opened (and closes).
    /// A species target, the results so far and an element used again after
    /// its callback are rooted here, in the caller's scope.
    #[allow(clippy::too_many_arguments)]
    fn array_like_iterate_each(
        &mut self,
        this: Value,
        name: &str,
        args: &[Value],
        len: u64,
        lenf: f64,
        cb: Value,
        this_arg: Value,
        native: &Option<super::misc_methods::NativeCb>,
        win: usize,
    ) -> Result<Option<Value>, Thrown> {
        let idxv = |k: u64| Value::num(k as f64);
        let slot = self.host_root_slot(Value::UNDEFINED);
        let walk = IndexWalk::new(0, len, false);
        match name {
            "forEach" => {
                for k in walk.indices() {
                    if let Some(val) = self.array_walk_get(this, k, &walk)? {
                        self.run_cb_elem(native, win, cb, &[val, idxv(k), this], this_arg)?;
                    }
                }
                Ok(Some(Value::UNDEFINED))
            }
            "map" => {
                // Step 5: ArraySpeciesCreate(O, len) runs BEFORE the first
                // callback, and each result element is defined on the target as
                // it is produced — a species constructor, and the target's
                // defineProperty, are observable and may mutate the source. (The
                // buffer-then-define shape ran every Get and every callback
                // first, then the `constructor` lookup.) The species length is
                // the ToLength-clamped value: a +Infinity length is 2^53-1 for
                // the constructor.
                let target = self.array_species_create(this, len)?;
                // The ArrayCreate(len) inside ArraySpeciesCreate requires
                // len <= 2^32-1; a larger finite length OR a non-finite one
                // (Infinity, via ToLength → 2^53-1) is a RangeError. It only
                // applies when no custom species took over the allocation.
                if target.is_none() && lenf > 4_294_967_295.0 {
                    return Err(Thrown::from_static("RangeError: Invalid array length"));
                }
                // The result is materialised DENSELY, so unlike the probe-only
                // arms above its length is bounded by what the host can hold: a
                // 2^32-1 result would be 34 GB. V8 answers with a sparse array;
                // zipp has no sparse result representation here, so it reports
                // the documented RangeError rather than OOM-aborting the
                // process (`panic = "abort"` makes an allocation failure fatal).
                // The bound is the largest array the engine builds eagerly
                // elsewhere, so every length that `new Array(n)` accepts still
                // maps successfully.
                if len > MAX_EAGER_ITER_RESULT as u64 {
                    return Err(Thrown::from_static(
                        "RangeError: array length exceeds the engine's dense-array limit",
                    ));
                }
                // A HOLE placeholder keeps an ABSENT source index absent in the
                // result (`1 in [1,,3].map(f)` is false); an UNDEFINED one made
                // the result dense. (`len` is within the eager bound here.)
                self.host_result_roots[slot] = target.unwrap_or(Value::UNDEFINED);
                let out = if target.is_some() || len == 0 {
                    Vec::new()
                } else {
                    let mut v = self.heap.take_arr_buf(len as usize);
                    v.resize(len as usize, Value::HOLE);
                    v
                };
                let out = self.held_list(out);
                for k in walk.indices() {
                    if let Some(val) = self.array_walk_get(this, k, &walk)? {
                        let r = self.run_cb_elem(native, win, cb, &[val, idxv(k), this], this_arg)?;
                        match target {
                            Some(a) => self.create_data_property_or_throw(a, k, r)?,
                            None => {
                                if let HeapObj::Array(items) = self.heap.get_mut(out) {
                                    items[k as usize] = r;
                                }
                                self.heap.write_barrier_val(out, r);
                            }
                        }
                    }
                }
                Ok(Some(match target {
                    Some(a) => a,
                    None => {
                        let out = self.held_take(out);
                        Value::heap(self.heap.alloc_array_settled(out))
                    }
                }))
            }
            "filter" => {
                // Step 5: ArraySpeciesCreate(O, 0) precedes the first callback,
                // and each kept element is defined as it is selected.
                let target = self.array_species_create(this, 0)?;
                self.push_host_root(target.unwrap_or(Value::UNDEFINED));
                let out = self.held_list(Vec::new());
                let mut n = 0u64;
                for k in walk.indices() {
                    if let Some(val) = self.array_walk_get(this, k, &walk)? {
                        self.host_result_roots[slot] = val;
                        let r = self.run_cb_elem(native, win, cb, &[val, idxv(k), this], this_arg)?;
                        if self.truthy(r) {
                            match target {
                                Some(a) => self.create_data_property_or_throw(a, n, val)?,
                                None => self.held_push(out, val),
                            }
                            n += 1;
                        }
                    }
                }
                Ok(Some(match target {
                    Some(a) => a,
                    None => {
                        let out = self.held_take(out);
                        Value::heap(self.heap.alloc_array_settled(out))
                    }
                }))
            }
            "some" => {
                for k in walk.indices() {
                    if let Some(val) = self.array_walk_get(this, k, &walk)? {
                        let r = self.run_cb_elem(native, win, cb, &[val, idxv(k), this], this_arg)?;
                        if self.truthy(r) {
                            return Ok(Some(Value::bool(true)));
                        }
                    }
                }
                Ok(Some(Value::bool(false)))
            }
            "every" => {
                for k in walk.indices() {
                    if let Some(val) = self.array_walk_get(this, k, &walk)? {
                        let r = self.run_cb_elem(native, win, cb, &[val, idxv(k), this], this_arg)?;
                        if !self.truthy(r) {
                            return Ok(Some(Value::bool(false)));
                        }
                    }
                }
                Ok(Some(Value::bool(true)))
            }
            "find" | "findIndex" | "findLast" | "findLastIndex" => {
                // The find family visits EVERY index with Get (no HasProperty skip), so a
                // throwing index getter on an array-like propagates and an absent index is
                // undefined. find/findIndex go forward; findLast/findLastIndex backward.
                let backward = name == "findLast" || name == "findLastIndex";
                let mut i: u64 = 0;
                while i < len {
                    let k = if backward { len - 1 - i } else { i };
                    let val = self.array_iter_get_u64(this, k)?.unwrap_or(Value::UNDEFINED);
                    self.host_result_roots[slot] = val;
                    let r = self.run_cb_elem(native, win, cb, &[val, idxv(k), this], this_arg)?;
                    if self.truthy(r) {
                        return Ok(Some(match name {
                            "find" | "findLast" => val,
                            _ => idxv(k),
                        }));
                    }
                    i += 1;
                }
                Ok(Some(match name {
                    "find" | "findLast" => Value::UNDEFINED,
                    _ => Value::num(-1.0),
                }))
            }
            "reduce" | "reduceRight" => {
                let right = name == "reduceRight";
                if len > crate::vm::MAX_DENSE_ARRAY_LEN as u64
                    && matches!(self.heap.get(this.heap_index()), HeapObj::Object(_))
                {
                    let mut keys: Vec<u64> = match self.heap.get(this.heap_index()) {
                        HeapObj::Object(m) => m
                            .keys_iter()
                            .filter_map(|k| {
                                k.parse::<u64>()
                                    .ok()
                                    .filter(|n| n.to_string() == *k && *n < len)
                            })
                            .collect(),
                        _ => Vec::new(),
                    };
                    keys.sort_unstable();
                    if right {
                        keys.reverse();
                    }
                    let mut acc = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                    let mut started = args.len() >= 2;
                    for k in keys {
                        let kv = Value::num(k as f64);
                        let val = self.get_index(this, kv)?;
                        if !started {
                            acc = val;
                            started = true;
                        } else {
                            acc = self.run_cb_elem(native, win, cb, &[acc, val, kv, this], Value::UNDEFINED)?;
                        }
                        self.host_result_roots[slot] = acc;
                    }
                    if !started {
                        return Err(Thrown::from_static(
                            "TypeError: Reduce of empty array with no initial value",
                        ));
                    }
                    return Ok(Some(acc));
                }
                let mut acc = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                let mut started = args.len() >= 2;
                // The visit order is counted, not collected: a Vec of every
                // index was `len` words up front, before the first callback.
                let walk = IndexWalk::new(0, len, right);
                for k in walk.indices() {
                    let val = match self.array_walk_get(this, k, &walk)? {
                        Some(v) => v,
                        None => continue,
                    };
                    if !started {
                        acc = val;
                        started = true;
                    } else {
                        acc = self.run_cb_elem(native, win, cb, &[acc, val, idxv(k), this], Value::UNDEFINED)?;
                    }
                    self.host_result_roots[slot] = acc;
                }
                if !started {
                    return Err(Thrown::from_static(
                        "TypeError: Reduce of empty array with no initial value",
                    ));
                }
                Ok(Some(acc))
            }
            _ => Ok(None),
        }
    }

    /// Capture length once and coerce fromIndex once. Only then choose between
    /// the current dense store, a sparse scan and the observable index protocol.
    fn array_search(
        &mut self,
        idx: u32,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, Thrown> {
        let this = Value::heap(idx);
        let search = args.first().copied().unwrap_or(Value::UNDEFINED);
        let includes = name == "includes";
        let miss = if includes { Value::bool(false) } else { Value::int(-1) };
        let array = matches!(self.heap.get(idx), HeapObj::Array(_)) && !self.arguments_objs.contains_key(&idx);
        let len = if array {
            self.js_array_len(idx) as i64
        } else {
            let lv = self.get_prop(this, "length")?;
            // ToLength on an array-like receiver can reach 2^53-1.
            self.to_number_strict(lv)?.clamp(0.0, 9_007_199_254_740_991.0) as i64
        };
        if len == 0 {
            return Ok(Some(miss));
        }
        let from = args.get(1).map(|&v| self.to_integer_or_zero(v)).transpose()?;
        let reverse = name == "lastIndexOf";
        let mut range = search_range(len, from, reverse);
        if range.is_empty() {
            return Ok(Some(miss));
        }
        if array {
            if self.array_is_virtual(idx) {
                if let Some(r) = self.virtual_array_search(idx, name, search, range.clone())? {
                    return Ok(Some(r));
                }
            } else if !self.array_elements_overlaid(idx) && !self.proto_of.contains_key(&idx) {
                #[cfg(jit_native)]
                self.settle_arr_stub_mirrors(idx);
                if let HeapObj::Array(items) = self.heap.get(idx) {
                    // Coercion may have shortened the array. Missing trailing
                    // indices act like holes, even when the entire range vanished.
                    let end = range.end as usize;
                    let start = (range.start as usize).min(items.len());
                    let slice = &items[start..end.min(items.len())];
                    let tail = end > items.len();
                    if !self.array_proto_has_index || (!tail && !Value::any_hole(slice)) {
                        if tail && includes && search.is_undefined() {
                            return Ok(Some(Value::bool(true)));
                        }
                        let (found, read) = self.search_slice(slice, start, name, search);
                        self.charge_native_work(read as u64)?;
                        return Ok(Some(found));
                    }
                }
            }
        }
        self.admit_lookups((range.end - range.start) as u64)?;
        let idxv = |k: i64| Value::num(k as f64);
        while let Some(k) = if reverse { range.next_back() } else { range.next() } {
            // Only includes reads holes. HasProperty and Get may invoke
            // distinct Proxy traps, so keep them in this order.
            if !includes && !self.has_property_dyn(this, idxv(k))? {
                continue;
            }
            let v = self.get_index(this, idxv(k))?;
            if includes {
                if self.same_value_zero(v, search) {
                    return Ok(Some(Value::bool(true)));
                }
            } else if self.values_strict_eq(v, search) {
                return Ok(Some(idxv(k)));
            }
        }
        Ok(Some(miss))
    }

    /// The indices in `[lo, hi)` a VIRTUAL array holds, ascending: its dense
    /// store's non-hole slots and its overlay's index keys. A per-index walk
    /// of a virtual array is O(length) — minutes at `length = 2**32 - 1` for
    /// one element — while every index this leaves out is provably absent: no
    /// indexed property on the prototype chain (the protector, no replaced
    /// prototype), not an arguments object, and no accessor in the overlay, so
    /// reading the present elements has no side effect that could add or
    /// remove one. `None` when any of that does not hold.
    ///
    /// The indices are `u32` (an array index is below 2^32 - 1) so that their
    /// sort is the one the other `u32` sorts use, not a copy of its own.
    fn virtual_array_present(&self, idx: u32, lo: usize, hi: usize) -> Option<Vec<u32>> {
        if self.array_proto_has_index
            || self.proto_of.contains_key(&idx)
            || self.arguments_objs.contains_key(&idx)
        {
            return None;
        }
        let mut present: Vec<u32> = match self.heap.get(idx) {
            HeapObj::Array(items) => (lo.min(items.len())..hi.min(items.len()))
                .filter(|&i| !items[i].is_hole())
                .map(|i| i as u32)
                .collect(),
            _ => return None,
        };
        if let Some(m) = self.arr_props.get(&idx) {
            for (i, k) in m.slot_keys() {
                let Some(ki) = canonical_index_str(k) else {
                    continue;
                };
                if ki >= 4_294_967_295 {
                    continue;
                }
                if m.attr_at(i).accessor {
                    return None;
                }
                if ki >= lo && ki < hi {
                    present.push(ki as u32);
                }
            }
        }
        present.sort_unstable();
        present.dedup();
        Some(present)
    }

    /// indexOf / lastIndexOf / includes over a VIRTUAL array, visiting only the
    /// indices it holds (see `virtual_array_present`). An absent index is
    /// skipped by indexOf/lastIndexOf and reads `undefined` for includes.
    /// `None` hands the call to the per-index protocol.
    fn virtual_array_search(
        &mut self,
        idx: u32,
        name: &str,
        search: Value,
        range: std::ops::Range<i64>,
    ) -> Result<Option<Value>, Thrown> {
        let this = Value::heap(idx);
        let (lo, hi) = (range.start as usize, range.end as usize);
        let Some(mut present) = self.virtual_array_present(idx, lo, hi) else {
            return Ok(None);
        };
        let is_includes = name == "includes";
        if is_includes && search == Value::UNDEFINED && present.len() < hi - lo {
            return Ok(Some(Value::bool(true)));
        }
        if name == "lastIndexOf" {
            present.reverse();
        }
        for k in present {
            let v = self.get_index(this, Value::num(k as f64))?;
            let hit = if is_includes {
                self.same_value_zero(v, search)
            } else {
                self.values_strict_eq(v, search)
            };
            if hit {
                return Ok(Some(if is_includes {
                    Value::bool(true)
                } else {
                    Value::num(k as f64)
                }));
            }
        }
        Ok(Some(if is_includes {
            Value::bool(false)
        } else {
            Value::int(-1)
        }))
    }

    /// `Array.prototype.copyWithin` against an array-like *object* via the generic
    /// Get/Set/HasProperty/DeletePropertyOrThrow protocol, so it propagates abrupt
    /// completions (a throwing length/index coercion, or a non-configurable target
    /// that can't be deleted → TypeError). Real arrays use the dense fast path.
    pub(crate) fn array_like_copy_within(
        &mut self,
        this: Value,
        args: &[Value],
    ) -> Result<Option<Value>, Thrown> {
        let _gc = self.gc_lock_guard();
        let lv = self.get_prop(this, "length")?;
        let lenf = self.to_number_strict(lv)?;
        // ToLength: clamp to [0, 2^53-1].
        let len: i64 = if lenf.is_nan() || lenf <= 0.0 {
            0
        } else {
            lenf.floor().min(9_007_199_254_740_991.0) as i64
        };
        let rel = |i: i64| -> i64 {
            if i < 0 {
                (len + i).max(0)
            } else {
                i.min(len)
            }
        };
        let arg0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        let mut to = rel(self.to_integer_or_zero(arg0)?);
        let s0 = if args.len() >= 2 {
            self.to_integer_or_zero(args[1])?
        } else {
            0
        };
        let mut from = rel(s0);
        let e0 = if args.len() >= 3 && args[2] != Value::UNDEFINED {
            self.to_integer_or_zero(args[2])?
        } else {
            len
        };
        let mut count = (rel(e0) - from).min(len - to).max(0);
        self.admit_lookups(count as u64)?;
        let mut dir = 1i64;
        if from < to && to < from + count {
            dir = -1;
            from += count - 1;
            to += count - 1;
        }
        while count > 0 {
            let fk = Value::num(from as f64);
            // HasProperty must dispatch a Proxy `has` trap and propagate its abrupt
            // completion (the &self has_property swallows both).
            if self.has_property_dyn(this, fk)? {
                let v = self.get_index(this, fk)?;
                // Set(O, to, v, THROW) — same reason as `fill`: copyWithin on a
                // frozen array must raise, not silently drop the write.
                self.set_index(this, Value::num(to as f64), v, true)?;
            } else {
                let deleted = self.delete_property(this, &to.to_string())?;
                if !self.truthy(deleted) {
                    return Err(Thrown::join(&[
                        "TypeError: cannot delete property '",
                        &to.to_string(),
                        "'",
                    ]));
                }
            }
            from += dir;
            to += dir;
            count -= 1;
        }
        Ok(Some(this))
    }

    /// `Array.prototype.fill` against an array-like *object* via Set, so a
    /// throwing setter, a non-writable/frozen slot, a symbol length, or a
    /// throwing index coercion propagates (abrupt completion). Real arrays use
    /// the dense fast path.
    pub(crate) fn array_like_fill(
        &mut self,
        this: Value,
        args: &[Value],
    ) -> Result<Option<Value>, Thrown> {
        let _gc = self.gc_lock_guard();
        let lv = self.get_prop(this, "length")?;
        let lenf = self.to_number_strict(lv)?;
        let len: i64 = if lenf.is_nan() || lenf <= 0.0 {
            0
        } else {
            lenf.floor().min(9_007_199_254_740_991.0) as i64
        };
        let rel = |i: i64| -> i64 {
            if i < 0 {
                (len + i).max(0)
            } else {
                i.min(len)
            }
        };
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        let s0 = if args.len() >= 2 {
            self.to_integer_or_zero(args[1])?
        } else {
            0
        };
        let mut k = rel(s0);
        let e0 = if args.len() >= 3 && args[2] != Value::UNDEFINED {
            self.to_integer_or_zero(args[2])?
        } else {
            len
        };
        let end = rel(e0);
        self.admit_lookups(end.saturating_sub(k) as u64)?;
        while k < end {
            // Set(O, Pk, value, THROW) — the `true` matters: a non-writable
            // element or a non-extensible receiver must raise a TypeError, not
            // be dropped. `fill` on a frozen array silently succeeded.
            self.set_index(this, Value::num(k as f64), value, true)?;
            k += 1;
        }
        Ok(Some(this))
    }

    // ── generic (array-like) mutators: the abstract Get/Set/HasProperty/
    // DeletePropertyOrThrow + ToLength(length)/Set(length) protocol, so
    // `Array.prototype.<m>.call({0:…, length:n}, …)` mutates a plain object. Real
    // arrays use the dense fast paths in `array_method`; these run only for a
    // non-array `this`. ──

    /// ToLength(Get(O, "length")) — clamped to [0, 2^53-1].
    fn al_len(&mut self, this: Value) -> Result<i64, Thrown> {
        let lv = self.get_prop(this, "length")?;
        let lenf = self.to_number_strict(lv)?;
        Ok(if lenf.is_nan() || lenf <= 0.0 {
            0
        } else {
            lenf.floor().min(9_007_199_254_740_991.0) as i64
        })
    }
    /// Set(O, "length", n, true).
    fn al_set_len(&mut self, this: Value, n: i64) -> Result<(), Thrown> {
        self.set_prop(this, "length", Value::num(n as f64), true)?;
        Ok(())
    }
    /// HasProperty(O, i) — proxy-aware (dispatches a Proxy `has` trap).
    fn al_has(&mut self, this: Value, i: i64) -> Result<bool, Thrown> {
        self.has_property_dyn(this, Value::num(i as f64))
    }
    fn al_get(&mut self, this: Value, i: i64) -> Result<Value, Thrown> {
        self.get_index(this, Value::num(i as f64))
    }
    fn al_set(&mut self, this: Value, i: i64, v: Value) -> Result<(), Thrown> {
        self.set_index(this, Value::num(i as f64), v, true)
    }
    /// DeletePropertyOrThrow(O, i).
    fn al_del(&mut self, this: Value, i: i64) -> Result<(), Thrown> {
        let r = self.delete_property(this, &i.to_string())?;
        if !self.truthy(r) {
            return Err(Thrown::join(&[
                "TypeError: Cannot delete property '",
                &i.to_string(),
                "' of an array-like object",
            ]));
        }
        Ok(())
    }

    pub(crate) fn array_like_mutate(
        &mut self,
        this: Value,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, Thrown> {
        const MAX_SAFE: i64 = 9_007_199_254_740_991;
        let _gc = self.gc_lock_guard();
        let len = self.al_len(this)?;
        let r = match name {
            "push" => {
                let argc = args.len() as i64;
                if len + argc > MAX_SAFE {
                    return Err(Thrown::from_static("TypeError: Array length exceeds the maximum"));
                }
                let mut n = len;
                for &item in args {
                    self.al_set(this, n, item)?;
                    n += 1;
                }
                self.al_set_len(this, n)?;
                Value::num(n as f64)
            }
            "pop" => {
                if len == 0 {
                    self.al_set_len(this, 0)?;
                    Value::UNDEFINED
                } else {
                    let i = len - 1;
                    let el = self.al_get(this, i)?;
                    self.al_del(this, i)?;
                    self.al_set_len(this, i)?;
                    el
                }
            }
            "shift" => {
                self.admit_lookups(len.saturating_sub(1).max(0) as u64)?;
                if len == 0 {
                    self.al_set_len(this, 0)?;
                    Value::UNDEFINED
                } else {
                    let first = self.al_get(this, 0)?;
                    let mut k = 1;
                    while k < len {
                        if self.al_has(this, k)? {
                            let v = self.al_get(this, k)?;
                            self.al_set(this, k - 1, v)?;
                        } else {
                            self.al_del(this, k - 1)?;
                        }
                        k += 1;
                    }
                    self.al_del(this, len - 1)?;
                    self.al_set_len(this, len - 1)?;
                    first
                }
            }
            "unshift" => {
                let argc = args.len() as i64;
                if argc > 0 {
                    self.admit_lookups(len as u64)?;
                    if len + argc > MAX_SAFE {
                        return Err(Thrown::from_static("TypeError: Array length exceeds the maximum"));
                    }
                    let mut k = len;
                    while k > 0 {
                        let from = k - 1;
                        let to = k + argc - 1;
                        if self.al_has(this, from)? {
                            let v = self.al_get(this, from)?;
                            self.al_set(this, to, v)?;
                        } else {
                            self.al_del(this, to)?;
                        }
                        k -= 1;
                    }
                    let mut j = 0i64;
                    for &item in args {
                        self.al_set(this, j, item)?;
                        j += 1;
                    }
                }
                let newlen = len + argc;
                self.al_set_len(this, newlen)?;
                Value::num(newlen as f64)
            }
            "reverse" => {
                let middle = len / 2;
                self.admit_lookups(middle as u64)?;
                let mut lower = 0;
                while lower != middle {
                    let upper = len - lower - 1;
                    let lower_exists = self.al_has(this, lower)?;
                    let lower_val = if lower_exists {
                        self.al_get(this, lower)?
                    } else {
                        Value::UNDEFINED
                    };
                    let upper_exists = self.al_has(this, upper)?;
                    let upper_val = if upper_exists {
                        self.al_get(this, upper)?
                    } else {
                        Value::UNDEFINED
                    };
                    match (lower_exists, upper_exists) {
                        (true, true) => {
                            self.al_set(this, lower, upper_val)?;
                            self.al_set(this, upper, lower_val)?;
                        }
                        (false, true) => {
                            self.al_set(this, lower, upper_val)?;
                            self.al_del(this, upper)?;
                        }
                        (true, false) => {
                            self.al_del(this, lower)?;
                            self.al_set(this, upper, lower_val)?;
                        }
                        (false, false) => {}
                    }
                    lower += 1;
                }
                this
            }
            "splice" => {
                let relative_start =
                    self.to_integer_or_zero(args.first().copied().unwrap_or(Value::UNDEFINED))?;
                let actual_start = if relative_start < 0 {
                    len.saturating_add(relative_start).max(0)
                } else {
                    relative_start.min(len)
                };
                let (insert_count, actual_delete) = if args.is_empty() {
                    (0i64, 0i64)
                } else if args.len() == 1 {
                    (0, len - actual_start)
                } else {
                    let dc = self.to_integer_or_zero(args[1])?;
                    (args.len() as i64 - 2, dc.max(0).min(len - actual_start))
                };
                if len - actual_delete + insert_count > MAX_SAFE {
                    return Err(Thrown::from_static("TypeError: Array length exceeds the maximum"));
                }
                let shifted_tail = if insert_count == actual_delete {
                    0
                } else {
                    len.saturating_sub(actual_start)
                };
                let work = actual_delete.checked_add(shifted_tail).ok_or_else(|| {
                    Thrown::from_static("RangeError: native builtin iteration limit exceeded")
                })?;
                self.admit_lookups(work as u64)?;
                // Step 9: ArraySpeciesCreate(O, actualDeleteCount) runs BEFORE any
                // element read; the no-species ArrayCreate path rejects > 2^32-1
                // immediately (a 2^32-length receiver must not loop 4e9 reads).
                // The count goes over as u64: `as usize` truncated it on a
                // 32-bit host (2^32 to 0, 2^53-1 to 2^32-1).
                let species_target =
                    self.array_species_create(this, actual_delete.max(0) as u64)?;
                if species_target.is_none() && actual_delete > 4_294_967_295 {
                    return Err(Thrown::from_static("RangeError: Invalid array length"));
                }
                let a = match species_target {
                    Some(a) => {
                        // STREAM the deleted elements: Has/Get then DEFINE on A
                        // per element (absent indices stay absent on A).
                        let mut k = 0;
                        while k < actual_delete {
                            let from = actual_start + k;
                            if self.al_has(this, from)? {
                                let v = self.al_get(this, from)?;
                                self.create_data_property_or_throw(a, k as u64, v)?;
                            }
                            k += 1;
                        }
                        self.set_prop(a, "length", Value::num(actual_delete.max(0) as f64), true)?;
                        a
                    }
                    None => {
                        self.preflight_materialized_array(actual_delete.max(0) as usize)?;
                        let mut deleted: Vec<Value> =
                            Vec::with_capacity((actual_delete.max(0) as usize).min(4096));
                        let mut k = 0;
                        while k < actual_delete {
                            let from = actual_start + k;
                            deleted.push(if self.al_has(this, from)? {
                                self.al_get(this, from)?
                            } else {
                                Value::HOLE
                            });
                            k += 1;
                        }
                        // ArrayCreate in the CURRENT realm — see alloc_array_current_realm.
                        self.alloc_array_current_realm(deleted)
                    }
                };
                // Shift the tail to make room for the inserted items.
                if insert_count < actual_delete {
                    let mut k = actual_start;
                    while k < len - actual_delete {
                        let from = k + actual_delete;
                        let to = k + insert_count;
                        if self.al_has(this, from)? {
                            let v = self.al_get(this, from)?;
                            self.al_set(this, to, v)?;
                        } else {
                            self.al_del(this, to)?;
                        }
                        k += 1;
                    }
                    let mut k = len;
                    while k > len - actual_delete + insert_count {
                        self.al_del(this, k - 1)?;
                        k -= 1;
                    }
                } else if insert_count > actual_delete {
                    let mut k = len - actual_delete;
                    while k > actual_start {
                        let from = k + actual_delete - 1;
                        let to = k + insert_count - 1;
                        if self.al_has(this, from)? {
                            let v = self.al_get(this, from)?;
                            self.al_set(this, to, v)?;
                        } else {
                            self.al_del(this, to)?;
                        }
                        k -= 1;
                    }
                }
                // Insert the new items (args[2..]).
                let items: &[Value] = if args.len() > 2 { &args[2..] } else { &[] };
                let mut k = actual_start;
                for &item in items {
                    self.al_set(this, k, item)?;
                    k += 1;
                }
                self.al_set_len(this, len - actual_delete + insert_count)?;
                a
            }
            _ => return Ok(None),
        };
        Ok(Some(r))
    }

    /// `fill` on a VIRTUAL array, written into the dense store: grow it (with
    /// holes) to the fill's end and store the value over `[start, end)`. When
    /// the end is the JS length the array stops being virtual, so the idiom
    /// `new Array(2e6).fill(0)` leaves an ordinary dense array behind — every
    /// fast path, and the JIT, can use it again.
    ///
    /// `None` hands the call to the generic Set protocol, whenever this could
    /// be observed differently: a start/end argument whose coercion runs code,
    /// an element overlay or integrity flag on the array, a prototype that
    /// could intercept a Set on a hole. An end past
    /// `MAX_MATERIALIZED_ARRAY_LEN` also goes generic when the range beyond
    /// the store is short, and is a RangeError when it is not.
    fn fill_virtual_array_dense(
        &mut self,
        idx: u32,
        args: &[Value],
    ) -> Result<Option<Value>, Thrown> {
        let plain = |v: Option<&Value>| v.map_or(true, |v| *v == Value::UNDEFINED || v.is_number());
        if !plain(args.get(1))
            || !plain(args.get(2))
            || self.array_elements_overlaid(idx)
            || self.array_proto_has_index
            || self.proto_of.contains_key(&idx)
            || self.arguments_objs.contains_key(&idx)
        {
            return Ok(None);
        }
        let js_len = self.js_array_len(idx);
        let len = js_len as f64;
        // ToIntegerOrInfinity of a Number, then the relative-index clamp.
        let rel = |v: Option<&Value>, absent: f64| -> f64 {
            match v {
                Some(v) if v.is_number() => {
                    let n = v.as_f64();
                    let n = if n.is_nan() { 0.0 } else { n.trunc() };
                    if n < 0.0 {
                        (len + n).max(0.0)
                    } else {
                        n.min(len)
                    }
                }
                _ => absent,
            }
        };
        let start = rel(args.get(1), 0.0) as usize;
        let end = rel(args.get(2), len) as usize;
        let dense = match self.heap.get(idx) {
            HeapObj::Array(items) => items.len(),
            _ => return Ok(None),
        };
        if end > crate::vm::MAX_MATERIALIZED_ARRAY_LEN {
            // The store cannot grow that far. The generic Sets grow it up to
            // the dense cap, and every write past that becomes a string-keyed
            // overlay property: a short tail is cheap that way, but
            // `new Array(3e7).fill(0)` ran for seconds building gigabytes of
            // them. Refuse a long one like every other materialization.
            let overlaid = end.saturating_sub(start.max(dense).max(crate::vm::MAX_DENSE_ARRAY_LEN));
            if overlaid > crate::vm::MAX_DENSE_ARRAY_LEN {
                return Err(Thrown::from_static(
                    "RangeError: array length exceeds the engine's dense-array limit",
                ));
            }
            return Ok(None);
        }
        if start < end {
            if end > dense {
                self.preflight_materialized_array(end)?;
            }
            let val = args.first().copied().unwrap_or(Value::UNDEFINED);
            self.heap.write_barrier_val(idx, val);
            if let HeapObj::Array(items) = self.heap.get_mut(idx) {
                if end > items.len() {
                    items
                        .try_reserve_exact(end - items.len())
                        .map_err(|_| Thrown::from_static("RangeError: array allocation failed"))?;
                    items.resize(end, Value::HOLE);
                }
                items[start..end].fill(val);
                if end == js_len {
                    self.array_js_len.remove(&idx);
                }
            }
            // The key set (holes became elements) and possibly the length
            // representation changed; see `array_apply_length`.
            self.heap.bump_version(idx);
        }
        Ok(Some(Value::heap(idx)))
    }

    /// `find` / `findIndex` / `some` / `every` (`kind`) of Array `idx`, once
    /// `array_method`'s routing (or `array_cb_lane`'s) found its elements
    /// readable where they are. It holds the collector's lock itself, as
    /// `array_each` does, and each predicate call releases it.
    #[inline(never)]
    pub(crate) fn array_scan(
        &mut self,
        idx: u32,
        kind: ScanKind,
        args: &[Value],
        done: Option<CbDone>,
    ) -> Result<Option<Value>, Thrown> {
        let _gc = self.gc_lock_guard();
        let cb = args.first().copied().unwrap_or(Value::UNDEFINED);
        // IsCallable(callback) is checked before any iteration, so an empty
        // array with a non-callable predicate still throws (spec step 3/4).
        if !self.is_callable(cb) {
            return Err(Thrown::join3("TypeError: ", kind.name(), " predicate is not a function"));
        }
        let this_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let receiver = Value::heap(idx);
        // `len` is captured once; each element is read LIVE (a callback may
        // mutate it or shorten the array). For an index now past the live
        // length: `find`/`findIndex` still visit it with `undefined` (they do
        // not HasProperty-skip), while `some`/`every` skip it.
        let len = match (done, self.heap.get(idx)) {
            (Some(d), _) => d.len,
            (None, HeapObj::Array(items)) => items.len(),
            _ => 0,
        };
        if len == 0 {
            return Ok(Some(kind.rest()));
        }
        // The dense kernels and callback windows pass signed i32 indices.
        // Only a 64-bit host can materialize this many Value slots.
        if usize::BITS > 32 && len > i32::MAX as usize {
            drop(_gc);
            return self.array_like_iterate(receiver, kind.name(), args);
        }
        // Pure-Rust fast lane for intrinsic `Boolean` predicates
        // (e.g. `arr.find(Boolean)`, `arr.some(Boolean)`): `Boolean`
        // ignores `thisArg`, never allocates, and cannot mutate `arr`.
        if done.is_none()
            && self.global_fn_is_intrinsic(crate::bytecode::GlobalFn::Boolean, cb)
            && !self.array_proto_has_index
            && !self.proto_of.contains_key(&idx)
        {
            let mut hit: Option<Value> = None;
            if let HeapObj::Array(items) = self.heap.get(idx) {
                let n = len.min(items.len());
                for (i, &v) in items[..n].iter().enumerate() {
                    if v.is_hole() {
                        continue;
                    }
                    let t = self.truthy(v);
                    hit = kind.hit(t, v, i);
                    if hit.is_some() {
                        break;
                    }
                }
            }
            return Ok(Some(hit.unwrap_or_else(|| kind.rest())));
        }
        // A kernel-eligible predicate (`compile_scan_kernel`) over a
        // dense Array with no index overlay runs the leading elements
        // natively; the loop below goes on where it stopped short
        // (a hole, a non-number, a non-Bool result).
        #[cfg(jit_native)]
        let start = match done {
            Some(d) => d.at,
            None if !self.cb_kernel_ok(cb, len) => 0,
            None => match self.scan_kernel_run(kind.name(), idx, cb, this_arg, len) {
                ScanRun::Answer(v) => return Ok(Some(v)),
                ScanRun::From(i) => i,
            },
        };
        #[cfg(jit_native)]
        let start = if done.is_none() && start < len && len <= i32::MAX as usize {
            if let Some((bridge, d3_entry, cb_idx)) = self.d3_cb_target(cb) {
                let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
                let this_bits = this_arg.bits();
                let recv_bits = receiver.bits();
                let mut i = start;
                while i < len {
                    if self.heap.gc_requested() {
                        break;
                    }
                    let Some(v) = self.array_live_element(idx, i) else {
                        break;
                    };
                    let r_bits = bridge(
                        d3_entry,
                        vm_ptr,
                        this_bits,
                        cb_idx,
                        v.bits(),
                        Value::int(i as i32).bits(),
                        recv_bits,
                    );
                    if r_bits == crate::codegen::SELF_CALL_DEOPT {
                        break;
                    }
                    let t = self.truthy(Value::from_bits(r_bits));
                    if let Some(answer) = kind.hit(t, v, i) {
                        return Ok(Some(answer));
                    }
                    i += 1;
                }
                if i == len {
                    return Ok(Some(kind.rest()));
                }
                i
            } else {
                start
            }
        } else {
            start
        };
        #[cfg(not(jit_native))]
        let start = done.map_or(0, |d| d.at);
        // A completed native scan needs no callback window.
        if start >= len {
            return Ok(Some(kind.rest()));
        }
        // A compiled predicate runs over one reused window, as the
        // all-elements driver's callback does; every exit releases it.
        let (native, win) = self.open_cb_window(cb, this_arg);
        let mut found: Result<Option<Value>, Thrown> = Ok(None);
        // Each predicate call runs with this method's lock released
        // (`Vm::gc_unlock`): the predicate, its `this`, the receiver
        // and the element it is asked about (`find` answers with it)
        // are rooted across it.
        let callback_roots = self.host_result_roots.len();
        if let Err(e) = self.reserve_host_roots(4) {
            found = Err(e);
        } else {
            for held in [cb, this_arg, receiver] {
                self.push_host_root(held);
            }
        }
        let element_root = self.host_result_roots.len();
        for i in start..len {
            if found.is_err() {
                break;
            }
            let v = match self.array_iter_get(receiver, i) {
                Ok(Some(v)) => v,
                Ok(None) => {
                    if matches!(kind, ScanKind::Any | ScanKind::All) {
                        continue;
                    }
                    Value::UNDEFINED
                }
                Err(e) => {
                    found = Err(e);
                    break;
                }
            };
            let args = [v, Value::int(i as i32), receiver];
            self.host_result_roots.truncate(element_root);
            self.push_host_root(v);
            let called = {
                let _open = self.gc_unlock(1);
                self.run_cb_elem(&native, win, cb, &args, this_arg)
            };
            let r = match called {
                Ok(r) => r,
                Err(e) => {
                    found = Err(e);
                    break;
                }
            };
            let t = self.truthy(r);
            let hit = kind.hit(t, v, i);
            if hit.is_some() {
                found = Ok(hit);
                break;
            }
        }
        self.regs.truncate(win);
        self.host_result_roots.truncate(callback_roots);
        Ok(Some(found?.unwrap_or_else(|| kind.rest())))
    }

    /// Forward reduction on a real array without overlaid or virtual elements.
    /// Keep the original argument count so an explicit undefined seeds the fold.
    fn array_reduce(&mut self, idx: u32, args: &[Value], done: Option<CbDone>) -> Result<Option<Value>, Thrown> {
        let gc = self.gc_lock_guard();
        let cb = args.first().copied().unwrap_or(Value::UNDEFINED);
        if !self.is_callable(cb) {
            return Err(Thrown::from_static(
                "TypeError: Reduce callback is not a function",
            ));
        }
        let has_init = args.len() >= 2;
        // A hole at index zero with no seed needs the full
        // HasProperty search for the first present element.
        let (snapshot_len, first) = match (done, self.heap.get(idx)) {
            (Some(d), _) => (d.len, None),
            (None, HeapObj::Array(items)) => (items.len(), items.first().copied()),
            _ => (0, None),
        };
        if usize::BITS > 32 && snapshot_len > i32::MAX as usize {
            drop(gc);
            return self.array_like_iterate(Value::heap(idx), "reduce", args);
        }
        // Seed + first index to process: with an initial value, start at
        // element 0; otherwise the first element seeds and we start at 1.
        let first_at = done.map_or(if has_init { 0 } else { 1 }, |d| d.at);
        #[cfg(jit_native)]
        let mut start = first_at;
        #[cfg(not(jit_native))]
        let start = first_at;
        let mut acc = if let Some(d) = done {
            d.kept[0]
        } else if has_init {
            args[1]
        } else if let Some(first) = first {
            if first.is_hole() {
                drop(gc);
                return self.array_like_iterate(Value::heap(idx), "reduce", args);
            }
            first
        } else {
            return Err(Thrown::from_static(
                "TypeError: Reduce of empty array with no initial value",
            ));
        };
        #[cfg(not(jit_native))]
        let numeric_callback = self
            .numeric_callback_plan(cb)
            .filter(|p| *p == NumericCallback::ReduceAdd);

        // Fused native reduce kernel: inline the `(acc, element)`
        // callback into a native loop over the leading numeric run — no
        // per-element call. On a guard bail it returns the index reached
        // and the accumulated value (via the in/out acc pointer); the
        // per-element tail below finishes `[start, len)` correctly.
        #[cfg(jit_native)]
        if done.is_none()
            && self.jit_fused_ok()
            && self.jit_recurse_depth == 0
            && self.cb_kernel_ok(cb, snapshot_len)
            && cb.is_heap()
            && start < snapshot_len
            && acc.is_number()
            && matches!(
                self.heap.get(idx),
                HeapObj::Array(items) if items.get(start).is_some_and(|v| v.is_number())
            )
        {
            if let Some((fid, ups)) = self.heap.as_callable(cb.heap_index()) {
                if let Some((upv, n_up)) = self.kernel_upvals(ups) {
                    let proto: *const crate::bytecode::FuncProto = self.func(fid as usize);
                    // SAFETY: immutable program functions; raw ptr dodges
                    // the jit-vs-program borrow conflict (as elsewhere).
                    let proto_ref = unsafe { &*proto };
                    // The callback's registers, then its captured values.
                    let upv_base = crate::codegen::kernel_upv_base(proto_ref);
                    let reg_count = upv_base + n_up;
                    // The reduce kernel passes only (acc, element); a
                    // callback that declares the 3rd (index) / 4th (array)
                    // param or uses `arguments` must take the per-element
                    // path so those args are supplied.
                    let kernel_entry = if proto_ref.param_count >= 3
                        || proto_ref.arguments_reg.is_some()
                    {
                        None
                    } else {
                        self.jit.reduce_kernel(fid, proto_ref)
                    };
                    if let Some(entry) = kernel_entry {
                        let win = self.regs.len();
                        if !self.regs_would_overflow(win + reg_count) {
                            self.regs.resize(win + reg_count, Value::UNDEFINED);
                            for (k, &v) in upv[..n_up].iter().enumerate() {
                                self.regs[win + upv_base + k] = v;
                            }
                            let count = snapshot_len - start;
                            let window_ptr =
                                unsafe { self.regs.as_mut_ptr().add(win) } as *mut u64;
                            let snap_ptr = match self.heap.get(idx) {
                                HeapObj::Array(items) if items.len() >= snapshot_len
                                    && !Value::any_hole(&items[start..snapshot_len]) => {
                                    Some(unsafe { items.as_ptr().add(start) } as *const u64)
                                }
                                _ => None,
                            };
                            if let Some(snap_ptr) = snap_ptr {
                                let mut acc_bits = acc.bits();
                                // SAFETY: valid win64 reduce kernel; window has
                                // reg_count slots; acc_bits is a live u64;
                                // call-free ⇒ none of these pointers move.
                                #[cfg(target_arch = "aarch64")]
let kernel = |a0: *mut u64, a1: *const u64, a2: usize, a3: *mut u64| -> usize { #[allow(unused_unsafe)] unsafe { crate::codegen::a64::enter(entry as usize, [a0 as u64, a1 as u64, a2 as u64, a3 as u64, 0, 0, 0]) as usize } };
#[cfg(not(target_arch = "aarch64"))]
let kernel: extern "efiapi" fn(
                                    *mut u64,
                                    *const u64,
                                    usize,
                                    *mut u64,
                                )
                                    -> usize = unsafe { core::mem::transmute(entry) };
                                let processed = kernel(
                                    window_ptr,
                                    snap_ptr,
                                    count,
                                    &mut acc_bits as *mut u64,
                                );
                                acc = Value::from_bits(acc_bits);
                                start += processed;
                            }
                            self.regs.truncate(win);
                        }
                    }
                }
            }
        }

        // Zero-window D3 direct reducer loop (`d3_proto_ok` already requires
        // `param_count <= 3`, `rest_reg.is_none()`, and `arguments_reg.is_none()`,
        // so a D3 reducer can never observe the 4th `array` argument).
        #[cfg(jit_native)]
        if done.is_none() && start < snapshot_len && snapshot_len <= i32::MAX as usize {
            if let Some((bridge, d3_entry, cb_idx)) = self.d3_cb_target(cb) {
                let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
                let undef_bits = Value::UNDEFINED.bits();
                let mut i = start;
                while i < snapshot_len {
                    if self.heap.gc_requested() {
                        break;
                    }
                    let Some(v) = self.array_live_element(idx, i) else {
                        break;
                    };
                    let r_bits = bridge(
                        d3_entry,
                        vm_ptr,
                        undef_bits,
                        cb_idx,
                        acc.bits(),
                        v.bits(),
                        Value::int(i as i32).bits(),
                    );
                    if r_bits == crate::codegen::SELF_CALL_DEOPT {
                        break;
                    }
                    acc = Value::from_bits(r_bits);
                    i += 1;
                }
                start = i;
            }
        }

        // Per-element tail: the whole array if no kernel ran, or just the
        // remainder after a kernel bail (nothing if it completed).
        if start >= snapshot_len {
            return Ok(Some(acc));
        }
        let (native, win) = self.open_cb_window(cb, Value::UNDEFINED);
        let mut err = None;
        let receiver = Value::heap(idx);
        // Each reducer call runs with this method's lock released
        // (`Vm::gc_unlock`): the reducer, the receiver and the
        // accumulator are rooted across it. (A reducer that takes
        // no parameter leaves the accumulator in no register.)
        let callback_roots = self.host_result_roots.len();
        if let Err(e) = self.reserve_host_roots(3) {
            err = Some(e);
        } else {
            self.push_host_root(cb);
            self.push_host_root(receiver);
        }
        let acc_root = self.host_result_roots.len();
        for i in start..snapshot_len {
            if err.is_some() {
                break;
            }
            // Live read; skip an index now past the live length (the callback
            // shortened the array) — reduce HasProperty-skips absent indices.
            let v = match self.array_iter_get(receiver, i) {
                Ok(Some(v)) => v,
                Ok(None) => continue,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            };
            let direct = {
                #[cfg(not(jit_native))]
                {
                    numeric_callback
                        .and_then(|plan| self.try_numeric_callback(plan, acc, v))
                }
                #[cfg(jit_native)]
                {
                    None
                }
            };
            let callback_result = match direct {
                Some(value) => Ok(value),
                None => {
                    let cbargs = [acc, v, Value::int(i as i32), receiver];
                    self.host_result_roots.truncate(acc_root);
                    self.push_host_root(acc);
                    let _open = self.gc_unlock(1);
                    self.run_cb_elem(&native, win, cb, &cbargs, Value::UNDEFINED)
                }
            };
            match callback_result {
                Ok(r) => acc = r,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        }
        if native.is_some() {
            self.regs.truncate(win);
        }
        self.host_result_roots.truncate(callback_roots);
        if let Some(e) = err {
            return Err(e);
        }
        Ok(Some(acc))
    }

    /// The driver of a callback method of a plain Array, for a caller that
    /// goes straight to it (`array_cb_run`). `name` is the intrinsic of that
    /// name (the caller's proof), and the receiver is one `array_method`
    /// would send to that driver after all its routing: an Array with no side
    /// table or virtual length. `None`: not one of those, and
    /// `array_method` answers.
    ///
    /// `array_method` asks a dozen routing questions of the name before its
    /// arms, and hands its result back through one more frame; the answer
    /// is three words written in memory, read again wide by each frame that
    /// passes it on, which waits for the narrower writes to land. A `some`
    /// over an empty class list spent 47 ns there and in the window it opened
    /// for a predicate it never called.
    #[inline]
    pub(crate) fn array_cb_lane(&self, idx: u32, name: &str) -> Option<CbLane> {
        self.array_cb_lane_for(idx, CbLane::of(name)?)
    }

    /// [`Self::array_cb_lane`] of a method already told by its name.
    #[inline(always)]
    pub(crate) fn array_cb_lane_for(&self, idx: u32, lane: CbLane) -> Option<CbLane> {
        if !array_cb_lane_enabled()
            || (!self.arr_props.is_empty() && self.arr_props.has_bloom(idx))
            || self.array_is_virtual(idx)
            || (cfg!(feature = "safe-sandbox") && self.array_has_holes(idx))
        {
            return None;
        }
        #[cfg(jit_native)]
        if crate::vm::array_arm_plain_fast_enabled() && self.heap.arr_mirror_live(idx) {
            return Some(lane);
        }
        if !matches!(self.heap.get(idx), HeapObj::Array(_)) {
            return None;
        }
        Some(lane)
    }

    /// `array_cb_lane`'s driver, called last by the function that asked: its
    /// result is written where that function's caller reads it.
    #[inline(always)]
    pub(crate) fn array_cb_run_plain(&mut self, idx: u32, lane: CbLane, args: &[Value]) -> Result<Option<Value>, Thrown> {
        match lane {
            CbLane::Reduce => self.array_reduce(idx, args, None),
            CbLane::Scan(kind) => self.array_scan(idx, kind, args, None),
            CbLane::Each(mode) => self.array_each_plain::<false>(
                idx,
                args.first().copied().unwrap_or(Value::UNDEFINED),
                mode,
                args.get(1).copied().unwrap_or(Value::UNDEFINED),
            ),
        }
    }

    #[inline(always)]
    pub(crate) fn array_cb_run(&mut self, idx: u32, lane: CbLane, args: &[Value]) -> Result<Option<Value>, Thrown> {
        match lane {
            CbLane::Reduce => self.array_reduce(idx, args, None),
            CbLane::Scan(kind) => self.array_scan(idx, kind, args, None),
            CbLane::Each(mode) => self.array_each(
                idx,
                args.first().copied().unwrap_or(Value::UNDEFINED),
                mode,
                args.get(1).copied().unwrap_or(Value::UNDEFINED),
            ),
        }
    }

    pub(crate) fn array_method(
        &mut self,
        idx: u32,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, Thrown> {
        // Suspend GC for the whole method: callback-driven arms (map/filter/
        // reduce/sort/…) hold un-rooted working sets across interpreter re-entry,
        // and the array-like path builds an un-rooted temp array. Non-callback
        // arms never reach a GC safe point, so the lock is free for them.
        // The arms that release it around each callback (`Vm::gc_unlock`)
        // root that working set instead.
        let arg0 = args.first().copied().unwrap_or(Value::UNDEFINED);
        if matches!(name, "indexOf" | "lastIndexOf" | "includes") {
            // A dense search runs no user code. One that can (an array-like's
            // getters, a `fromIndex` with a `valueOf`) holds only the receiver.
            if matches!(self.heap.get(idx), HeapObj::Array(_)) && args.get(1).is_none_or(|a| a.is_number()) {
                return self.array_search(idx, name, args);
            }
            return self
                .with_host_roots(&[Value::heap(idx), arg0], |vm| vm.array_search(idx, name, args));
        }
        let gc = self.gc_lock_guard();
        // `new Array(n).fill(x)` past the dense cap: the one idiom that turns a
        // VIRTUAL array (see MAX_DENSE_ARRAY_LEN) into a fully populated one.
        // Writing it through the generic Set protocol would put every element
        // past the cap in the string-keyed sparse overlay; build the dense store
        // instead, up to the fill's end, and let the dense arm below fill it.
        // Only when nothing can observe the difference: no overlay element to
        // collide with, no side table constraint on the writes, no prototype
        // that could intercept a Set on a hole.
        //
        // So does an arguments object whose `length` is no longer the count
        // its store has (`args_length_by_get`).
        let by_get = self.args_length_by_get(idx);
        let virtual_len = by_get || self.array_is_virtual(idx);
        if virtual_len && name == "fill" {
            if let Some(r) = self.fill_virtual_array_dense(idx, args)? {
                return Ok(Some(r));
            }
        }
        // Generic array methods accept an array-like `this`
        // (`Array.prototype.map.call({length:2, 0:'a', 1:'b'}, cb)`, or on a string).
        // For a non-array receiver, snapshot its `length` + indexed elements into a
        // temp array and run the (read-only) method against that. Mutating methods
        // still require a real array (they fall through to their HeapObj::Array arms).
        //
        // A VIRTUAL array takes the same generic protocol: every dense arm below
        // sizes its work from the Vec, which holds only a prefix of it, so they
        // silently answered for a truncated array. (`concat` and `sort` are not
        // in the generic list; their arms read `js_array_len` themselves.)
        //
        // `toSpliced` with a start or deleteCount that is not a Number takes it
        // too. Its spec order — length, then ToIntegerOrInfinity of both
        // (valueOf runs, a BigInt throws), then reads bounded by the ENTRY
        // length — is what the generic arm implements; the dense arm read
        // non-Number arguments as 0 and copied the array as it stood after the
        // coercions. A Number coerces without running code, so it stays dense.
        if virtual_len
            || (name == "toSpliced" && args.iter().take(2).any(|a| !a.is_number()))
            || !matches!(self.heap.get(idx), HeapObj::Array(_))
        {
            // Hole-skipping callback methods iterate the array-like object with
            // HasProperty per index (a dense snapshot would treat holes as
            // present-undefined and wrongly invoke the callback on them).
            if matches!(
                name,
                "map" | "filter" | "forEach" | "every" | "some" | "reduce" | "reduceRight"
            ) {
                drop(gc);
                return self.array_like_iterate(Value::heap(idx), name, args);
            }
            // copyWithin mutates an array-like in place via the generic protocol
            // (Get/Set/HasProperty/DeletePropertyOrThrow), propagating abrupt
            // completions a dense snapshot would swallow.
            if name == "copyWithin" {
                return self.array_like_copy_within(Value::heap(idx), args);
            }
            if name == "fill" {
                return self.array_like_fill(Value::heap(idx), args);
            }
            // The in-place mutators are generic over an array-like object: they
            // operate via the abstract ToLength(Get(O,"length")) + Get/Set/
            // HasProperty/DeletePropertyOrThrow + Set(O,"length",…) protocol, so a
            // plain `{0:…, length:n}` receiver is mutated correctly (real arrays use
            // the dense fast paths in the match below).
            if matches!(
                name,
                "pop" | "push" | "shift" | "unshift" | "reverse" | "splice"
            ) {
                return self.array_like_mutate(Value::heap(idx), name, args);
            }
            // The find family iterates via the generic Get protocol (every index visited,
            // accessor getters invoked, a throwing getter propagated) rather than
            // materialising a dense snapshot that swallows those side effects.
            if matches!(name, "find" | "findIndex" | "findLast" | "findLastIndex") {
                drop(gc);
                return self.array_like_iterate(Value::heap(idx), name, args);
            }
            // Read-only methods that treat a hole as undefined snapshot to a dense
            // temp array and run against that. (concat is NOT here: it must check
            // IsConcatSpreadable on the receiver itself — a non-array array-like is
            // appended WHOLE, not spread — so it runs on the object directly below.)
            // keys/values/entries on ANY receiver return a LIVE iterator over
            // the original object (the spec iterator re-reads length/elements
            // per step; a TypedArray receiver hits the live-TA next() branch,
            // which also throws its out-of-bounds TypeError per step).
            if matches!(name, "keys" | "values" | "entries") {
                let kind = match name {
                    "keys" => 0u8,
                    "values" => 1,
                    _ => 2,
                };
                return Ok(Some(self.make_live_iterator(
                    idx,
                    kind,
                    self.array_iter_proto,
                )));
            }
            if matches!(
                name,
                "join"
                    | "toString"
                    | "slice"
                    | "at"
                    | "flat"
                    | "flatMap"
                    | "with"
                    | "toReversed"
                    | "toSorted"
                    | "toSpliced"
                    | "toLocaleString"
            ) {
                // toSorted: IsCallable(comparefn) precedes ANY length / element read
                // (a non-callable comparator is a TypeError before the length getter).
                if name == "toSorted" {
                    let cmp = args.first().copied().unwrap_or(Value::UNDEFINED);
                    if cmp != Value::UNDEFINED && !self.is_callable(cmp) {
                        return Err(Thrown::from_static("TypeError: the comparator is not a function"));
                    }
                }
                // toReversed reads the live array-like in DESCENDING index order and
                // builds the reversed result directly (one length read, ArrayCreate
                // RangeError, then the descending element Gets — array_like_read reads
                // ascending, which is the wrong observable order here).
                if name == "toReversed" {
                    let lv = self.get_prop(Value::heap(idx), "length")?;
                    let lenf = self.to_number_strict(lv)?;
                    let len = if lenf.is_nan() || lenf <= 0.0 {
                        0.0
                    } else {
                        lenf.trunc().min(9_007_199_254_740_991.0)
                    };
                    // ArrayCreate's bound, checked before narrowing: a `usize`
                    // saturates at exactly 2^32-1 on a 32-bit host.
                    if len > 4_294_967_295.0 {
                        return Err(Thrown::from_static("RangeError: Invalid array length"));
                    }
                    let len = len as usize;
                    self.preflight_materialized_array(len)?;
                    let mut out = if len > 0 {
                    self.heap.take_arr_buf(len)
                } else {
                    Vec::new()
                };
                    for k in 0..len {
                        let v =
                            self.get_index(Value::heap(idx), Value::num((len - 1 - k) as f64))?;
                        out.push(v);
                    }
                    return Ok(Some(self.alloc_array_current_realm(out)));
                }
                // at: length is read ONCE, THEN the index argument is coerced (its
                // valueOf may mutate the receiver, e.g. shrink a resizable buffer),
                // then a single LIVE Get — never a snapshot of stale elements.
                if name == "at" {
                    let lv = self.get_prop(Value::heap(idx), "length")?;
                    let lenf = self.to_number_strict(lv)?;
                    let len = if lenf.is_nan() || lenf <= 0.0 {
                        0.0
                    } else {
                        lenf.trunc().min(9_007_199_254_740_991.0)
                    };
                    let a0 = args.first().copied().unwrap_or(Value::UNDEFINED);
                    let rel = self.to_number_strict(a0)?;
                    let rel = if rel.is_nan() { 0.0 } else { rel.trunc() };
                    let k = if rel >= 0.0 { rel } else { len + rel };
                    if k < 0.0 || k >= len {
                        return Ok(Some(Value::UNDEFINED));
                    }
                    let v = self.get_index(Value::heap(idx), Value::num(k))?;
                    return Ok(Some(v));
                }
                // flat/flatMap run FlattenIntoArray against the ORIGINAL
                // receiver in spec order: length Get, (flatMap) mapper
                // IsCallable, (flat) depth coercion, ArraySpeciesCreate(O, 0)
                // — its constructor Get is observable — then the HasProperty+
                // Get walk (absent indices skipped; the mapper never runs on
                // a hole).
                if matches!(name, "flat" | "flatMap") {
                    drop(gc);
                    let lv = self.get_prop(Value::heap(idx), "length")?;
                    let lf = self.to_number_strict(lv)?;
                    // The full ToLength (the walk preflights its own work); a
                    // clamp here silently skipped every index past 2^20. (u64:
                    // a `usize` stops at 2^32-1 on a 32-bit host.)
                    let source_len = if lf.is_nan() || lf <= 0.0 {
                        0u64
                    } else {
                        lf.trunc().min(9_007_199_254_740_991.0) as u64
                    };
                    let (depth, mapper) = if name == "flatMap" {
                        if !self.is_callable(arg0) {
                            return Err(Thrown::from_static(
                                "TypeError: flatMap mapper is not a function",
                            ));
                        }
                        (
                            1i64,
                            Some((arg0, args.get(1).copied().unwrap_or(Value::UNDEFINED))),
                        )
                    } else if args.is_empty() || arg0 == Value::UNDEFINED {
                        (1i64, None)
                    } else {
                        (self.to_integer_or_zero(arg0)?.max(0), None)
                    };
                    let target = self.array_species_create(Value::heap(idx), 0)?;
                    return self
                        .flatten_into_array_result(Value::heap(idx), source_len, depth, mapper, target)
                        .map(Some);
                }
                // join/toString/toLocaleString run LIVE against the receiver:
                // len = ToLength(Get(O,'length')) FIRST, then (join) the
                // separator coerces, then ONE Get per index — a separator
                // toString or an element toLocaleString that resizes the
                // receiver (resizable-buffer TA) is observed per element.
                // Each element is converted before the next is read, and its
                // own ToString roots it: only the receiver is held here.
                if matches!(name, "join" | "toString" | "toLocaleString") {
                    drop(gc);
                    return self.with_rooted_stringify_guard(idx, |vm| {
                        let lv = vm.get_prop(Value::heap(idx), "length")?;
                        let lenf = vm.to_number_strict(lv)?;
                        // The full ToLength: a clamp here joined only the first
                        // 2^20 elements of a longer array without a word. (u64:
                        // a `usize` stops at 2^32-1 on a 32-bit host.)
                        let len = if lenf.is_nan() || lenf <= 0.0 {
                            0u64
                        } else {
                            lenf.trunc().min(9_007_199_254_740_991.0) as u64
                        };
                        // Separator and parts as EXACT strings (see the dense
                        // `join` below): a lone surrogate is itself, not U+FFFD.
                        let sep = if name == "join" && arg0 != Value::UNDEFINED {
                            vm.to_js_str_owned(arg0)?
                        } else {
                            crate::heap::JsStr::new(",".to_string())
                        };
                        // The separators alone past the string cap: the result
                        // cannot exist, so fail before walking the length.
                        if len > 1
                            && (len - 1).saturating_mul(sep.as_bytes().len() as u64)
                                > crate::vm::MAX_STRING_BYTES as u64
                        {
                            return Err(Thrown::from_static("RangeError: Invalid string length"));
                        }
                        vm.admit_lookups(len)?;
                        let mut out: Vec<u8> = Vec::new();
                        for k in 0..len {
                            let v = vm.get_index(Value::heap(idx), Value::num(k as f64))?;
                            if k != 0 {
                                vm.append_guest_wtf8(&mut out, sep.as_bytes())?;
                            }
                            if v.is_nullish() {
                                // An absent or nullish element contributes "".
                            } else if name == "toLocaleString" {
                                let f = vm.get_prop(v, "toLocaleString")?;
                                if !vm.is_callable(f) {
                                    return Err(Thrown::from_static(
                                        "TypeError: toLocaleString is not callable",
                                    ));
                                }
                                // ECMA-402 sup-array.prototype.toLocaleString:
                                // Invoke(element, "toLocaleString", «locales,
                                // options») — the arguments are FORWARDED.
                                let fwd = [
                                    args.first().copied().unwrap_or(Value::UNDEFINED),
                                    args.get(1).copied().unwrap_or(Value::UNDEFINED),
                                ];
                                let r = vm.call_value(f, v, &fwd)?;
                                vm.append_guest_tostring(&mut out, r)?;
                            } else {
                                vm.append_guest_tostring(&mut out, v)?;
                            }
                        }
                        Ok(Some(vm.alloc_wtf8(out)))
                    });
                }
                // toSpliced runs the spec copy loops directly: a DISCARDED element
                // (actualStart..actualStart+actualDeleteCount) is never read — the
                // snapshot path would invoke its getter.
                if name == "toSpliced" {
                    let lv = self.get_prop(Value::heap(idx), "length")?;
                    let lenf = self.to_number_strict(lv)?;
                    let len = if lenf.is_nan() || lenf <= 0.0 {
                        0i64
                    } else {
                        lenf.trunc().min(9_007_199_254_740_991.0) as i64
                    };
                    let toii = |v: f64| if v.is_nan() { 0.0 } else { v.trunc() };
                    let (start, del) = if args.is_empty() {
                        (0i64, 0i64)
                    } else {
                        let s_raw = toii(self.to_number_strict(args[0])?);
                        let s = if s_raw < 0.0 {
                            ((len as f64) + s_raw).max(0.0)
                        } else {
                            s_raw.min(len as f64)
                        } as i64;
                        let d = if args.len() < 2 {
                            len - s
                        } else {
                            let d_raw = toii(self.to_number_strict(args[1])?);
                            (d_raw.max(0.0) as i64).min(len - s)
                        };
                        (s, d)
                    };
                    let insert = self.copy_arguments(args.get(2..).unwrap_or(&[]))?;
                    let new_len = len - del + insert.len() as i64;
                    // Step 12: newLen > 2^53-1 is a TypeError; step 13 ArrayCreate
                    // rejects > 2^32-1 with a RangeError.
                    if new_len > 9_007_199_254_740_991 {
                        return Err(Thrown::from_static("TypeError: Array length exceeds the maximum"));
                    }
                    if new_len > 4_294_967_295 {
                        return Err(Thrown::from_static("RangeError: Invalid array length"));
                    }
                    self.preflight_materialized_array(new_len.max(0) as usize)?;
                    let mut out = Vec::with_capacity((new_len.max(0) as usize).min(4096));
                    for k in 0..start {
                        out.push(self.get_index(Value::heap(idx), Value::num(k as f64))?);
                    }
                    out.extend(insert);
                    let mut r = start + del;
                    while (out.len() as i64) < new_len {
                        out.push(self.get_index(Value::heap(idx), Value::num(r as f64))?);
                        r += 1;
                    }
                    return Ok(Some(self.alloc_array_current_realm(out)));
                }
                // slice runs the spec directly: length is read ONCE, start/end
                // coerce ONCE, ArraySpeciesCreate(O, count) uses the ORIGINAL
                // receiver (count <= 2^32-1 validated BEFORE any element read),
                // then live per-index HasProperty+Get (proxy/TA-correct).
                if name == "slice" {
                    let lv = self.get_prop(Value::heap(idx), "length")?;
                    let lenf = self.to_number_strict(lv)?;
                    // ToLength(lenf) → clamp to [0, 2^53-1].
                    let len = if lenf.is_nan() || lenf <= 0.0 {
                        0.0
                    } else {
                        lenf.trunc().min(9_007_199_254_740_991.0)
                    };
                    // relativeStart/relativeEnd = ToIntegerOrInfinity(arg) (Infinity-aware).
                    let toii = |raw: f64| if raw.is_nan() { 0.0 } else { raw.trunc() };
                    let s_arg = args.first().copied().unwrap_or(Value::UNDEFINED);
                    let rel_start = toii(self.to_number_strict(s_arg)?);
                    let k0 = if rel_start < 0.0 {
                        (len + rel_start).max(0.0)
                    } else {
                        rel_start.min(len)
                    };
                    let e_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                    let rel_end = if e_arg == Value::UNDEFINED {
                        len
                    } else {
                        toii(self.to_number_strict(e_arg)?)
                    };
                    let fin = if rel_end < 0.0 {
                        (len + rel_end).max(0.0)
                    } else {
                        rel_end.min(len)
                    };
                    let count = (fin - k0).max(0.0);
                    if count > 4_294_967_295.0 {
                        return Err(Thrown::from_static("RangeError: Invalid array length"));
                    }
                    self.admit_lookups(count as u64)?;
                    let target = self.array_species_create(Value::heap(idx), count as u64)?;
                    // The source index reaches 2^53-1, so the walk counts in u64
                    // (a `usize` saturated at 2^32-1 on a 32-bit host, and a
                    // slice near 2^53 read that index over and over).
                    let walk = IndexWalk::new(k0 as u64, fin as u64, false);
                    return match target {
                        Some(a) => {
                            for k in walk.indices() {
                                if let Some(v) = self.array_walk_get(Value::heap(idx), k, &walk)? {
                                    self.create_data_property_or_throw(a, k - k0 as u64, v)?;
                                }
                            }
                            self.set_prop(a, "length", Value::num(count), true)?;
                            Ok(Some(a))
                        }
                        None => {
                            self.preflight_materialized_array(count as usize)?;
                            let mut out = Vec::with_capacity((count as usize).min(4096));
                            for k in walk.indices() {
                                if let Some(v) = self.array_walk_get(Value::heap(idx), k, &walk)? {
                                    out.resize((k - k0 as u64) as usize, Value::HOLE);
                                    out.push(v);
                                }
                            }
                            out.resize(count as usize, Value::HOLE);
                            Ok(Some(Value::heap(self.heap.alloc_array_settled(out))))
                        }
                    };
                }
                // with/toSorted copy every element: one length read, (with) the
                // index converted and checked, ArrayCreate's RangeError, and
                // only then the element Gets, in ascending order. The index
                // `with` replaces is never read.
                let lv = self.get_prop(Value::heap(idx), "length")?;
                let lenf = self.to_number_strict(lv)?;
                let len = if lenf.is_nan() || lenf <= 0.0 {
                    0.0
                } else {
                    lenf.trunc().min(9_007_199_254_740_991.0)
                };
                let replaced = if name == "with" {
                    let n = self.to_number_strict(arg0)?;
                    let rel = if n.is_nan() { 0.0 } else { n.trunc() };
                    let at = if rel >= 0.0 { rel } else { len + rel };
                    if at < 0.0 || at >= len {
                        return Err(Thrown::from_static("RangeError: Invalid index"));
                    }
                    Some(at as u64)
                } else {
                    None
                };
                // ArrayCreate's bound, checked before narrowing.
                if len > 4_294_967_295.0 {
                    return Err(Thrown::from_static("RangeError: Invalid array length"));
                }
                let len = len as u64;
                self.preflight_materialized_array(len as usize)?;
                let mut out = Vec::with_capacity((len as usize).min(4096));
                for k in 0..len {
                    out.push(if replaced == Some(k) {
                        args.get(1).copied().unwrap_or(Value::UNDEFINED)
                    } else {
                        self.get_index(Value::heap(idx), Value::num(k as f64))?
                    });
                }
                if replaced.is_some() {
                    return Ok(Some(self.alloc_array_current_realm(out)));
                }
                let copy = self.heap.alloc(HeapObj::Array(out));
                return self.array_method(copy, name, args);
            }
        }
        // Forward callbacks already resolve holes live. Pre-scanning the
        // whole array made even a first-element some/every hit linear.
        // Only the raw map/filter/reduce kernels (which can ignore their
        // input entirely) need a hole check, just before borrowing the
        // slice. Keep the original sandbox work and allocation guards.
        //
        // This gate and the `shift|reverse|pop|unshift|splice` one below keep the
        // COARSE `contains_key` where the others narrowed to
        // `array_elements_overlaid` — deliberately. `map`, `filter` and `splice`
        // run ArraySpeciesCreate, which does `Get(O, "constructor")`, so an OWN
        // `constructor` is observable even though it names no element. Narrowing
        // these two broke `staging/sm/Array/splice-species-changes-length.js` in
        // both tiers (`array.constructor = {[Symbol.species]: …}`, then the
        // species callback pushes and makes `length` non-writable mid-splice —
        // the dense Vec arm sees none of it). The two arms are not two paths to
        // the same answer; they are two implementations of an observable
        // protocol, and only the abstract one implements all of it.
        if matches!(
            name,
            "map" | "filter" | "forEach" | "every" | "some" | "reduce" | "reduceRight"
        ) && (self.arr_props.contains_key(&idx)
            || self.array_is_virtual(idx)
            || ((name == "reduceRight" || cfg!(feature = "safe-sandbox"))
                && self.array_has_holes(idx)))
        {
            drop(gc);
            return self.array_like_iterate(Value::heap(idx), name, args);
        }
        // The find family reads every index with Get, and an element that
        // `defineProperty` gave a getter or attributes of its own is kept in
        // the side table while its dense slot still holds what was there
        // before. The dense arms read that slot: `[1, 2, 0, 4].find(x => x > 2)`
        // answered 4 with a getter returning 3 at index 2, which was never
        // called, and likewise for a read-only or hidden value. The narrow
        // test is enough here (no species, so an own `constructor` or another
        // named property changes nothing).
        if matches!(name, "find" | "findIndex" | "findLast" | "findLastIndex")
            && self.array_elements_overlaid(idx)
        {
            drop(gc);
            return self.array_like_iterate(Value::heap(idx), name, args);
        }
        // push/pop/shift/unshift/splice end with Set(O,"length",…,true); on a FROZEN
        // array `length` is non-writable, so they throw a TypeError — even when no
        // element changes (pop/shift on an empty array, push/unshift with no args,
        // splice() with no args still set `length`). (A SEALED-but-not-frozen array
        // keeps `length` writable, so it is not gated here; its add/delete failures
        // are a separate concern.)
        // `fill` and `copyWithin` write elements with Set(O, k, v, THROW). The
        // dense arms below store into `items[i]` directly, which cannot fail —
        // so a frozen array was silently overwritten and a sealed or
        // non-extensible one silently ignored. Route those receivers to the
        // generic array-like helpers, which go through the observable
        // Get/Set/HasProperty path and throw where the spec says to. The dense
        // arms stay for the overwhelmingly common unconstrained array.
        // (Likewise an element carrying a defineProperty'd override — a
        // non-writable one must make the Set throw, which a raw store skips.)
        if matches!(name, "fill" | "copyWithin")
            && (self
                .arr_props
                .get(&idx)
                .map_or(false, |m| m.is_frozen() || m.is_sealed() || !m.extensible)
                || self.array_elements_overlaid(idx))
        {
            let this = Value::heap(idx);
            return if name == "fill" {
                self.array_like_fill(this, args)
            } else {
                self.array_like_copy_within(this, args)
            };
        }
        // A new index can hit an inherited setter or Proxy, including on an
        // array with a custom prototype. This Set precedes the final length
        // write, so even a read-only length cannot rule out observable work.
        if matches!(name, "push" | "unshift" | "splice")
            && (self.array_proto_has_index || self.proto_of.has(idx))
        {
            return self.array_like_mutate(Value::heap(idx), name, args);
        }
        // The explicit `frozen` flag, not `is_frozen()`: that one is vacuously true
        // for a merely non-extensible array (its side table holds no attributes),
        // so `Object.preventExtensions(a); a.pop()` threw where node returns the
        // element. A sealed or non-extensible array keeps a writable `length`, but
        // its deletes (sealed) and new indices (both) can fail midway, so it takes
        // the spec-step path, which throws exactly where the spec does.
        if matches!(name, "push" | "pop" | "shift" | "unshift" | "splice") {
            let (frozen, constrained) = self
                .arr_props
                .get(&idx)
                .map_or((false, false), |m| (m.frozen, m.sealed || !m.extensible));
            let length_fixed = self.array_length_nonwritable.contains(&idx);
            if frozen || (length_fixed && name == "push") {
                return Err(Thrown::from_static(
                    "TypeError: Cannot assign to read only property 'length' of object '[object Array]'",
                ));
            }
            // `pop`, `shift`, `unshift` and `splice` on a merely fixed
            // `length` delete or move elements before the final Set of
            // `length` throws: `unshift` moves every element that still fits
            // below the length and writes its arguments, and threw before
            // moving any.
            if constrained || length_fixed {
                return self.array_like_mutate(Value::heap(idx), name, args);
            }
        }
        // pop/shift read an element via the spec Get. When that element is a HOLE in
        // the array's own storage, Get defers to the prototype chain — a prototype
        // accessor there can run arbitrary code (e.g. freeze the array mid-operation),
        // which the fast Vec path would miss. Route such cases to the abstract path.
        // With no index anywhere on the chain the Get is `undefined`: a queue
        // that starts with a hole moved every element one spec step at a time,
        // 140 ns each.
        if (name == "pop" || name == "shift") && (self.array_proto_has_index || self.proto_of.contains_key(&idx)) {
            if let HeapObj::Array(items) = self.heap.get(idx) {
                let probe = if name == "pop" {
                    items.len().checked_sub(1)
                } else {
                    Some(0)
                };
                if probe.map_or(false, |p| items.get(p).is_some_and(|v| v.is_hole())) {
                    return self.array_like_mutate(Value::heap(idx), name, args);
                }
            }
        }
        // The in-place mutators move elements through the raw Vec — correct only
        // when every slot is a plain own data element. A side table (accessor/
        // attribute overrides), or holes that an inherited prototype index could
        // cover, must run the spec HasProperty/Get/Set/Delete protocol (same
        // gating as the callback and search families above): a `Vec::remove`/
        // `Vec::splice`/`Vec::pop` cannot see a non-writable element (its Set must
        // throw) nor a non-configurable one (its DeletePropertyOrThrow must throw).
        // The hole scan is a walk of the whole array: it runs only when an
        // inherited index could cover a hole. Asked first, it made every
        // `pop` on a large array linear in its length (a stack of 160,000
        // popped 80,000 times took 2.3 s).
        if matches!(name, "shift" | "reverse" | "pop" | "unshift" | "splice")
            && (self.arr_props.contains_key(&idx)
                || ((self.array_proto_has_index || self.proto_of.contains_key(&idx))
                    && self.array_has_holes(idx)))
        {
            return self.array_like_mutate(Value::heap(idx), name, args);
        }
        // A VIRTUAL-length (sparse) array's mutators must read and write `length`
        // through the side table and place elements via the abstract protocol —
        // e.g. a push at length 2^32-1 stores a NAMED prop ("4294967295" is not an
        // array index) and then the length set to 2^32 throws RangeError, per
        // ArraySetLength. The dense Vec fast paths below would use items.len().
        if matches!(
            name,
            "push" | "pop" | "shift" | "unshift" | "splice" | "reverse"
        ) && self.array_js_len.contains_key(&idx)
        {
            return self.array_like_mutate(Value::heap(idx), name, args);
        }
        match name {
            "push" => {
                // Nursery barrier: B119's dominant idiom — young values pushed
                // into a retained array (value-tested per arg, so number-only
                // pushes never dirty a large old array).
                for &a in args {
                    self.heap.write_barrier_val(idx, a);
                }
                if args.len() > 1 {
                    self.reserve_array_store(idx, args.len())?;
                }
                let last = match self.heap.array_push_slice(idx, args) {
                    Some(n) => Value::int(n as i32),
                    None => Value::UNDEFINED,
                };
                Ok(Some(last))
            }
            "pop" => {
                let value = match self.heap.get_mut(idx) {
                    HeapObj::Array(items) => items.pop().filter(|v| !v.is_hole()).unwrap_or(Value::UNDEFINED),
                    _ => Value::UNDEFINED,
                };
                // ForInKeys snapshots the keyset. A pop can remove its last
                // index, so invalidate the snapshot-version liveness guard.
                self.heap.bump_version(idx);
                Ok(Some(value))
            }
            "shift" => {
                self.charge_array_move(idx);
                let value = match self.heap.get_mut(idx) {
                    HeapObj::Array(items) if !items.is_empty() => match items.remove(0) {
                        v if v.is_hole() => Value::UNDEFINED,
                        v => v,
                    },
                    _ => Value::UNDEFINED,
                };
                // Shifting can remove the old last index (and move holes).
                self.heap.bump_version(idx);
                Ok(Some(value))
            }
            "unshift" => {
                // Nursery barrier (see `push`).
                for &a in args {
                    self.heap.write_barrier_val(idx, a);
                }
                self.charge_array_move(idx);
                self.admit_splice(idx, 0, 0, args.len())?;
                // Prepend all args (preserving order) and return the new length.
                let len = if let HeapObj::Array(items) = self.heap.get_mut(idx) {
                    items.splice(0..0, args.iter().copied());
                    items.len()
                } else {
                    0
                };
                self.heap.bump_version(idx);
                Ok(Some(len_value(len)))
            }
            // `Array.prototype.toString()` is `join()` with the default "," sep.
            "join" | "toString" => {
                // As for the array-like join above.
                drop(gc);
                self.with_rooted_stringify_guard(idx, |vm| {
                    // A TypedArray receiver (TypedArray.prototype.toString IS
                    // Array.prototype.toString) goes through this.join. Validate
                    // it before any element reads.
                    if matches!(vm.heap.get(idx), HeapObj::TypedArray { .. })
                        && vm.ta_effective_len(idx).is_none()
                    {
                        return Err(Thrown::from_static(
                            "TypeError: TypedArray is detached or out of bounds",
                        ));
                    }
                    // LengthOfArrayLike precedes separator coercion.
                    let len = match vm.heap.get(idx) {
                        HeapObj::Array(items) => items.len(),
                        _ => 0,
                    };
                    vm.charge_native_work((len as u64).saturating_mul(JOIN_UNITS))?;
                    // The separator and every part are taken as EXACT strings:
                    // `['\uD83D', '\uDE00'].join('')` is the astral character
                    // they spell, and `s.split('').join('')` is `s` again. The
                    // lossy `String` form turned every lone surrogate into
                    // U+FFFD, which is the everyday corruption behind
                    // `split('').reverse().join('')` on emoji text.
                    // A short flat separator (and the default ",") is copied
                    // to the stack: an owned copy per call was a malloc and a
                    // free on every `join`.
                    let mut sep_inline = [0u8; 32];
                    let mut sep_inline_len = None;
                    let mut sep_wf = false;
                    let mut sep_ascii = false;
                    let mut sep_units = 0usize;
                    let mut sep_has_sur = false;
                    if name == "toString" || arg0 == Value::UNDEFINED {
                        sep_inline[0] = b',';
                        sep_inline_len = Some(1);
                        sep_wf = true;
                        sep_ascii = true;
                        sep_units = 1;
                    } else if arg0.is_heap() {
                        if let HeapObj::Str(js) = vm.heap.get(arg0.heap_index()) {
                            let b = js.as_bytes();
                            if b.len() <= sep_inline.len() {
                                sep_inline[..b.len()].copy_from_slice(b);
                                sep_inline_len = Some(b.len());
                                sep_wf = js.is_wellformed();
                                sep_ascii = js.is_ascii();
                                sep_units = js.units();
                                sep_has_sur = !sep_ascii && b.iter().any(|&c| c >= 0xF0);
                            }
                        } else if let Some(std::borrow::Cow::Borrowed(b)) = vm.heap.str_wtf8_cow(arg0.heap_index()) {
                            if b.len() <= sep_inline.len() {
                                sep_inline[..b.len()].copy_from_slice(b);
                                sep_inline_len = Some(b.len());
                            }
                        }
                    }
                    let sep_owned = match sep_inline_len {
                        Some(_) => None,
                        None => Some(vm.to_js_str_owned(arg0)?),
                    };
                    if let Some(ref s) = sep_owned {
                        sep_wf = s.is_wellformed();
                        sep_ascii = s.is_ascii();
                        sep_units = s.units();
                        sep_has_sur = !sep_ascii && s.as_bytes().iter().any(|&c| c >= 0xF0);
                    }
                    let sep: &[u8] = match (&sep_owned, sep_inline_len) {
                        (Some(s), _) => s.as_bytes(),
                        (None, n) => &sep_inline[..n.unwrap_or(0)],
                    };
                    // Zero-realloc pre-sized fast path for dense arrays of flat
                    // well-formed strings / nullish values with a well-formed
                    // separator: computes exact byte length, UTF-16 units, and
                    // ASCII flag in one read-only scan, allocates once (or zero
                    // times for empty / 1-element / single-ASCII / inline), and
                    // skips `JsStr::from_wtf8`'s linear UTF-8/unit rescan.
                    let side_table = vm.arr_props.contains_key(&idx);
                    if !side_table && sep_wf && !vm.arguments_objs.contains_key(&idx) {
                        let pre = match vm.heap.get(idx) {
                            HeapObj::Array(items) if items.len() == len => {
                                if len == 0 {
                                    Some(Ok((0usize, 0usize, true, false, None)))
                                } else {
                                    let sep_bytes = sep.len();
                                    let mut total_bytes = 0usize;
                                    let mut total_units = 0usize;
                                    let mut all_ascii = sep_ascii || len == 1;
                                    let mut has_sur = sep_has_sur && len > 1;
                                    let mut single_str: Option<u32> = None;
                                    let mut ok = true;
                                    let mut overflow = false;
                                    for (k, &v) in items.iter().enumerate() {
                                        if k != 0 && sep_bytes != 0 {
                                            match total_bytes.checked_add(sep_bytes) {
                                                Some(n) if n <= MAX_STRING_BYTES => {
                                                    total_bytes = n;
                                                    total_units += sep_units;
                                                }
                                                _ => {
                                                    overflow = true;
                                                    break;
                                                }
                                            }
                                        }
                                        if v.is_nullish() {
                                            continue;
                                        }
                                        if v.is_heap() {
                                            if let HeapObj::Str(js) = vm.heap.get(v.heap_index()) {
                                                if js.is_wellformed() {
                                                    let blen = js.as_bytes().len();
                                                    match total_bytes.checked_add(blen) {
                                                        Some(n) if n <= MAX_STRING_BYTES => {
                                                            total_bytes = n;
                                                            total_units += js.units();
                                                        }
                                                        _ => {
                                                            overflow = true;
                                                            break;
                                                        }
                                                    }
                                                    if !js.is_ascii() {
                                                        all_ascii = false;
                                                        if !has_sur
                                                            && js.as_bytes().iter().any(|&c| c >= 0xF0)
                                                        {
                                                            has_sur = true;
                                                        }
                                                    }
                                                    if len == 1 {
                                                        single_str = Some(v.heap_index());
                                                    }
                                                    continue;
                                                }
                                            }
                                        }
                                        ok = false;
                                        break;
                                    }
                                    if overflow {
                                        Some(Err(()))
                                    } else if ok {
                                        Some(Ok((total_bytes, total_units, all_ascii, has_sur, single_str)))
                                    } else {
                                        None
                                    }
                                }
                            }
                            _ => None,
                        };
                        match pre {
                            Some(Err(())) => {
                                return Err(Thrown::from_static("RangeError: Invalid string length"));
                            }
                            Some(Ok((0, _, _, _, _))) => {
                                return Ok(Some(Value::heap(crate::heap::INTERN_EMPTY)));
                            }
                            Some(Ok((_, _, _, _, Some(si)))) => {
                                return Ok(Some(Value::heap(si)));
                            }
                            Some(Ok((total_bytes, total_units, all_ascii, has_sur, None))) => {
                                vm.preflight_guest_string_size(total_bytes)?;
                                if all_ascii && total_bytes <= crate::heap::STR_INLINE_CAP {
                                    let mut stack = [0u8; crate::heap::STR_INLINE_CAP];
                                    let mut off = 0usize;
                                    if let HeapObj::Array(items) = vm.heap.get(idx) {
                                        for (k, &v) in items.iter().enumerate() {
                                            if k != 0 && !sep.is_empty() {
                                                stack[off..off + sep.len()].copy_from_slice(sep);
                                                off += sep.len();
                                            }
                                            if v.is_heap() {
                                                if let HeapObj::Str(js) = vm.heap.get(v.heap_index()) {
                                                    let b = js.as_bytes();
                                                    stack[off..off + b.len()].copy_from_slice(b);
                                                    off += b.len();
                                                }
                                            }
                                        }
                                    }
                                    debug_assert_eq!(off, total_bytes);
                                    if total_bytes == 1 {
                                        if let Some(&b) = stack.first() {
                                            return Ok(Some(Value::heap(b as u32)));
                                        }
                                    }
                                    let js = crate::heap::JsStr::from_ascii_slice(&stack[..total_bytes]);
                                    return Ok(Some(Value::heap(
                                        vm.heap.alloc_str_settled_packed_ascii(js),
                                    )));
                                }
                                let mut out: Vec<u8> = if total_bytes <= crate::heap::BYTE_POOL_MAX_CAP {
                                    vm.heap.take_byte_buf(total_bytes)
                                } else {
                                    let mut v = Vec::new();
                                    v.try_reserve_exact(total_bytes).map_err(|_| {
                                        Thrown::from_static("RangeError: string allocation failed")
                                    })?;
                                    v
                                };
                                if let HeapObj::Array(items) = vm.heap.get(idx) {
                                    for (k, &v) in items.iter().enumerate() {
                                        if k != 0 && !sep.is_empty() {
                                            out.extend_from_slice(sep);
                                        }
                                        if v.is_heap() {
                                            if let HeapObj::Str(js) = vm.heap.get(v.heap_index()) {
                                                out.extend_from_slice(js.as_bytes());
                                            }
                                        }
                                    }
                                }
                                debug_assert_eq!(out.len(), total_bytes);
                                let js = crate::heap::JsStr::from_utf8_known(
                                    out,
                                    total_units,
                                    all_ascii,
                                    has_sur,
                                );
                                return Ok(Some(Value::heap(vm.heap.alloc_str_settled(js))));
                            }
                            None => {}
                        }
                    }
                    // Get(O,k) and ToString(element) interleave. The active-path
                    // guard is shared across nested ToString calls. Built as
                    // WTF-8, so surrogate halves in separate elements pair up.
                    let mut out: Vec<u8> = Vec::new();
                    for k in 0..len {
                        let v = vm.array_iter_get(Value::heap(idx), k)?;
                        let v = v.unwrap_or(Value::UNDEFINED);
                        if k != 0 {
                            vm.append_guest_wtf8(&mut out, sep)?;
                        }
                        if !v.is_nullish() {
                            vm.append_guest_tostring(&mut out, v)?;
                        }
                    }
                    Ok(Some(vm.alloc_wtf8(out)))
                })
            }
            "at" => {
                // Negative index counts from the end; out of range → undefined.
                // LengthOfArrayLike precedes ToIntegerOrInfinity(index).
                #[cfg(jit_native)]
                self.settle_arr_stub_mirrors(idx);
                let len = match self.heap.get(idx) {
                    HeapObj::Array(items) => items.len(),
                    _ => 0,
                };
                let i = self.to_integer_or_zero(arg0)?;
                let abs = if i < 0 { i + len as i64 } else { i };
                // Bounds-checked in i64: a cast first truncates 2^32 to 0 on a
                // 32-bit host.
                let v = if abs >= 0 && abs < len as i64 {
                    // Get(O, k): a hole resolves through the prototype chain
                    // (`Array.prototype[k]`), as a plain `a[k]` does, and an
                    // index accessor in the side table runs its getter.
                    let k = abs as usize;
                    let got = self.array_iter_get(Value::heap(idx), k)?;
                    got.unwrap_or(Value::UNDEFINED)
                } else {
                    Value::UNDEFINED
                };
                Ok(Some(v))
            }
            "reverse" => {
                self.charge_array_move(idx);
                if let HeapObj::Array(items) = self.heap.get_mut(idx) {
                    items.reverse();
                }
                // A hole can move onto a snapshotted index, making that key
                // disappear even though the array length is unchanged.
                self.heap.bump_version(idx);
                Ok(Some(Value::heap(idx))) // reverses in place, returns the array
            }
            "concat" => {
                // New array = `this` ++ each arg. An element is spread one level
                // iff IsConcatSpreadable (a `Symbol.isConcatSpreadable` flag, else
                // IsArray) — so an array-like with the flag spreads, and an array
                // with the flag cleared is added whole. Both `this` and the args
                // are subject to the check.
                let this_val = Value::heap(idx);
                // ArraySpeciesCreate(O, 0) is step 2: its constructor/@@species
                // Gets precede every @@isConcatSpreadable Get below.
                let species_target = self.array_species_create(this_val, 0)?;
                let mut out: Vec<Value> = Vec::new();
                // Spec `n`, the next index on the result. With a species target the
                // element is defined the moment it is read (step 5.c.iv is inside
                // the element loop) — a target whose defineProperty mutates the
                // SOURCE must be observed by the later reads; buffering every Get
                // first made those reads stale.
                let mut n: usize = 0;
                for e in std::iter::once(this_val).chain(args.iter().copied()) {
                    if self.is_concat_spreadable(e)? {
                        // A CLEAN real array spreads via its dense storage (fast).
                        // One with a side table (accessors), an arguments object,
                        // or holes a prototype could fill runs the spec
                        // HasProperty+Get per index — accessors fire and ABSENT
                        // indices stay absent (HOLE).
                        // The JS length: a virtual array's store is only a prefix.
                        let arr_n = if e.is_heap() {
                            match self.heap.get(e.heap_index()) {
                                HeapObj::Array(_) if !self.args_length_by_get(e.heap_index()) => {
                                    Some(self.js_array_len(e.heap_index()))
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };
                        if let Some(elen) = arr_n {
                            let eidx = e.heap_index();
                            if species_target.is_none()
                                && !self.array_is_virtual(eidx)
                                && !self.arr_props.contains_key(&eidx)
                                && !self.arguments_objs.contains_key(&eidx)
                                && (!(self.array_proto_has_index || self.proto_of.contains_key(&eidx))
                                    || !self.array_has_holes(eidx))
                            {
                                // Admit the result's growth before copying into
                                // it: N references to one large array are N
                                // times its size in one native step. The copy
                                // comes straight from the store, holes and all.
                                self.reserve_array_result(&mut out, elen, false)?;
                                if let HeapObj::Array(items) = self.heap.get(eidx) {
                                    out.extend_from_slice(items);
                                }
                                n = out.len();
                            } else if let Some(present) = (species_target.is_none()
                                && self.array_is_virtual(eidx))
                            .then(|| self.virtual_array_present(eidx, 0, elen))
                            .flatten()
                            {
                                // The few indices a virtual array holds, over
                                // holes: a length says nothing of their number.
                                self.reserve_array_result(&mut out, elen, true)?;
                                out.resize(n + elen, Value::HOLE);
                                for k in present {
                                    if let Some(v) = self.array_iter_get(e, k as usize)? {
                                        out[n + k as usize] = v;
                                    }
                                }
                                n = out.len();
                            } else {
                                if species_target.is_some() {
                                    self.preflight_native_iteration_work(elen as u64)?;
                                } else {
                                    // A virtual array is sized by a length, not by
                                    // stored elements.
                                    let virt = self.array_is_virtual(eidx);
                                    self.reserve_array_result(&mut out, elen, virt)?;
                                }
                                let (start, walk) = (n, IndexWalk::new(0, elen as u64, false));
                                for k in walk.indices() {
                                    if let Some(v) = self.array_walk_get(e, k, &walk)? {
                                        concat_gap(species_target, &mut out, &mut n, start + k as usize);
                                        self.concat_emit(species_target, &mut out, &mut n, v)?;
                                    }
                                }
                                concat_gap(species_target, &mut out, &mut n, start + elen);
                            }
                        } else {
                            let len_v = self.get_prop(e, "length")?;
                            let len = self.to_integer_or_zero(len_v)?.clamp(0, (1i64 << 53) - 1);
                            // Step 5.c.iii: n + len > 2^53-1 is a TypeError BEFORE
                            // any element read (a MAX_SAFE_INTEGER-length spreadable
                            // must not loop 9e15 Gets).
                            if n as i64 + len > (1i64 << 53) - 1 {
                                return Err(Thrown::from_static(
                                    "TypeError: concat result length exceeds 2**53 - 1",
                                ));
                            }
                            // NOT admitted up front: a `length` of 2^53-1 says
                            // nothing about how many indices EXIST, and the
                            // first Get can throw (test262's poisoned index 0).
                            // The walk is charged as it goes, so an element read
                            // happens before any refusal and a length nothing
                            // backs stops at the work bound rather than looping.
                            for k in 0..len {
                                self.preflight_native_iteration_work(k as u64 + 1)?;
                                if species_target.is_none() {
                                    self.reserve_array_result(&mut out, 1, true)?;
                                }
                                // Step 5.c.iv: only a PRESENT index is copied
                                // (HasProperty, a Proxy `has` trap included); an
                                // absent one stays a hole in the result.
                                let key = k.to_string();
                                let el = if self.has_property_str_dyn(e, &key)? {
                                    self.get_prop(e, &key)?
                                } else {
                                    Value::HOLE
                                };
                                self.concat_emit(species_target, &mut out, &mut n, el)?;
                            }
                        }
                    } else {
                        self.concat_emit(species_target, &mut out, &mut n, e)?;
                    }
                }
                match species_target {
                    // ArrayCreate in the CURRENT realm — see alloc_array_current_realm.
                    None => Ok(Some(self.alloc_array_current_realm(out))),
                    Some(a) => {
                        // Step 6: Set(A, "length", n, true).
                        self.set_prop(a, "length", Value::num(n as f64), true)?;
                        Ok(Some(a))
                    }
                }
            }
            "flat" => {
                // FlattenIntoArray over the live receiver, as flatMap and the
                // array-like arm do: absent indices (holes, top-level or nested)
                // are skipped rather than copied as `undefined`, a hole reads an
                // inherited index, a nested Proxy over an array is flattened,
                // and the result's growth is admitted as it is built. The
                // snapshot-and-clone flattener did none of these.
                let receiver = Value::heap(idx);
                let source_len = self.js_array_len(idx) as u64;
                // An absent OR explicitly-`undefined` depth defaults to 1
                // (ToIntegerOrInfinity is only applied to a provided depth;
                // Infinity saturates -> deep flatten).
                let depth = if args.is_empty() || arg0 == Value::UNDEFINED {
                    1
                } else {
                    self.to_integer_or_zero(arg0)?.max(0)
                };
                let target = self.array_species_create(receiver, 0)?;
                self.flatten_into_array_result(receiver, source_len, depth, None, target)
                    .map(Some)
            }
            "fill" => {
                let val = arg0;
                let len = match self.heap.get(idx) {
                    HeapObj::Array(items) => items.len() as i32,
                    _ => 0,
                };
                let s0 = if args.len() >= 2 {
                    self.to_integer_or_zero(args[1])?
                } else {
                    0
                };
                // An absent OR explicitly-`undefined` end defaults to the length.
                let e0 = if args.len() >= 3 && args[2] != Value::UNDEFINED {
                    self.to_integer_or_zero(args[2])?
                } else {
                    len as i64
                };
                let start = norm_index(s0.clamp(i32::MIN as i64, i32::MAX as i64) as i32, len);
                let end = norm_index(e0.clamp(i32::MIN as i64, i32::MAX as i64) as i32, len);
                self.charge_native_work((end - start).max(0) as u64)?;
                // A `valueOf` may have shrunk or frozen the array: each index is
                // then Set as the assignment would, up to the length read first.
                if args.iter().skip(1).any(|&a| self.is_object_value(a)) {
                    let array = Value::heap(idx);
                    drop(gc);
                    return self.with_host_roots(&[array, val], |vm| {
                        for i in start..end {
                            vm.set_index(array, Value::int(i), val, true)?;
                        }
                        Ok(Some(array))
                    });
                }
                // Nursery barrier: one value, any number of slots.
                self.heap.write_barrier_val(idx, val);
                if let HeapObj::Array(items) = self.heap.get_mut(idx) {
                    let n = items.len() as i32;
                    for i in start..end.min(n) {
                        items[i as usize] = val;
                    }
                }
                Ok(Some(Value::heap(idx)))
            }
            "slice" => {
                // LengthOfArrayLike precedes the start/end coercions.
                let len = match self.heap.get(idx) {
                    HeapObj::Array(items) => items.len() as i32,
                    _ => 0,
                };
                let s0 = if args.is_empty() {
                    0
                } else {
                    self.to_integer_or_zero(arg0)?
                };
                // An absent OR explicitly-`undefined` end defaults to the length.
                let e0 = if args.len() < 2 || args[1] == Value::UNDEFINED {
                    None
                } else {
                    Some(self.to_integer_or_zero(args[1])?)
                };
                let start = norm_index(s0.clamp(i32::MIN as i64, i32::MAX as i64) as i32, len);
                let end = match e0 {
                    None => len,
                    Some(e) => norm_index(e.clamp(i32::MIN as i64, i32::MAX as i64) as i32, len),
                };
                // A coercion that resized the array leaves the range to be read
                // per index (HasProperty + Get): an index it removed becomes a
                // hole in a result that is still `end - start` long.
                let live_len = match self.heap.get(idx) {
                    HeapObj::Array(items) => items.len() as i32,
                    _ => 0,
                };
                // Only a hole inside the range is read through the prototype
                // chain, so only the range is scanned: scanning the whole
                // array made a 16-element slice of a 160k-element array cost
                // the 160k.
                let clean = live_len == len
                    && !self.arr_props.contains_key(&idx)
                    && match self.heap.get(idx) {
                        HeapObj::Array(items) => {
                            start >= end || !Value::any_hole(&items[start as usize..end as usize])
                        }
                        _ => false,
                    };
                let slice: Vec<Value> = if start < end {
                    if clean {
                        let count = (end - start) as usize;
                        self.charge_native_work(count as u64)?;
                        self.admit_bulk(count, std::mem::size_of::<Value>())?;
                        let mut v = self.heap.take_arr_buf(count);
                        if let HeapObj::Array(items) = self.heap.get(idx) {
                            v.extend_from_slice(&items[start as usize..end as usize]);
                        }
                        v
                    } else {
                        // Spec copy: HasProperty(k) (proto-aware, accessors fire)
                        // then Get; an ABSENT index stays absent in the result.
                        let mut v = Vec::with_capacity((end - start) as usize);
                        for k in start..end {
                            match self.array_iter_get(Value::heap(idx), k as usize)? {
                                Some(x) => v.push(x),
                                None => v.push(Value::HOLE),
                            }
                        }
                        v
                    }
                } else {
                    Vec::new()
                };
                // slice does ArraySpeciesCreate(O, count) where count == slice.len().
                let n = slice.len();
                Ok(Some(self.array_from_species_len(
                    Value::heap(idx),
                    slice,
                    n,
                    true,
                )?))
            }
            "map" => {
                // The driver holds its own lock, released around each callback.
                drop(gc);
                self.array_each(
                    idx,
                    arg0,
                    EachMode::Map,
                    args.get(1).copied().unwrap_or(Value::UNDEFINED),
                )
            }
            "filter" => {
                // The driver holds its own lock, released around each callback.
                drop(gc);
                self.array_each(
                    idx,
                    arg0,
                    EachMode::Filter,
                    args.get(1).copied().unwrap_or(Value::UNDEFINED),
                )
            }
            "forEach" => {
                // The driver holds its own lock, released around each callback.
                drop(gc);
                self.array_each(
                    idx,
                    arg0,
                    EachMode::ForEach,
                    args.get(1).copied().unwrap_or(Value::UNDEFINED),
                )
            }
            // Short-circuiting callback searches. They stop at the first match, so
            // they use call_value directly (the all-elements array_each driver
            // doesn't fit); the callback receives (element, index).
            "find" | "findIndex" | "some" | "every" => {
                // The driver holds its own lock, released around each callback.
                drop(gc);
                let kind = ScanKind::of(name).expect("a predicate search");
                self.array_scan(idx, kind, args, None)
            }
            "reduce" => {
                drop(gc);
                self.array_reduce(idx, args, None)
            }
            "sort" => {
                let cmp = arg0;
                // A non-undefined, non-callable comparator is a TypeError.
                if cmp != Value::UNDEFINED && !self.is_callable(cmp) {
                    return Err(Thrown::from_static(
                        "TypeError: The comparison function must be either a function or undefined",
                    ));
                }
                let receiver = Value::heap(idx);
                // The elements are rooted wherever a comparator or a `toString`
                // runs (`sort_values_held`).
                drop(gc);
                // Fast path: a plain dense array (no side table, no holes) — every
                // index 0..len is an own present element, so the raw backing slice is
                // observably identical to the [[Get]]/[[Set]] protocol. Keeps the hot
                // path at snapshot speed.
                let fast = match self.heap.get(idx) {
                    HeapObj::Array(items) => {
                        !self.arr_props.contains_key(&idx)
                            && !self.array_is_virtual(idx)
                            && items.iter().all(|v| !v.is_hole())
                    }
                    _ => false,
                };
                if fast {
                    let n = match self.heap.get(idx) {
                        HeapObj::Array(items) => items.len(),
                        _ => 0,
                    };
                    let mut snapshot = self.bulk_vec(n)?;
                    if let HeapObj::Array(items) = self.heap.get(idx) {
                        snapshot.extend_from_slice(items);
                    }
                    self.sort_values_held(receiver, &mut snapshot, cmp)?;
                    // The comparator may have taken elements out of the array,
                    // and a collection since may have made it old.
                    self.heap.write_barrier(idx);
                    if let HeapObj::Array(items) = self.heap.get_mut(idx) {
                        if items.len() > n {
                            // A comparator that appended to the array: the sort
                            // writes indices 0..len only, so what it added past
                            // them stays.
                            items[..n].copy_from_slice(&snapshot);
                        } else {
                            *items = snapshot;
                        }
                    }
                    return Ok(Some(receiver));
                }
                // SortIndexedProperties via the [[Get]]/[[Set]]/[[Delete]] protocol:
                // own/inherited accessor INDICES fire their getters/setters, holes read
                // their prototype value, and a getter that mutates the array mid-sort is
                // observed. `len` is read ONCE up front (LengthOfArrayLike) — the JS
                // length, which for a virtual array is past its dense store.
                let len = match self.heap.get(idx) {
                    HeapObj::Array(_) if !by_get => self.js_array_len(idx),
                    _ => {
                        let lv = self.get_prop(receiver, "length")?;
                        let n = self.to_number_strict(lv)?;
                        if n.is_nan() || n <= 0.0 {
                            0
                        } else {
                            n.min((u32::MAX as f64) - 1.0) as usize
                        }
                    }
                };
                // A VIRTUAL array with nothing that could observe an absent
                // index visits only the indices it holds: the same values in
                // the same order, without an O(length) walk over its holes.
                let virtual_present = if self.array_is_virtual(idx) {
                    self.virtual_array_present(idx, 0, len)
                } else {
                    None
                };
                let sparse = virtual_present.is_some();
                let item_count = self.with_host_roots(&[receiver], |vm| {
                    let gathered = vm.held_list(Vec::new());
                    match virtual_present {
                        Some(present) => {
                            for i in present {
                                let v = vm.get_index(receiver, Value::num(i as f64))?;
                                vm.held_push(gathered, v);
                            }
                        }
                        None => {
                            // Every index is looked up here and again below, for
                            // the trailing deletes: a length only names them.
                            vm.admit_lookups((len as u64).saturating_mul(2))?;
                            for i in 0..len {
                                // array_iter_get = ? HasProperty(O,i) ? ? Get(O,i) : skip.
                                if let Some(v) = vm.array_iter_get(receiver, i)? {
                                    vm.held_push(gathered, v);
                                }
                            }
                        }
                    }
                    // (The list keeps the values rooted, in gathering order.)
                    let mut sorted = vm.array_snapshot(gathered);
                    vm.sort_values(&mut sorted, cmp)?;
                    let count = sorted.len();
                    for (j, v) in sorted.into_iter().enumerate() {
                        vm.set_index(receiver, Value::num(j as f64), v, true)?;
                    }
                    Ok::<usize, Thrown>(count)
                })?;
                // Deleting an index the array does not hold is a no-op, so a
                // sparse array deletes only the ones it holds NOW (a comparator
                // may have added some), in the same ascending order.
                let doomed = if sparse {
                    self.virtual_array_present(idx, item_count, len)
                } else {
                    None
                };
                match doomed {
                    Some(present) => {
                        for j in present {
                            self.delete_property(receiver, &j.to_string())?;
                        }
                    }
                    None => {
                        for j in item_count..len {
                            self.delete_property(receiver, &j.to_string())?;
                        }
                    }
                }
                Ok(Some(receiver))
            }
            "reduceRight" => {
                let cb = arg0;
                if !self.is_callable(cb) {
                    return Err(Thrown::from_static(
                        "TypeError: Reduce callback is not a function",
                    ));
                }
                let (mut i, last) = match self.heap.get(idx) {
                    HeapObj::Array(items) => (items.len(), items.last().copied()),
                    _ => (0, None),
                };
                let mut acc = if args.len() >= 2 {
                    args[1]
                } else if let Some(last) = last {
                    i -= 1;
                    last
                } else {
                    return Err(Thrown::from_static(
                        "TypeError: Reduce of empty array with no initial value",
                    ));
                };
                let receiver = Value::heap(idx);
                // The accumulator is held by nothing else between two callbacks.
                drop(gc);
                let roots = self.host_result_roots.len();
                let slot = self.host_root_slot(acc);
                let (native, win) = self.open_cb_window(cb, Value::UNDEFINED);
                let mut err: Option<Thrown> = None;
                while i > 0 {
                    i -= 1;
                    // Live read; skip an index now past the live length (a callback
                    // shortened the array) — reduceRight HasProperty-skips absent ones.
                    let v = match self.array_iter_get(Value::heap(idx), i) {
                        Ok(Some(v)) => v,
                        Ok(None) => continue,
                        Err(e) => {
                            err = Some(e);
                            break;
                        }
                    };
                    let call_args = [acc, v, Value::int(i as i32), receiver];
                    match self.run_cb_elem(&native, win, cb, &call_args, Value::UNDEFINED) {
                        Ok(r) => {
                            acc = r;
                            self.host_result_roots[slot] = acc;
                        }
                        Err(e) => {
                            err = Some(e);
                            break;
                        }
                    }
                }
                self.regs.truncate(win);
                self.host_result_roots.truncate(roots);
                if let Some(e) = err {
                    return Err(e);
                }
                Ok(Some(acc))
            }
            "flatMap" => {
                // The same FlattenIntoArray walk the array-LIKE receiver takes
                // (see the `flat`/`flatMap` arm above), not a dense snapshot:
                // step 5.b is `HasProperty(source, P)` on the LIVE receiver, so
                // a mapper that shrinks the array — `a.flatMap(e => { a.length
                // = 3; return e; })` — must stop visiting the removed indices.
                let receiver = Value::heap(idx);
                drop(gc);
                // LengthOfArrayLike precedes the IsCallable check (step 2, then 3).
                let lv = self.get_prop(receiver, "length")?;
                let lf = self.to_number_strict(lv)?;
                let source_len = if lf.is_nan() || lf <= 0.0 {
                    0u64
                } else {
                    lf.trunc().min(9_007_199_254_740_991.0) as u64
                };
                let cb = arg0;
                if !self.is_callable(cb) {
                    return Err(Thrown::from_static("TypeError: flatMap mapper is not a function"));
                }
                let this_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                // ArraySpeciesCreate(O, 0) is step 4 — before the walk, and its
                // `constructor` / @@species Gets are observable there.
                let target = self.array_species_create(receiver, 0)?;
                self.flatten_into_array_result(receiver, source_len, 1, Some((cb, this_arg)), target)
                    .map(Some)
            }
            "findLast" | "findLastIndex" => {
                let cb = arg0;
                if !self.is_callable(cb) {
                    return Err(Thrown::join3("TypeError: ", &*name, " predicate is not a function"));
                }
                let this_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                let receiver = Value::heap(idx);
                // `len` is captured once; each element is read LIVE (a callback may mutate
                // the array). findLast/findLastIndex visit EVERY index (no HasProperty
                // skip), so an absent/hole index is the inherited value or undefined.
                let len = match self.heap.get(idx) {
                    HeapObj::Array(items) => items.len(),
                    _ => 0,
                };
                // The element is the answer after its predicate ran, which may
                // have taken it out of the array.
                drop(gc);
                let roots = self.host_result_roots.len();
                let slot = self.host_root_slot(Value::UNDEFINED);
                let (native, win) = self.open_cb_window(cb, this_arg);
                let mut found: Result<Option<Value>, Thrown> = Ok(None);
                for i in (0..len).rev() {
                    let v = match self.array_iter_get(Value::heap(idx), i) {
                        Ok(opt) => opt.unwrap_or(Value::UNDEFINED),
                        Err(e) => {
                            found = Err(e);
                            break;
                        }
                    };
                    self.host_result_roots[slot] = v;
                    let call_args = [v, Value::int(i as i32), receiver];
                    let r = match self.run_cb_elem(&native, win, cb, &call_args, this_arg) {
                        Ok(r) => r,
                        Err(e) => {
                            found = Err(e);
                            break;
                        }
                    };
                    if self.truthy(r) {
                        found = Ok(Some(if name == "findLast" {
                            v
                        } else {
                            Value::int(i as i32)
                        }));
                        break;
                    }
                }
                self.regs.truncate(win);
                self.host_result_roots.truncate(roots);
                Ok(Some(match found? {
                    Some(v) => v,
                    None => if name == "findLast" {
                        Value::UNDEFINED
                    } else {
                        Value::int(-1)
                    },
                }))
            }
            "toSorted" => {
                // Like sort() but returns a NEW array; the receiver is unchanged.
                let cmp = arg0;
                if cmp != Value::UNDEFINED && !self.is_callable(cmp) {
                    return Err(Thrown::from_static(
                        "TypeError: The comparison function must be either a function or undefined",
                    ));
                }
                let mut snapshot = self.array_snapshot_get(idx)?;
                drop(gc);
                self.sort_values_held(Value::heap(idx), &mut snapshot, cmp)?;
                Ok(Some(self.alloc_array_current_realm(snapshot)))
            }
            "toReversed" => {
                // Read in SPEC order: out[k] = Get(O, len-k-1). A snapshot-then-reverse
                // would read indices ascending, but a getter's side effect (e.g. it
                // shrinks the array) makes the read order observable, so the descending
                // `from` sequence must be honoured.
                let len = match self.heap.get(idx) {
                    HeapObj::Array(items) => items.len(),
                    _ => 0,
                };
                let this = Value::heap(idx);
                self.charge_native_work((len as u64).saturating_mul(8))?;
                self.admit_bulk(len, std::mem::size_of::<Value>())?;
                let mut out = if len > 0 {
                    self.heap.take_arr_buf(len)
                } else {
                    Vec::new()
                };
                for k in 0..len {
                    let from = len - k - 1;
                    out.push(self.array_iter_get(this, from)?.unwrap_or(Value::UNDEFINED));
                }
                Ok(Some(self.alloc_array_current_realm(out)))
            }
            "splice" => {
                // splice(start, deleteCount?, ...items): mutate in place, return
                // the removed elements (start may be negative).
                let len = match self.heap.get(idx) {
                    HeapObj::Array(items) => items.len(),
                    _ => 0,
                };
                let s = self.to_integer_or_zero(arg0)?;
                // start and deleteCount clamp in i64 before narrowing: `as
                // usize` first wraps 2^32 to 0 on a 32-bit host.
                let start = if s < 0 {
                    (len as i64 + s).max(0) as usize
                } else {
                    s.min(len as i64) as usize
                };
                // deleteCount: 0 args → 0; 1 arg → len-start; else ToInteger(arg1).
                let del = if args.is_empty() {
                    0
                } else if args.len() < 2 {
                    len - start
                } else {
                    let d = self.to_integer_or_zero(args[1])?;
                    d.clamp(0, (len - start) as i64) as usize
                };
                let insert = self.copy_arguments(args.get(2..).unwrap_or(&[]))?;
                self.admit_splice(idx, len - start - del, del, insert.len())?;
                // Step 8: ArraySpeciesCreate(O, actualDeleteCount) precedes every
                // element read and the mutation itself — a `constructor`/@@species
                // getter, and the species constructor, must observe the array as it
                // was BEFORE the splice (they ran after it, seeing the new length).
                let species_target = self.array_species_create(Value::heap(idx), del as u64)?;
                // Nursery barrier for the inserted values.
                for &v in &insert {
                    self.heap.write_barrier_val(idx, v);
                }
                let removed: Vec<Value> = match self.heap.get_mut(idx) {
                    // Re-clamp to the current length (a coercion valueOf, or the
                    // species constructor just called, may have resized).
                    HeapObj::Array(items) => {
                        let n = items.len();
                        let st = start.min(n);
                        let en = (start + del).min(n);
                        items.splice(st..en, insert).collect()
                    }
                    _ => Vec::new(),
                };
                self.heap.bump_version(idx); // length/contents changed
                let n = removed.len();
                match species_target {
                    // ArrayCreate in the CURRENT realm — see alloc_array_current_realm.
                    None => Ok(Some(self.alloc_array_current_realm(removed))),
                    Some(a) => {
                        for (i, v) in removed.into_iter().enumerate() {
                            // A HOLE marks an ABSENT source index: it stays absent
                            // on A rather than being defined as undefined.
                            if !v.is_hole() {
                                self.create_data_property_or_throw(a, i as u64, v)?;
                            }
                        }
                        // Step 10: Set(A, "length", actualDeleteCount, true).
                        self.set_prop(a, "length", Value::num(n as f64), true)?;
                        Ok(Some(a))
                    }
                }
            }
            // Array iterators (real iterator objects with .next(), proto =
            // %ArrayIteratorPrototype%). values() is also the default @@iterator.
            // LIVE: each next() re-reads the array, so mutations made during
            // iteration are observed (the spec iterator is a generator over O).
            "values" => Ok(Some(self.make_live_iterator(idx, 1, self.array_iter_proto))),
            "keys" => Ok(Some(self.make_live_iterator(idx, 0, self.array_iter_proto))),
            "entries" => Ok(Some(self.make_live_iterator(idx, 2, self.array_iter_proto))),
            "toLocaleString" => {
                self.with_array_stringify_guard(idx, |vm| {
                    // Join each element's own toLocaleString(locales, options)
                    // with ","; nullish -> "".
                    let snapshot = if vm.arr_props.contains_key(&idx) || vm.array_has_holes(idx) {
                        vm.array_snapshot_get(idx)?
                    } else {
                        vm.array_snapshot(idx)
                    };
                    let fwd = [
                        args.first().copied().unwrap_or(Value::UNDEFINED),
                        args.get(1).copied().unwrap_or(Value::UNDEFINED),
                    ];
                    // Each result is ToString'd EXACTLY, as `join` does it.
                    let mut out: Vec<u8> = Vec::new();
                    for (i, v) in snapshot.into_iter().enumerate() {
                        if i != 0 {
                            vm.append_guest_wtf8(&mut out, b",")?;
                        }
                        if v.is_nullish() {
                            continue;
                        }
                        let f = vm.get_prop(v, "toLocaleString")?;
                        if !vm.is_callable(f) {
                            return Err(Thrown::from_static("TypeError: toLocaleString is not callable"));
                        }
                        let r = vm.call_value(f, v, &fwd)?;
                        vm.append_guest_tostring(&mut out, r)?;
                    }
                    Ok(Some(vm.alloc_wtf8(out)))
                })
            }
            "with" => {
                // with(index, value): a COPY with one index replaced. The index is
                // relative (negative from the end) and NOT clamped — an out-of-range
                // index throws a RangeError. Per spec the replaced index is set to
                // `value` WITHOUT a [[Get]]; every OTHER index is read via Get (so an
                // inherited `Array.prototype[k]` at a hole is visited, but the replaced
                // slot's getter is NOT invoked).
                let len = match self.heap.get(idx) {
                    HeapObj::Array(items) => items.len(),
                    _ => 0,
                } as i64;
                let n = self.to_number_strict(arg0)?;
                let rel = if n.is_nan() { 0 } else { n.trunc() as i64 };
                let actual = if rel >= 0 { rel } else { len + rel };
                if actual < 0 || actual >= len {
                    return Err(Thrown::from_static("RangeError: Invalid index"));
                }
                let value = args.get(1).copied().unwrap_or(Value::UNDEFINED);
                let this = Value::heap(idx);
                let mut out = if len > 0 {
                    self.admit_bulk(len as usize, std::mem::size_of::<Value>())?;
                    self.heap.take_arr_buf(len as usize)
                } else {
                    Vec::new()
                };
                for k in 0..len as usize {
                    if k as i64 == actual {
                        out.push(value);
                    } else {
                        out.push(self.array_iter_get(this, k)?.unwrap_or(Value::UNDEFINED));
                    }
                }
                Ok(Some(self.alloc_array_current_realm(out)))
            }
            "toSpliced" => {
                // Like splice() but returns the modified COPY; receiver unchanged.
                // Only Number arguments reach here (see the generic routing
                // above); `as i64` is their ToIntegerOrInfinity (NaN -> 0,
                // +/-Infinity saturate and then clamp).
                let mut out = self.array_snapshot_get(idx)?;
                let len = out.len();
                let s = if arg0.is_number() {
                    arg0.as_f64() as i64
                } else {
                    0
                };
                // Clamped in i64, as in `splice`.
                let start = if s < 0 {
                    (len as i64 + s).max(0) as usize
                } else {
                    s.min(len as i64) as usize
                };
                let del = if args.is_empty() {
                    // No start argument: skipCount/actualSkipCount are 0 — the
                    // result is an unchanged copy, NOT a delete-everything.
                    0
                } else if args.len() < 2 {
                    len - start
                } else {
                    let d = if args[1].is_number() {
                        args[1].as_f64() as i64
                    } else {
                        0
                    };
                    d.clamp(0, (len - start) as i64) as usize
                };
                let insert = self.copy_arguments(args.get(2..).unwrap_or(&[]))?;
                if out.try_reserve_exact(insert.len().saturating_sub(del)).is_err() {
                    return Err(self.allocation_refused());
                }
                out.splice(start..start + del, insert);
                Ok(Some(self.alloc_array_current_realm(out)))
            }
            "copyWithin" => {
                // A prototype index / accessor side table makes the per-index
                // Has/Get/Set/Delete protocol observable — route abstract.
                if self.arr_props.contains_key(&idx)
                    || self.array_proto_has_index
                    || self.proto_of.contains_key(&idx)
                {
                    return self.array_like_copy_within(Value::heap(idx), args);
                }
                // copyWithin(target, start, end?): copy the [start,end) slice over the
                // run beginning at target, in place. Reads from a raw snapshot
                // (HOLEs preserved) so overlapping ranges behave as if copied
                // from the original; a hole copies as a hole (delete).
                let len = match self.heap.get(idx) {
                    HeapObj::Array(items) => items.len() as i32,
                    _ => 0,
                };
                let i32c = |n: i64| n.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                let t0 = self.to_integer_or_zero(arg0)?;
                let s0 = if args.len() >= 2 {
                    self.to_integer_or_zero(args[1])?
                } else {
                    0
                };
                // An absent OR explicitly-`undefined` end defaults to the length.
                let e0 = if args.len() >= 3 && args[2] != Value::UNDEFINED {
                    self.to_integer_or_zero(args[2])?
                } else {
                    len as i64
                };
                let target = norm_index(i32c(t0), len);
                let start = norm_index(i32c(s0), len);
                let end = norm_index(i32c(e0), len);
                let count = (end - start).min(len - target).max(0);
                if count > 0 {
                    self.charge_native_work(count as u64)?;
                    self.admit_bulk(len as usize, std::mem::size_of::<Value>())?;
                    // A coerced arg's valueOf may have resized the array between
                    // capturing `len` and here: guard targets against the CURRENT
                    // length, and a now-out-of-range SOURCE deletes its target
                    // (HasProperty false → DeletePropertyOrThrow, = HOLE here).
                    let raw: Vec<Value> = match self.heap.get(idx) {
                        HeapObj::Array(items) => items.clone(),
                        _ => Vec::new(),
                    };
                    let snap_len = raw.len();
                    if let HeapObj::Array(items) = self.heap.get_mut(idx) {
                        for k in 0..count {
                            let (ti, si) = ((target + k) as usize, (start + k) as usize);
                            if si < snap_len {
                                // Set(O, to, v): grows past a shrunk length.
                                if ti >= items.len() {
                                    items.resize(ti + 1, Value::HOLE);
                                }
                                items[ti] = raw[si];
                            } else if ti < items.len() {
                                // Absent source → DeletePropertyOrThrow(to).
                                items[ti] = Value::HOLE;
                            }
                        }
                    }
                    self.heap.bump_version(idx);
                }
                Ok(Some(Value::heap(idx)))
            }
            _ => Ok(None),
        }
    }

    /// [`Vm::sort_values`] for values the caller has in a Rust list alone: they
    /// stay rooted while a comparator, or an object's ToString, runs. (Sorting
    /// only moves them, so one copy taken here covers every step.)
    pub(crate) fn sort_values_held(
        &mut self,
        receiver: Value,
        items: &mut Vec<Value>,
        cmp: Value,
    ) -> Result<(), Thrown> {
        let runs_code = |vm: &Self, v: Value| {
            if cmp == Value::UNDEFINED {
                vm.is_object_value(v)
            } else {
                v.is_heap()
            }
        };
        if !items.iter().any(|&v| runs_code(self, v)) {
            return self.sort_values(items, cmp);
        }
        self.with_host_roots(&[receiver, cmp], |vm| {
            vm.held_list(items.clone());
            vm.sort_values(items, cmp)
        })
    }

    /// SortIndexedProperties over the gathered values. The callers have
    /// Charge a method that moves the whole dense store of `idx` in place, at
    /// an eighth of a unit an element: it is one `memmove`, and a queue taken
    /// from the front of an array does it for every element. (A spent budget
    /// is terminal: the next instruction reports it.)
    #[inline]
    fn charge_array_move(&mut self, idx: u32) {
        if let HeapObj::Array(items) = self.heap.get(idx) {
            let _ = self.charge_native_work(items.len() as u64 / 8);
        }
    }

    /// Admit a splice of `insert` elements for `del` in the dense array `idx`,
    /// before `tail` more: the store's growth, the array of what was removed,
    /// and the tail that moves (as in [`Self::charge_array_move`]).
    fn admit_splice(&mut self, idx: u32, tail: usize, del: usize, insert: usize) -> Result<(), Thrown> {
        let moved = if insert == del { 0 } else { tail };
        self.charge_native_work(insert as u64 + moved as u64 / 8)?;
        self.admit_bulk(del, std::mem::size_of::<Value>())?;
        self.reserve_array_store(idx, insert.saturating_sub(del))
    }

    /// SortIndexedProperties over the gathered values. Both callers have
    /// validated the comparator. Undefined sorts last without a comparison.
    fn sort_values(&mut self, items: &mut Vec<Value>, cmp: Value) -> Result<(), Thrown> {
        let len = items.len();
        // A comparator pays its own steps; the default order is compared here,
        // about log2(len) times an element.
        if cmp == Value::UNDEFINED {
            let units = 16 * u64::from(usize::BITS - len.leading_zeros());
            self.charge_native_work((len as u64).saturating_mul(units))?;
        }
        items.retain(|&v| v != Value::UNDEFINED);
        // A lone defined value is never compared. Even ToString would be
        // observable for objects and would incorrectly throw for a Symbol.
        if items.len() > 1 {
            if cmp == Value::UNDEFINED {
                self.default_sort(items)?;
            } else {
                self.comparator_sort(items, cmp)?;
            }
        }
        items.resize(len, Value::UNDEFINED);
        Ok(())
    }

    /// Default SortCompare over defined values. Precompute the keys because
    /// ToString can run JS, then sort stably by UTF-16 code units.
    ///
    /// The keys are WTF-8. A Rust `String` key compared in UTF-8 byte order,
    /// which is code-point order: an astral character (a surrogate pair,
    /// 0xD800..) sorted after U+E000..U+FFFF instead of before it, and every
    /// lone surrogate became U+FFFD and compared equal to the others.
    fn default_sort(&mut self, values: &mut [Value]) -> Result<(), Thrown> {
        // Integer keys fit in the sort record. Keep their decimal bytes
        // inline, using the same lexicographic ordering as ordinary strings.
        enum Key {
            Int([u8; 12], u8),
            Text(Vec<u8>, bool),
        }
        impl Key {
            fn bytes(&self) -> (&[u8], bool) {
                match self {
                    #[cfg(feature = "wasm-lite")]
                    Self::Int(buf, len) => (&buf[..*len as usize], true),
                    #[cfg(not(feature = "wasm-lite"))]
                    Self::Int(buf, start) => (&buf[*start as usize..], true),
                    Self::Text(bytes, plain) => (bytes, *plain),
                }
            }
        }
        let mut keyed = Vec::with_capacity(values.len());
        for &v in values.iter() {
            let key = if v.is_int() {
                let (buf, bound) = super::coerce::fmt_i32_buf(v.as_int());
                // Lite compares two integer keys as fixed-width words.
                // Right padding with zeros preserves prefix order because
                // every decimal digit and the minus sign sort above NUL.
                #[cfg(feature = "wasm-lite")]
                let (buf, bound) = {
                    let mut key = [0u8; 12];
                    key[..12 - bound].copy_from_slice(&buf[bound..]);
                    (key, 12 - bound)
                };
                Key::Int(buf, bound as u8)
            } else {
                let bytes = self.to_wtf8_string(v)?;
                // Byte order is code-unit order below the surrogate range.
                let plain = !bytes.iter().any(|&b| b >= 0xED);
                Key::Text(bytes, plain)
            };
            keyed.push((key, v));
        }
        keyed.sort_by(|(a, _), (b, _)| {
            #[cfg(feature = "wasm-lite")]
            if let (Key::Int(a, _), Key::Int(b, _)) = (a, b) {
                let prefix = |x: &[u8; 12]| u64::from_be_bytes(x[..8].try_into().unwrap());
                let suffix = |x: &[u8; 12]| u32::from_be_bytes(x[8..].try_into().unwrap());
                return prefix(a).cmp(&prefix(b)).then_with(|| suffix(a).cmp(&suffix(b)));
            }
            let (a, pa) = a.bytes();
            let (b, pb) = b.bytes();
            if pa && pb { a.cmp(b) } else { wtf8_code_unit_cmp(a, b) }
        });
        for (dst, (_, value)) in values.iter_mut().zip(keyed) {
            *dst = value;
        }
        Ok(())
    }

    /// Stable bottom-up merge sort driven by a JS comparator (`cmp(a,b) < 0` ⇒
    /// `a` before `b`). O(n log n) comparisons — vs the old insertion sort's
    /// O(n²), which dominated `Array.sort` for non-trivial sizes. Stable: on a tie
    /// (on `<= 0`, and on the NaN that SortCompare maps to +0) the LEFT run's
    /// element wins, preserving original order. The comparator re-enters the VM
    /// (`call_value`) and may throw — from the call or from its own ToNumber.
    fn exact_numeric_sub_sort_cmp(&mut self, cmp: Value, items: &[Value]) -> Option<&'p [Instr; 2]> {
        // This is deliberately an exact-bytecode specialization, not a
        // source-text heuristic. Only a real immutable user Func/Closure can
        // enter; Bound/Proxy/native callables and closures with lexical cells
        // retain the ordinary callback path.
        if !cmp.is_heap() {
            return None;
        }
        // Outside the WebAssembly artifact profile a recorder traces each
        // instruction's function and register base, which an elided frame
        // cannot reproduce: a metered or traced VM keeps the real callback.
        // (The artifact profile's hook keeps only the tick and heap-poll
        // schedule, which `run_exact_numeric_sub_sort_cmp` replays.)
        #[cfg(all(
            feature = "instrument",
            not(all(feature = "safe-sandbox", feature = "meter-only", not(feature = "jit")))
        ))]
        if self.instr_rec.is_some() {
            return None;
        }
        let fid = match self.heap.get(cmp.heap_index()) {
            HeapObj::Func(fid) => *fid,
            HeapObj::Closure { func, upvalues, .. } if upvalues.is_empty() => *func,
            _ => return None,
        };
        let p = self.func(fid as usize);

        if !exact_numeric_sub_sort_proto(p) {
            return None;
        }

        // Subtraction is side-effect-free only after both operands are already
        // JS Numbers. Any object/string/BigInt/Symbol must reach the ordinary
        // callback so ToNumeric/ToNumber and user coercion still run. Do this
        // before even growing the reusable register backing store: a rejected
        // sort must enter the established path without fast-path preparation.
        if !items.iter().all(|v| v.is_number()) {
            return None;
        }

        // A real call would reject at these boundaries before executing its
        // first opcode. A frame-vector growth is rare and can affect the host
        // allocation boundary, so decline unless one slot is already resident.
        let needed = self.regs.len().checked_add((p.reg_count as usize).max(1))?;
        if self.frames.len() >= MAX_FRAMES
            || self.reentry_exhausted()
            || self.frames.len() == self.frames.capacity()
            || self.regs_would_overflow(needed)
        {
            return None;
        }

        // Reproduce the ordinary callback's first register-window growth before
        // `comparator_sort` moves or mutates any item. Resize and truncate are
        // deliberately adjacent with no fallible operation or early return in
        // between, so every admitted success/error path starts the merge with
        // exactly the caller's live register length. This retains the allocation,
        // initialized high-water, and heap-preflight footprint of the first real
        // callback while later comparisons can elide unobservable frame contents.
        let win = self.regs.len();
        self.regs.resize(needed, Value::UNDEFINED);
        self.regs.truncate(win);
        debug_assert_eq!(self.regs.len(), win);

        p.code.as_slice().try_into().ok()
    }

    #[inline(always)]
    #[cfg_attr(
        not(all(feature = "safe-sandbox", feature = "meter-only", not(feature = "jit"))),
        allow(unused_variables)
    )]
    fn run_exact_numeric_sub_sort_cmp(
        &mut self,
        code: &'p [Instr; 2],
        left: Value,
        right: Value,
    ) -> Result<f64, Thrown> {
        // The ordinary callback executes exactly `Sub; Return`. Enter the same
        // two dispatch ticks, in order, so a budget that permits Sub but not
        // Return stops at precisely the historical boundary and every periodic
        // heap audit remains on its original instruction number.
        // This specialization exists only in `meter-only`, whose hook ignores
        // register base/instruction identity and retains just the exact tick and
        // heap-poll schedule. The comparator bytecode IPs remain exact (0, 1);
        // there is no trace/fid location channel in this artifact profile.
        // Every other profile admits the fast path only with no recorder
        // (`exact_numeric_sub_sort_cmp`), so it has no tick to replay.
        // Full Wasm can charge this pure pair together away from meter
        // stops. Lite keeps the smaller scalar path. At either stop, use
        // the original ticks below for precise budget and heap checks.
        #[cfg(all(feature = "safe-sandbox", feature = "meter-only", not(any(feature = "jit", feature = "wasm-lite", test))))]
        if let Some(rec) = self.instr_rec.as_mut() {
            if rec.remaining > 2 && rec.remaining - 2 > rec.stop {
                rec.remaining -= 2;
                self.tail_reuse_streak = 0;
                return Ok(left.as_number_f64() - right.as_number_f64());
            }
        }
        #[cfg(all(feature = "safe-sandbox", feature = "meter-only", not(feature = "jit")))]
        if self.instr_rec.is_some() {
            self.instrument_step(0, 0, &code[0])
                .map_err(|msg| Thrown(msg.to_string()))?;
        }
        let result = left.as_number_f64() - right.as_number_f64();
        #[cfg(all(feature = "safe-sandbox", feature = "meter-only", not(feature = "jit")))]
        if self.instr_rec.is_some() {
            self.instrument_step(0, 1, &code[1])
                .map_err(|msg| Thrown(msg.to_string()))?;
        }
        // `pop_frame_with` performs this on the ordinary Return path. Keep the
        // proper-tail-call safety streak independent of whether sort used the
        // elided callback frame.
        self.tail_reuse_streak = 0;
        Ok(result)
    }

    pub(crate) fn comparator_sort(
        &mut self,
        items: &mut Vec<Value>,
        cmp: Value,
    ) -> Result<(), Thrown> {
        let n = items.len();
        if n < 2 {
            return Ok(());
        }
        // Classify and preflight before moving or merging any elements. If the
        // exact call/meter contract cannot be reproduced, the complete sort
        // stays on the established callback implementation.
        let numeric_sub_code = self.exact_numeric_sub_sort_cmp(cmp, items);
        // The preflight proved a pure subtraction with no per-call recorder.
        // Integer ties are identical JS values. Keep doubles (including -0
        // and NaN) on the stable merge, with its original comparison order.
        #[cfg(all(jit_native, not(feature = "safe-sandbox")))]
        if numeric_sub_code.is_some() && int_sub_sort_enabled() && items.iter().all(|v| v.is_int()) {
            items.sort_unstable_by_key(|v| v.as_int());
            self.tail_reuse_streak = 0;
            return Ok(());
        }
        // Zero-window D3 direct comparator fast path: skips `native_cb_entry`,
        // register-window resize/clear, and activation push/pop unless `d3_cmp`
        // is absent or returns `SELF_CALL_DEOPT`.
        #[cfg(jit_native)]
        let mut d3_cmp = if numeric_sub_code.is_none() {
            self.d3_cb_target(cmp)
        } else {
            None
        };
        // Native-callback fast path (lazily initialized only when neither
        // `numeric_sub_code` nor `d3_cmp` handles a comparison): a compiled
        // non-capturing comparator is called directly over one reused register
        // window. `native = None` falls back to `call_value`.
        let mut native: Option<super::misc_methods::NativeCb> = None;
        let mut native_init = false;
        let win = self.regs.len();
        // Ping-pong between two local buffers (not self.regs/heap, so a comparator
        // that re-enters the VM and allocates can't invalidate them). Every caller
        // owns a private gathered/snapshot list and propagates an abrupt comparator
        // completion before committing it, so moving that Vec here is unobservable
        // on error and avoids a final copy back into the caller's slice.
        let mut a = std::mem::take(items);
        // Each pass overwrites all scratch slots. Copy initializes them
        // with a bulk memory operation instead of a tagged-value fill.
        let mut b = a.clone();
        let mut width = 1;
        let mut err: Option<Thrown> = None;
        'outer: while width < n {
            let mut lo = 0;
            while lo < n {
                let mid = (lo + width).min(n);
                let hi = (lo + 2 * width).min(n);
                // Merge a[lo..mid] and a[mid..hi] into b[lo..hi], stably.
                let (mut l, mut r, mut k) = (lo, mid, lo);
                // A merge makes at most hi - lo - 1 comparisons. If even
                // that many Sub/Return pairs cannot reach a poll or budget
                // stop, charge once for the actual number of comparisons.
                // At a boundary the original loop below replays every tick.
                #[cfg(all(feature = "safe-sandbox", feature = "meter-only", not(any(feature = "jit", feature = "wasm-lite", test))))]
                // Keep the scalar comparison for short merges and when
                // one side consistently wins. Only the interleaved case
                // benefits from selecting a value without a branch. These
                // probes decide the strategy, never the order of the sort.
                if width >= 16 && numeric_sub_code.is_some() && mid < hi
                    && a[mid - 1].as_number_f64() > a[mid].as_number_f64()
                    && a[hi - 1].as_number_f64() > a[lo].as_number_f64()
                    && a[lo].as_number_f64() != a[mid].as_number_f64()
                {
                    if let Some(rec) = self.instr_rec.as_mut() {
                        let bound = 2 * (hi - lo - 1) as i64;
                        if rec.remaining > bound && rec.remaining - bound > rec.stop {
                            while l < mid && r < hi {
                                let (left, right) = (a[l], a[r]);
                                // The sign test on x - y also takes the left
                                // value for NaNs, equal infinities and ±0.
                                let take_right = left.as_number_f64() > right.as_number_f64();
                                b[k] = if take_right { right } else { left };
                                r += take_right as usize;
                                l += (!take_right) as usize;
                                k += 1;
                            }
                            rec.remaining -= 2 * (k - lo) as i64;
                            self.tail_reuse_streak = 0;
                        }
                    }
                }
                while l < mid && r < hi {
                    let (left, right) = (a[l], a[r]);
                    let fast_ord: Option<Result<f64, Thrown>> = numeric_sub_code
                        .map(|code| self.run_exact_numeric_sub_sort_cmp(code, left, right));
                    let ord = match fast_ord {
                        Some(Ok(n)) => n,
                        Some(Err(e)) => {
                            err = Some(e);
                            break 'outer;
                        }
                        None => {
                            #[cfg(jit_native)]
                            let d3_res = if let Some((bridge, d3_entry, cb_idx)) = d3_cmp {
                                if self.heap.gc_requested() {
                                    d3_cmp = None;
                                    None
                                } else {
                                    let vm_ptr = self as *mut Vm as *mut core::ffi::c_void;
                                    let undef = Value::UNDEFINED.bits();
                                    let r_bits = bridge(
                                        d3_entry,
                                        vm_ptr,
                                        undef,
                                        cb_idx,
                                        left.bits(),
                                        right.bits(),
                                        undef,
                                    );
                                    if r_bits == crate::codegen::SELF_CALL_DEOPT {
                                        d3_cmp = None;
                                        None
                                    } else {
                                        Some(Value::from_bits(r_bits))
                                    }
                                }
                            } else {
                                None
                            };
                            #[cfg(not(jit_native))]
                            let d3_res: Option<Value> = None;
                            let c = if let Some(c) = d3_res {
                                c
                            } else {
                                if !native_init {
                                    native_init = true;
                                    native = self.native_cb_entry(cmp, Value::UNDEFINED);
                                    if let Some(super::misc_methods::NativeCb { callee_regs, .. }) =
                                        native
                                    {
                                        if self.regs_would_overflow(win + callee_regs) {
                                            native = None;
                                        } else {
                                            self.regs.resize(win + callee_regs, Value::UNDEFINED);
                                        }
                                    }
                                }
                                match self.run_cb_elem(
                                    &native,
                                    win,
                                    cmp,
                                    &[left, right],
                                    Value::UNDEFINED,
                                ) {
                                    Ok(c) => c,
                                    Err(e) => {
                                        err = Some(e);
                                        break 'outer;
                                    }
                                }
                            };
                            // SortCompare steps 5-7: the comparator result goes
                            // through ToNumber (objects may run user code, and
                            // BigInt/Symbol throws); NaN maps to +0, retaining
                            // the stable left-run order.
                            if c.is_number() {
                                c.as_number_f64()
                            } else {
                                #[cfg(jit_native)]
                                {
                                    // `ToNumber` on an object can run arbitrary JS
                                    // (`valueOf`), so drop the cached D3 fast path.
                                    d3_cmp = None;
                                }
                                match self.to_number_strict(c) {
                                    Ok(n) => n,
                                    Err(e) => {
                                        err = Some(e);
                                        break 'outer;
                                    }
                                }
                            }
                        }
                    };
                    if !(ord > 0.0) {
                        b[k] = left;
                        l += 1;
                    } else {
                        b[k] = right;
                        r += 1;
                    }
                    k += 1;
                }
                while l < mid {
                    b[k] = a[l];
                    l += 1;
                    k += 1;
                }
                while r < hi {
                    b[k] = a[r];
                    r += 1;
                    k += 1;
                }
                lo += 2 * width;
            }
            std::mem::swap(&mut a, &mut b);
            width *= 2;
        }
        if native.is_some() {
            self.regs.truncate(win); // release the reused window (success or error)
        }
        if let Some(e) = err {
            return Err(e);
        }
        *items = a;
        Ok(())
    }
}

fn exact_numeric_sub_sort_proto(p: &crate::bytecode::FuncProto) -> bool {
    // A simple two-parameter function has no default/destructuring prologue.
    // Rest/arguments, generators and async functions all have observable call
    // behaviour even when their final expression looks like subtraction, so
    // fail closed on every one. Captures are checked in both this immutable
    // proto and the concrete Closure at the call site.
    p.param_count == 2
        && p.length == 2
        && p.simple_params
        && p.rest_reg.is_none()
        && p.arguments_reg.is_none()
        && !p.is_generator
        && !p.is_async
        && p.non_constructable
        && p.lexical_this
        && p.upvalues.is_empty()
        && p.eval_sites.is_empty()
        && p.reg_count as usize > 3
        && matches!(
            p.code.as_slice(),
            [
                Instr::Sub { dst, a: 1, b: 2 },
                Instr::Return { src }
            ] if dst == src
        )
}

#[cfg(test)]
mod array_copy_elision_tests {
    #[test]
    fn default_sort_orders_mixed_integer_and_string_keys_stably() {
        let out = crate::run(r#"
        const a = [2, '10', -2, 10, 1, -12, -2147483648, 2147483647, undefined, '2', '\ud800', '\ue000'];
        const b = a.sort();
        console.log(b.slice(0, 9).map(v => typeof v === 'string' ? 's' + v : v).join(','));
        console.log(b[9].charCodeAt(0), b[10].charCodeAt(0), b[11]);
        "#).expect("script compiles");
        assert_eq!(out.error, None);
        assert_eq!(out.output, vec![
            "-12,-2,-2147483648,1,s10,10,2,s2,2147483647",
            "55296 57344 undefined",
        ]);
    }

    #[test]
    fn comparator_sort_move_keeps_success_and_abrupt_completion_semantics() {
        let outcome = crate::run(
            r#"
                let a = [3, 2, 1];
                let calls = 0;
                try {
                    a.sort(function () { calls++; throw new Error("stop"); });
                } catch (error) {}
                console.log(a.join(",") + ":" + calls);

                let b = [3, 1, 2];
                b.sort(function (x, y) { return x - y; });
                console.log(b.join(","));
            "#,
        )
        .expect("script compiles");
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.output, vec!["3,2,1:1", "1,2,3"]);
    }

    #[cfg(all(feature = "safe-sandbox", feature = "meter-only", not(feature = "jit")))]
    #[test]
    fn exact_numeric_sub_sort_keeps_number_and_fallback_semantics() {
        let outcome = crate::run(
            r#"
                let zeros = [0, -0, 0, -0];
                zeros.sort((x, y) => x - y);
                let signs = "";
                for (let i = 0; i < zeros.length; i++) {
                    signs += Object.is(zeros[i], -0) ? "-" : "+";
                }
                console.log(signs);

                let finite = [Infinity, 2, -Infinity, -2];
                finite.sort((x, y) => x - y);
                console.log(finite.join(","));

                let nan = [NaN, NaN, 1];
                nan.sort((x, y) => x - y);
                console.log(nan.join(","));

                let coercions = 0;
                let marker = { valueOf: function () { coercions++; return 2; } };
                let mixed = [3, marker, 1];
                mixed.sort((x, y) => x - y);
                console.log(
                    (mixed[0] === 1) + "," +
                    (mixed[1] === marker) + "," +
                    (mixed[2] === 3) + "," +
                    (coercions > 0)
                );

                let defaults = [3, 1, 2];
                defaults.sort((x = 0, y = 0) => x - y);
                let rests = [3, 1, 2];
                rests.sort((x, y, ...unused) => x - y);
                console.log(defaults.join(",") + "|" + rests.join(","));

                let big = [2n, 1n];
                let bigThrew = false;
                try { big.sort((x, y) => x - y); } catch (error) { bigThrew = true; }
                console.log(bigThrew);
            "#,
        )
        .expect("script compiles");
        assert_eq!(outcome.error, None);
        assert_eq!(
            outcome.output,
            vec![
                "+-+-",
                "-Infinity,-2,2,Infinity",
                "NaN,NaN,1",
                "true,true,true,true",
                "1,2,3|1,2,3",
                "true",
            ]
        );
    }

    #[cfg(all(feature = "safe-sandbox", feature = "meter-only", not(feature = "jit")))]
    #[test]
    fn exact_numeric_sub_classifier_fails_closed() {
        fn comparator_proto(src: &str) -> crate::bytecode::FuncProto {
            let ast = crate::front::parse_auto(src).expect("parses");
            let program = crate::compile::compile_main_program(&ast, src).expect("compiles");
            program.functions.last().expect("nested comparator").clone()
        }

        for src in ["let cmp = (x, y) => x - y;"] {
            let p = comparator_proto(src);
            assert!(super::exact_numeric_sub_sort_proto(&p), "admit {src}");
        }

        for src in [
            "let cmp = (x = 0, y = 0) => x - y;",
            "let cmp = (x, y, ...rest) => x - y;",
            "let cmp = async (x, y) => x - y;",
            "let cmp = function* (x, y) { return x - y; };",
            "let cmp = function (x, y) { return x - y; };",
            "let cmp = ([x], y) => x - y;",
            "let cmp = function (x, y) { void arguments; return x - y; };",
            "let cmp = (x, y) => y - x;",
            "let cmp = (() => { let z = 1; return (x, y) => x - y + z; })();",
        ] {
            let p = comparator_proto(src);
            assert!(!super::exact_numeric_sub_sort_proto(&p), "reject {src}");
        }
    }

    #[cfg(all(feature = "safe-sandbox", feature = "meter-only", not(feature = "jit")))]
    #[test]
    fn exact_numeric_sub_sort_preflights_and_restores_register_window() {
        let src = "let cmp = (x, y) => x - y;";
        let ast = crate::front::parse_auto(src).expect("parses");
        let program = crate::compile::compile_main_program(&ast, src).expect("compiles");
        let fid = (program.functions.len() - 1) as u32;
        let make_cmp = |vm: &mut super::Vm<'_>| {
            crate::value::Value::heap(vm.heap.alloc(crate::heap::HeapObj::Closure {
                func: fid,
                upvalues: crate::heap::Upvals::EMPTY,
                this_val: crate::value::Value::UNDEFINED,
            }))
        };

        // A non-Number rejects before any register preparation.
        let mut rejected = super::Vm::new(&program);
        rejected.frames.reserve(1);
        rejected.regs.resize(3, crate::value::Value::UNDEFINED);
        let rejected_cmp = make_cmp(&mut rejected);
        let rejected_len = rejected.regs.len();
        let rejected_high_water = rejected.regs.storage.len();
        let rejected_capacity = rejected.regs.capacity();
        assert!(rejected
            .exact_numeric_sub_sort_cmp(rejected_cmp, &[crate::value::Value::UNDEFINED])
            .is_none());
        assert_eq!(rejected.regs.len(), rejected_len);
        assert_eq!(rejected.regs.storage.len(), rejected_high_water);
        assert_eq!(rejected.regs.capacity(), rejected_capacity);

        // An admitted Number-only sort performs the ordinary first-call growth
        // synchronously, then restores the caller window before returning the
        // plan. Therefore a later comparison error has no window left to leak.
        let mut admitted = super::Vm::new(&program);
        admitted.frames.reserve(1);
        admitted.regs.resize(3, crate::value::Value::UNDEFINED);
        let admitted_cmp = make_cmp(&mut admitted);
        let caller_len = admitted.regs.len();
        let needed = caller_len + admitted.func(fid as usize).reg_count.max(1) as usize;
        assert!(admitted
            .exact_numeric_sub_sort_cmp(
                admitted_cmp,
                &[crate::value::Value::int(2), crate::value::Value::int(1)],
            )
            .is_some());
        assert_eq!(admitted.regs.len(), caller_len);
        assert!(admitted.regs.capacity() >= needed); // the growth is kept as the allocation
    }

    #[cfg(all(feature = "safe-sandbox", feature = "meter-only", not(feature = "jit")))]
    #[test]
    fn exact_numeric_sub_sort_replays_meter_and_return_boundary() {
        use crate::embed::{self, HostValue, ScriptState};

        const SRC: &str = r#"
            var values;
            function go() {
                values = [8, 3, 7, 4, 9, 2, 6, 5, 1, 0];
                values.sort((x, y) => x - y);
                return values[0];
            }
        "#;

        fn ready() -> (ScriptState, u32, u32) {
            let mut state = embed::compile_script(SRC).expect("compiles");
            state.run_init().expect("initializes");
            let symbols = state.symbols();
            let slot = |name: &str| {
                symbols
                    .iter()
                    .find(|symbol| symbol.name == name)
                    .unwrap_or_else(|| panic!("missing {name}"))
                    .index
            };
            (state, slot("go"), slot("values"))
        }

        let (mut measured, go, _) = ready();
        measured.set_limits(u64::MAX, None);
        assert_eq!(measured.call_slot(go, &[]), Ok(HostValue::Number(0.0)));
        let exact = measured.steps_used();
        assert!(exact > 20, "sort callback work was not metered: {exact}");

        let (mut replay, go, _) = ready();
        replay.set_limits(exact, None);
        assert_eq!(replay.call_slot(go, &[]), Ok(HostValue::Number(0.0)));
        assert_eq!(replay.steps_used(), exact);
        assert_eq!(replay.steps_remaining(), 0);

        // Locate the caller's sort instruction and allow exactly one more
        // tick: the comparator Sub executes, but its Return must be rejected.
        // Because Array.sort commits only after successful comparison, the
        // globally visible array must still be in its original order.
        let ast = crate::front::parse_auto(SRC).expect("parses");
        let program = crate::compile::compile_main_program(&ast, SRC).expect("compiles");
        let go_proto = program
            .functions
            .iter()
            .find(|p| p.name == "go")
            .expect("go proto");
        let sort_ip = go_proto
            .code
            .iter()
            .position(|i| matches!(i, crate::bytecode::Instr::CallMethod { .. }))
            .expect("sort call");
        let boundary = sort_ip as u64 + 2;

        let (mut stopped, go, values) = ready();
        stopped.set_limits(boundary, None);
        let error = stopped
            .call_slot(go, &[])
            .expect_err("Return must not execute after the last permitted Sub");
        assert!(error.contains("instruction budget"), "got {error:?}");
        assert_eq!(stopped.steps_used(), boundary);
        assert_eq!(
            stopped.get_slot(values),
            HostValue::Array(vec![
                HostValue::Number(8.0),
                HostValue::Number(3.0),
                HostValue::Number(7.0),
                HostValue::Number(4.0),
                HostValue::Number(9.0),
                HostValue::Number(2.0),
                HostValue::Number(6.0),
                HostValue::Number(5.0),
                HostValue::Number(1.0),
                HostValue::Number(0.0)
            ])
        );
    }

    #[cfg(not(jit_native))]
    #[test]
    fn non_jit_callbacks_capture_only_length_and_seed_but_read_elements_live() {
        let outcome = crate::run(
            r#"
                let a = [1, 2, 3];
                let seen = [];
                let mapped = a.map(function (value, index) {
                    seen.push(value);
                    if (index === 0) { a[1] = 20; a.push(4); }
                    return value * 2;
                });
                console.log(seen.join(",") + "|" + mapped.join(",") + "|" + a.join(","));

                let b = [1, 2, 3];
                let sum = b.reduce(function (acc, value, index) {
                    if (index === 1) { b[2] = 30; b.push(4); }
                    return acc + value;
                });
                console.log(sum + "|" + b.join(","));

                let getterCalls = 0;
                let overlaid = [, 2, 3];
                Object.defineProperty(overlaid, "0", {
                    configurable: true,
                    get: function () { getterCalls++; return 7; }
                });
                console.log(overlaid.reduce(function (x, y) { return x + y; }) + ":" + getterCalls);
            "#,
        )
        .expect("script compiles");
        assert_eq!(outcome.error, None);
        assert_eq!(
            outcome.output,
            vec!["1,20,3|2,40,6|1,20,3,4", "33|1,2,30,4", "12:1"]
        );
    }
}

#[cfg(all(test, feature = "safe-sandbox"))]
mod array_stringify_safety_tests {
    #[test]
    fn guest_visible_array_stringification_handles_cycles() {
        let outcome = crate::run(
            r#"
                let a = [];
                a[0] = a;
                console.log("A" + String(a) + "B");
                console.log("A" + ("" + a) + "B");
                console.log("A" + a.toLocaleString() + "B");
                let object = {};
                object[a] = 7;
                console.log(object[""]);

                let left = [];
                let right = [left];
                left[0] = right;
                console.log("A" + String(left) + "B");
            "#,
        )
        .expect("script compiles");
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.output, vec!["AB", "AB", "AB", "7", "AB"]);
    }

    #[test]
    fn deeply_nested_array_stringification_is_a_catchable_range_error() {
        let outcome = crate::run(
            r#"
                let value = [];
                for (let i = 0; i < 5; i++) value = [value];
                let caught = "none";
                try { String(value); } catch (error) {
                    caught = (error instanceof RangeError) + ":" + error.message;
                }
                console.log(caught);
            "#,
        )
        .expect("script compiles");
        assert_eq!(outcome.error, None);
        assert_eq!(
            outcome.output,
            vec!["true:array stringification nesting limit exceeded"]
        );
    }

    #[test]
    fn array_like_native_loops_fail_before_hostile_length_work() {
        // One past the live cap, so raising MAX_NATIVE_ITERATION_WORK (v0.0.10
        // took it from 262,144 to 67,108,864) keeps this a hostile length.
        let hostile_len = crate::vm::MAX_NATIVE_ITERATION_WORK + 2;
        let source = r#"
                const huge = { length: __HOSTILE_LEN__ };
                const results = [];
                for (const run of [
                    () => Array.prototype.forEach.call(huge, () => {}),
                    () => Array.prototype.indexOf.call(huge, 1),
                    () => Array.prototype.fill.call(huge, 0),
                    () => Array.prototype.shift.call(huge),
                    () => Array.prototype.toReversed.call(huge),
                    () => Reflect.apply(function () {}, null, huge),
                ]) {
                    try { run(); results.push("completed"); }
                    catch (error) { results.push(error instanceof RangeError ? "range" : "other"); }
                }
                console.log(results.join(","));
                console.log(Array.prototype.indexOf.call({ length: 1000000000 }, 1, 999999999));
            "#
        .replace("__HOSTILE_LEN__", &hostile_len.to_string());
        let outcome = crate::run(&source).expect("script compiles");
        assert_eq!(outcome.error, None);
        assert_eq!(
            outcome.output,
            vec!["range,range,range,range,range,range", "-1"]
        );
    }

    #[test]
    fn deeply_nested_flat_is_a_catchable_range_error() {
        let outcome = crate::run(
            r#"
                let value = [1];
                for (let i = 0; i < 65; i++) value = [value];
                try {
                    value.flat(Infinity);
                    console.log("completed");
                } catch (error) {
                    console.log((error instanceof RangeError) + ":" + error.message);
                }
            "#,
        )
        .expect("script compiles");
        assert_eq!(outcome.error, None);
        assert_eq!(
            outcome.output,
            vec!["true:array flattening nesting limit exceeded"]
        );
    }
}
