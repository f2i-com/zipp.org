//! PATCH (see VENDORED.md): native x86-64 compilation of the classical
//! backtracker's bytecode.
//!
//! This is an execution tier, not a second regex engine: it compiles the
//! EXISTING `CompiledRegex` instruction stream (insn.rs) to machine code that
//! reproduces `classicalbacktrack.rs`'s `try_at_pos` exactly — the same
//! backtrack stack entries, the same capture-group save/restore discipline,
//! the same one-char-loop min/max scan, and the same possessive/skip-hint
//! behavior — over byte-addressed input (`AsciiInput`). Semantics therefore
//! carry by construction; anything outside the supported subset (general
//! `EnterLoop`/`LoopAgain`, backreferences, lookaround, multi-byte loop
//! bodies) declines at compile time and keeps the interpreter, as does every
//! non-x86-64 target and every non-byte input.
//!
//! Per-attempt contract (mirrors `try_at_pos` with `Forward`):
//!   - entry: capture groups all unset; a fresh backtrack stack. The emitted
//!     prologue establishes "all unset" itself (`ZIPP_NO_RX_GROUPINIT=1`
//!     moves that back to a Rust-side `fill` before every entry).
//!   - success: returns the end offset; groups hold the match's captures.
//!   - failure: returns "no match"; the scratch slots may hold the failed
//!     attempt's partial writes, and NOTHING reads them — the wrappers
//!     publish groups only on success, and the interpreter (which owns a
//!     separate `GroupData` array) restores its own while unwinding. The next
//!     native entry re-clears the scratch before it can observe them.
//!
//! Every single-character matcher (Char, CharICase, CharSet, Bracket,
//! AsciiBracket, ByteSet2/3/4, MatchAny, dot) is lowered to one shared
//! primitive — "test the next byte against a 256-entry table" — where the
//! table is computed at JIT-compile time by evaluating the interpreter's own
//! matcher for each byte value 0..=255. That makes byte-level parity with the
//! `AsciiInput` interpreter a table-construction fact rather than a
//! re-implementation risk.
//!
//! Off-switch: `ZIPP_NO_RX_JIT=1`. Compile policy: a regex compiles on its
//! Nth forward byte attempt (`ZIPP_RX_JIT_THRESHOLD`, default 64), so cold
//! regexes never pay compilation. `ZIPP_RXSTATS=1` reports compiled/declined/
//! native/interpreted counts (see `stats`).

use crate::bytesearch::{ByteSet, charset_contains};
use crate::insn::{CompiledRegex, Insn, StartPredicate};
use crate::matchers::{ASCIICharProperties, CharProperties};
use core::cell::{Cell, UnsafeCell};
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi, ExecutableBuffer, dynasm};
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// Counters (`ZIPP_RXSTATS=1`; compile-time events count unconditionally).
// ---------------------------------------------------------------------------

static COMPILED: AtomicU64 = AtomicU64::new(0);
static DECLINED_UNSUPPORTED: AtomicU64 = AtomicU64::new(0);
static DECLINED_LIMITS: AtomicU64 = AtomicU64::new(0);
static NATIVE_ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static FALLBACK_ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static BAILS: AtomicU64 = AtomicU64::new(0);
/// Scan sessions opened (`with_session`) — per call, not per attempt.
///
/// PATCH: this used to tick UNCONDITIONALLY, which put a `lock xadd` on every
/// JS-level regex operation (~750k of them on the regex-log-scan row). It is
/// an instrument, so it now ticks only when something can read it: `RXSTATS`,
/// or a test that has touched one of the `__rx*_force` hooks (every reader of
/// `session_stats` in the harness does, and they read DELTAS). The
/// unconditional tick comes back with `ZIPP_NO_RX_GROUPINIT=1`, which reverts
/// this whole patch together.
static SESSIONS: AtomicU64 = AtomicU64::new(0);

/// Set by any `__rx*_force` test hook. See `session_count_enabled`.
static TESTHOOK_USED: AtomicBool = AtomicBool::new(false);

#[inline]
fn session_count_enabled() -> bool {
    TESTHOOK_USED.load(Ordering::Relaxed)
        || crate::classicalbacktrack::rxstats::enabled()
        || !groupinit_enabled()
}

/// Scan sessions opened.
pub(crate) fn session_stats() -> u64 {
    SESSIONS.load(Ordering::Relaxed)
}

/// (compiled, declined: unsupported insn, declined: limits, native attempts,
/// interpreter attempts on byte inputs, native bails).
pub(crate) fn stats() -> (u64, u64, u64, u64, u64, u64) {
    let l = |c: &AtomicU64| c.load(Ordering::Relaxed);
    (
        l(&COMPILED),
        l(&DECLINED_UNSUPPORTED),
        l(&DECLINED_LIMITS),
        l(&NATIVE_ATTEMPTS),
        l(&FALLBACK_ATTEMPTS),
        l(&BAILS),
    )
}

// ---------------------------------------------------------------------------
// Gate: env off-switch, compile threshold, and the test-harness override.
// ---------------------------------------------------------------------------

/// Test override: 0 = normal policy, 1 = force off, 2 = force on (compile on
/// the first attempt). Set via `__rxjit_force` for the differential harness.
static FORCE: AtomicU8 = AtomicU8::new(0);

pub(crate) fn force(mode: Option<bool>) {
    TESTHOOK_USED.store(true, Ordering::Relaxed);
    FORCE.store(
        match mode {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        },
        Ordering::Relaxed,
    );
}

#[inline(always)]
fn env_disabled() -> bool {
    static V: AtomicU8 = AtomicU8::new(0);
    match V.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => env_disabled_slow(&V),
    }
}

#[cold]
#[inline(never)]
fn env_disabled_slow(cell: &AtomicU8) -> bool {
    let off = std::env::var_os("ZIPP_NO_RX_JIT").is_some_and(|v| v != "0")
        || std::env::var_os("ZIPP_NOJIT").is_some_and(|v| v != "0");
    cell.store(if off { 2 } else { 1 }, Ordering::Relaxed);
    off
}

fn threshold() -> u32 {
    static V: OnceLock<u32> = OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("ZIPP_RX_JIT_THRESHOLD")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(64)
    })
}

/// Test override for the scan session: 0 = env policy, 1 = force off, 2 =
/// force on. Set via `__rx_scansession_force` for the differential harness.
static SESSION_FORCE: AtomicU8 = AtomicU8::new(0);

pub(crate) fn session_force(mode: Option<bool>) {
    TESTHOOK_USED.store(true, Ordering::Relaxed);
    SESSION_FORCE.store(
        match mode {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        },
        Ordering::Relaxed,
    );
}

#[inline(always)]
fn session_env_disabled() -> bool {
    static V: AtomicU8 = AtomicU8::new(0);
    match V.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => env_flag_slow(&V, "ZIPP_NO_RX_SCANSESSION"),
    }
}

#[cold]
#[inline(never)]
fn env_flag_slow(cell: &AtomicU8, name: &str) -> bool {
    let off = std::env::var_os(name).is_some_and(|v| v != "0");
    cell.store(if off { 2 } else { 1 }, Ordering::Relaxed);
    off
}

/// Whether a lazy loop's block scan ends with one block laid over bytes
/// already scanned (`emit_lazy_last_block`). `ZIPP_NO_RX_LAZY_LAST_BLOCK=1`
/// keeps the byte loop for every tail; it is read when a program is compiled.
fn last_block_enabled() -> bool {
    static V: AtomicU8 = AtomicU8::new(0);
    match V.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => !env_flag_slow(&V, "ZIPP_NO_RX_LAZY_LAST_BLOCK"),
    }
}

/// Whether a greedy loop gives back down to the next position its follow
/// can begin at (`Handler::GreedyFollow`). `ZIPP_NO_RX_GREEDY_RETREAT=1`
/// keeps one position a visit; it is read when a program is compiled.
fn greedy_retreat_enabled() -> bool {
    static V: AtomicU8 = AtomicU8::new(0);
    match V.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => !env_flag_slow(&V, "ZIPP_NO_RX_GREEDY_RETREAT"),
    }
}

/// Whether the advance loop may hoist the per-attempt wrapper into a session
/// (`ZIPP_NO_RX_SCANSESSION=1` keeps the legacy `run_attempt` path).
#[inline(always)]
pub(crate) fn session_enabled() -> bool {
    match SESSION_FORCE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => !session_env_disabled(),
    }
}

/// Test override for the read-only session-entry gate: 0 = env policy, 1 =
/// force off, 2 = force on. Set via `__rx_acqgate_force` for the differential
/// harness.
static ACQGATE_FORCE: AtomicU8 = AtomicU8::new(0);

pub(crate) fn acqgate_force(mode: Option<bool>) {
    TESTHOOK_USED.store(true, Ordering::Relaxed);
    ACQGATE_FORCE.store(
        match mode {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        },
        Ordering::Relaxed,
    );
}

#[inline(always)]
fn acqgate_env_disabled() -> bool {
    static V: AtomicU8 = AtomicU8::new(0);
    match V.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => env_flag_slow(&V, "ZIPP_NO_RX_ACQGATE"),
    }
}

/// Whether the session entry probes read-only (`acquire_if_compiled`) instead
/// of ticking the use counter once per scan call (`ZIPP_NO_RX_ACQGATE=1`
/// restores the entry tick).
#[inline(always)]
pub(crate) fn acqgate_enabled() -> bool {
    match ACQGATE_FORCE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => !acqgate_env_disabled(),
    }
}

/// Test override for the emitted group reset: 0 = env policy, 1 = force off,
/// 2 = force on. Set via `__rx_groupinit_force` for the differential harness.
/// Read at COMPILE time only — a regex that has already compiled keeps the
/// arm it was emitted with, and `JitCode::resets_groups` records which.
static GROUPINIT_FORCE: AtomicU8 = AtomicU8::new(0);

pub(crate) fn groupinit_force(mode: Option<bool>) {
    TESTHOOK_USED.store(true, Ordering::Relaxed);
    GROUPINIT_FORCE.store(
        match mode {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        },
        Ordering::Relaxed,
    );
}

#[inline(always)]
fn groupinit_env_disabled() -> bool {
    static V: AtomicU8 = AtomicU8::new(0);
    match V.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => env_flag_slow(&V, "ZIPP_NO_RX_GROUPINIT"),
    }
}

/// Whether the compiled prologue owns the per-attempt capture-slot reset
/// (`ZIPP_NO_RX_GROUPINIT=1` keeps the Rust-side `fill` in the attempt loop).
/// Consulted once per `compile`, never per attempt.
#[inline]
fn groupinit_enabled() -> bool {
    match GROUPINIT_FORCE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => !groupinit_env_disabled(),
    }
}

/// Capture groups whose reset is unrolled into the prologue. Past this the
/// emitted stores stop paying for the code they add to EVERY entry of a
/// compiled regex, so the Rust `fill` is kept instead. The row's regexes have
/// 0, 1, 2 and 4 groups; the cap is far above that.
const MAX_PROLOGUE_RESET_GROUPS: usize = 64;

// ---------------------------------------------------------------------------
// The per-regex slot: use counter + lazily compiled code.
// ---------------------------------------------------------------------------

/// Compilation state cached on the `CompiledRegex`. Cloning a regex clones it
/// COLD: the twin re-earns compilation through its own counter.
#[derive(Default)]
pub struct JitSlot {
    count: AtomicU32,
    code: OnceLock<Option<JitCode>>,
}

impl Clone for JitSlot {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl core::fmt::Debug for JitSlot {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("JitSlot")
            .field("compiled", &self.code.get().map(Option::is_some))
            .finish()
    }
}

impl JitSlot {
    /// Executable mapping retained by this slot, rounded to the mapping size
    /// reported by dynasmrt rather than merely the bytes written into it.
    pub(crate) fn resident_bytes(&self) -> usize {
        self.code
            .get()
            .and_then(Option::as_ref)
            .map_or(0, |code| code._buf.size())
    }

    /// The native code for this regex, compiling it if this attempt crosses
    /// the use threshold. `None` means "run the interpreter" (cold, declined,
    /// or switched off).
    #[inline]
    pub(crate) fn acquire(&self, re: &CompiledRegex) -> Option<&JitCode> {
        if let Some(code) = self.code.get() {
            let code = code.as_ref();
            if code.is_none() && crate::classicalbacktrack::rxstats::enabled() {
                FALLBACK_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
            }
            return code;
        }
        match FORCE.load(Ordering::Relaxed) {
            1 => return None,
            2 => {}
            _ => {
                if env_disabled() {
                    return None;
                }
                let n = self.count.fetch_add(1, Ordering::Relaxed);
                if n < threshold() {
                    if crate::classicalbacktrack::rxstats::enabled() {
                        FALLBACK_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
                    }
                    return None;
                }
            }
        }
        self.code.get_or_init(|| compile(re)).as_ref()
    }

    /// Read-only twin of `acquire`: the native code if this regex has ALREADY
    /// compiled, else `None` — no use-counter tick, no fallback-stats tick,
    /// no compile. Scan entries probe with this so a scan that attempts zero
    /// positions cannot advance the compile threshold; the counter still
    /// ticks per real attempt (`attempt_at` -> `acquire`). Under FORCE it
    /// behaves as `acquire`'s code.get()-first arm: compiled code is
    /// returned regardless of the force mode.
    #[inline]
    pub(crate) fn acquire_if_compiled(&self) -> Option<&JitCode> {
        self.code.get().and_then(|c| c.as_ref())
    }

    /// Whether this slot holds compiled native code (test hook).
    pub(crate) fn is_compiled(&self) -> bool {
        self.code.get().is_some_and(|c| c.is_some())
    }
}

// ---------------------------------------------------------------------------
// Runtime context and the attempt wrapper.
// ---------------------------------------------------------------------------

/// The block the native code reads its world from. Field offsets are baked
/// into the emitted code — keep in sync with the prologue in `emit_code`.
#[repr(C)]
struct JitCtx {
    input: *const u8,   // 0x00
    len: u64,           // 0x08
    start: u64,         // 0x10: in = start offset; out (scan_mode=1) = match/overflow start
    groups: *mut u64,   // 0x18: 2 slots per group; u64::MAX = unset
    bt_base: *mut u64,  // 0x20: backtrack stack (32-byte entries)
    bt_limit: *mut u64, // 0x28: last allowed entry start
    skip_hint: u64,     // 0x30: out; u64::MAX = none
    loops: *mut u64,    // 0x38: 2 slots per loop: [iters, entry]
    scan_mode: u64,     // 0x40: 0 = single attempt, 1 = fused forward scan
}

/// Compiled native code for one regex. The entry reproduces one forward
/// `try_at_pos` attempt; returns end offset, -1 (no match) or -2 (backtrack
/// buffer full — the caller grows it and reruns, or bails to the interpreter).
pub(crate) struct JitCode {
    /// Keeps the mapping alive; `entry` and optional `scan_entry` point into it.
    _buf: ExecutableBuffer,
    entry: unsafe extern "win64" fn(*mut JitCtx) -> i64,
    /// Optional fused search-loop entry that advances `rbx` across failed
    /// candidates natively (inlined SSE2 ByteSet1/2/3, ByteBracket table, or
    /// Arbitrary) without returning across the Win64 ABI per candidate.
    scan_entry: Option<unsafe extern "win64" fn(*mut JitCtx) -> i64>,
    groups: usize,
    loops: usize,
    /// Whether the emitted prologue sets all `2 * groups` capture slots to
    /// `u64::MAX` on every entry. When true the callers skip the Rust-side
    /// refill; when false (switch off, or too many groups to unroll) they
    /// must still do it. Recorded per compilation, so flipping the switch
    /// after a regex compiled cannot desynchronize the two.
    resets_groups: bool,
    /// Whether the emitted prologue zeroes all `2 * loops` loop slots on entry.
    resets_loops: bool,
}

impl JitCode {
    #[inline(always)]
    pub(crate) fn has_scan_entry(&self) -> bool {
        self.scan_entry.is_some()
    }
}

// ExecutableBuffer is an immutable mapped region after finalize; the entry
// pointer is only ever called, never written through.
unsafe impl Send for JitCode {}
unsafe impl Sync for JitCode {}

pub(crate) enum Outcome {
    Match {
        end: usize,
        skip_hint: u64,
    },
    NoMatch {
        skip_hint: u64,
    },
    /// Native gave up (backtrack buffer cap); rerun the attempt interpreted.
    Bail,
}

pub(crate) enum ScanOutcome {
    Match {
        start: usize,
        end: usize,
    },
    NoMatch,
    /// Native gave up (backtrack buffer cap) while attempting at byte offset
    /// `pos`; caller should resume interpreted from `pos`.
    BailAt(usize),
}

struct Scratch {
    groups: Vec<u64>,
    loops: Vec<u64>,
    bt: Vec<u64>,
}

struct ScratchCell {
    in_use: Cell<bool>,
    inner: UnsafeCell<Scratch>,
}

struct ScratchGuard<'a>(&'a Cell<bool>);
impl Drop for ScratchGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        self.0.set(false);
    }
}

thread_local! {
    static SCRATCH: ScratchCell = ScratchCell {
        in_use: Cell::new(false),
        inner: UnsafeCell::new(Scratch {
            groups: Vec::new(),
            loops: Vec::new(),
            // 1024 entries of 4 u64s to start; grows on demand.
            bt: vec![0u64; 4096],
        }),
    };
}

/// Hard cap on the native backtrack buffer (u64s): 32 MB. Past this the
/// attempt reruns in the interpreter (whose stack is a plain growable Vec).
const MAX_BT_U64S: usize = 1 << 22;

/// `f` has ONE call site here, outside the thread-local accessor's closure:
/// inlined, its result reaches the caller in registers. Inside the accessor
/// it was a function of its own whose `Outcome` came back through memory,
/// written as two words and copied out as one 16-byte load, a store the
/// load cannot be forwarded from: 4 ns of every attempt on a short subject.
#[inline(always)]
fn with_scratch<R>(f: impl FnOnce(&mut Scratch) -> R) -> R {
    // SAFETY: the cell is this thread's and outlives the call (it is
    // dropped at thread exit, and nothing here runs then).
    let cell = unsafe { &*SCRATCH.with(|cell| cell as *const ScratchCell) };
    let mut fallback: Option<Scratch> = None;
    let mut guard: Option<ScratchGuard<'_>> = None;
    let s = if !cell.in_use.get() {
        cell.in_use.set(true);
        guard = Some(ScratchGuard(&cell.in_use));
        // SAFETY: `in_use` guarantees exclusive mutable access on this thread
        // for the duration of `f` (even across unwind via `guard`).
        unsafe { &mut *cell.inner.get() }
    } else {
        fallback.insert(Scratch {
            groups: Vec::new(),
            loops: Vec::new(),
            bt: vec![0u64; 4096],
        })
    };
    let r = f(s);
    drop(guard);
    r
}

/// Run one native attempt at byte offset `start`. On a match, `set_group` is
/// called for every capture group with (index, start, end) — u64::MAX = unset.
#[inline]
pub(crate) fn run_attempt(
    code: &JitCode,
    bytes: &[u8],
    start: usize,
    mut set_group: impl FnMut(usize, u64, u64),
) -> Outcome {
    with_scratch(|s| loop {
        // The scratch is shared across regexes on this thread, so the
        // LENGTH is always re-established; the VALUE fill is the emitted
        // prologue's job whenever it owns the reset.
        let need = code.groups * 2;
        if s.groups.len() < need {
            s.groups.resize(need, u64::MAX);
        } else if !code.resets_groups && need > 0 {
            s.groups[..need].fill(u64::MAX);
        }
        let need_loops = code.loops * 2;
        if s.loops.len() < need_loops {
            s.loops.resize(need_loops, 0);
        } else if !code.resets_loops && need_loops > 0 {
            s.loops[..need_loops].fill(0);
        }
        let mut ctx = JitCtx {
            input: bytes.as_ptr(),
            len: bytes.len() as u64,
            start: start as u64,
            groups: s.groups.as_mut_ptr(),
            bt_base: s.bt.as_mut_ptr(),
            // Entries are 4 u64s; the last allowed entry starts 4 short.
            bt_limit: unsafe { s.bt.as_mut_ptr().add(s.bt.len() - 4) },
            skip_hint: u64::MAX,
            loops: s.loops.as_mut_ptr(),
            scan_mode: 0,
        };
        // SAFETY: the code only reads `bytes[0..len)`, reads/writes the
        // scratch arrays within the bounds passed here, and follows the
        // declared calling convention.
        let r = unsafe { (code.entry)(&mut ctx) };
        match r {
            -2 => {
                let grown = s.bt.len() * 2;
                if grown > MAX_BT_U64S {
                    BAILS.fetch_add(1, Ordering::Relaxed);
                    return Outcome::Bail;
                }
                s.bt.resize(grown, 0);
                // Retry from scratch: an attempt is deterministic.
            }
            -1 => {
                if crate::classicalbacktrack::rxstats::enabled() {
                    NATIVE_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
                }
                return Outcome::NoMatch {
                    skip_hint: ctx.skip_hint,
                };
            }
            end => {
                if crate::classicalbacktrack::rxstats::enabled() {
                    NATIVE_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
                }
                for g in 0..code.groups {
                    set_group(g, s.groups[g * 2], s.groups[g * 2 + 1]);
                }
                return Outcome::Match {
                    end: end as usize,
                    skip_hint: ctx.skip_hint,
                };
            }
        }
    })
}

/// The thread's scratch for one call of a span entry ([`attempt_spans`],
/// [`scan_spans`]), or `None` when it is lent out already. [`with_scratch`]
/// answers that case with buffers of its own, which costs every call an
/// `Option<Scratch>` to drop and a closure that is a function of its own; a
/// span entry has a decline to give instead, and its caller a general entry
/// that takes it.
#[inline(always)]
fn borrow_scratch() -> Option<(&'static mut Scratch, ScratchGuard<'static>)> {
    // SAFETY: the cell is this thread's and outlives the call (it is
    // dropped at thread exit, and nothing here runs then).
    let cell: &'static ScratchCell = unsafe { &*SCRATCH.with(|cell| cell as *const ScratchCell) };
    if cell.in_use.get() {
        return None;
    }
    cell.in_use.set(true);
    // SAFETY: `in_use` gives this call the scratch until the guard drops.
    Some((unsafe { &mut *cell.inner.get() }, ScratchGuard(&cell.in_use)))
}

/// [`run_attempt`] for `Regex::attempt_ascii_spans`: the groups go straight
/// into `spans` as `u32` pairs, and the answer comes back in a register.
#[inline]
pub(crate) fn attempt_spans(code: &JitCode, bytes: &[u8], start: usize, spans: &mut [u32]) -> u64 {
    let Some((s, _lent)) = borrow_scratch() else {
        return crate::api::Regex::ATTEMPT_DECLINED;
    };
    loop {
        let need = code.groups * 2;
        if s.groups.len() < need {
            s.groups.resize(need, u64::MAX);
        } else if !code.resets_groups && need > 0 {
            s.groups[..need].fill(u64::MAX);
        }
        let need_loops = code.loops * 2;
        if s.loops.len() < need_loops {
            s.loops.resize(need_loops, 0);
        } else if !code.resets_loops && need_loops > 0 {
            s.loops[..need_loops].fill(0);
        }
        let mut ctx = JitCtx {
            input: bytes.as_ptr(),
            len: bytes.len() as u64,
            start: start as u64,
            groups: s.groups.as_mut_ptr(),
            bt_base: s.bt.as_mut_ptr(),
            // Entries are 4 u64s; the last allowed entry starts 4 short.
            bt_limit: unsafe { s.bt.as_mut_ptr().add(s.bt.len() - 4) },
            skip_hint: u64::MAX,
            loops: s.loops.as_mut_ptr(),
            scan_mode: 0,
        };
        // SAFETY: as in `run_attempt`.
        let r = unsafe { (code.entry)(&mut ctx) };
        match r {
            -2 => {
                let grown = s.bt.len() * 2;
                if grown > MAX_BT_U64S {
                    BAILS.fetch_add(1, Ordering::Relaxed);
                    return crate::api::Regex::ATTEMPT_DECLINED;
                }
                s.bt.resize(grown, 0);
            }
            -1 => return crate::api::Regex::ATTEMPT_MISS,
            end => {
                for (g, pair) in spans.chunks_exact_mut(2).take(code.groups).enumerate() {
                    let (a, b) = (s.groups[g * 2], s.groups[g * 2 + 1]);
                    if a == u64::MAX || b == u64::MAX {
                        pair[0] = u32::MAX;
                        pair[1] = u32::MAX;
                    } else {
                        pair[0] = a as u32;
                        pair[1] = b as u32;
                    }
                }
                return end as u64;
            }
        }
    }
}

/// [`Session::scan_first`] for `Regex::scan_ascii_spans`: one search by the
/// program's own scan loop, the groups written into `spans` as `u32` pairs
/// and the match returned as `start << 32 | end`. `None` when this program
/// has no scan loop. A search that runs out of backtrack room is declined
/// whole: the caller's general entry repeats it, and that entry knows how to
/// hand the rest to the interpreter.
#[inline]
pub(crate) fn scan_spans(code: &JitCode, bytes: &[u8], start: usize, spans: &mut [u32]) -> Option<u64> {
    let scan_fn = code.scan_entry?;
    let Some((s, _lent)) = borrow_scratch() else {
        return Some(crate::api::Regex::ATTEMPT_DECLINED);
    };
    Some({
        let need = code.groups * 2;
        if s.groups.len() < need {
            s.groups.resize(need, u64::MAX);
        } else if !code.resets_groups && need > 0 {
            s.groups[..need].fill(u64::MAX);
        }
        let need_loops = code.loops * 2;
        if s.loops.len() < need_loops {
            s.loops.resize(need_loops, 0);
        } else if !code.resets_loops && need_loops > 0 {
            s.loops[..need_loops].fill(0);
        }
        let mut ctx = JitCtx {
            input: bytes.as_ptr(),
            len: bytes.len() as u64,
            start: start as u64,
            groups: s.groups.as_mut_ptr(),
            bt_base: s.bt.as_mut_ptr(),
            // Entries are 4 u64s; the last allowed entry starts 4 short.
            bt_limit: unsafe { s.bt.as_mut_ptr().add(s.bt.len() - 4) },
            skip_hint: u64::MAX,
            loops: s.loops.as_mut_ptr(),
            scan_mode: 1,
        };
        loop {
            // SAFETY: as in `Session::scan_first`.
            let r = unsafe { scan_fn(&mut ctx) };
            match r {
                -2 => {
                    let grown = s.bt.len() * 2;
                    if grown > MAX_BT_U64S {
                        BAILS.fetch_add(1, Ordering::Relaxed);
                        break crate::api::Regex::ATTEMPT_DECLINED;
                    }
                    s.bt.resize(grown, 0);
                    ctx.bt_base = s.bt.as_mut_ptr();
                    ctx.bt_limit = unsafe { s.bt.as_mut_ptr().add(s.bt.len() - 4) };
                    // `ctx.start` holds the candidate that overflowed.
                    ctx.skip_hint = u64::MAX;
                }
                -1 => break crate::api::Regex::ATTEMPT_MISS,
                end => {
                    for (g, pair) in spans.chunks_exact_mut(2).take(code.groups).enumerate() {
                        let (a, b) = (s.groups[g * 2], s.groups[g * 2 + 1]);
                        if a == u64::MAX || b == u64::MAX {
                            pair[0] = u32::MAX;
                            pair[1] = u32::MAX;
                        } else {
                            pair[0] = a as u32;
                            pair[1] = b as u32;
                        }
                    }
                    break (ctx.start << 32) | end as u64;
                }
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Scan session: the per-call form of the attempt wrapper. One advance loop's
// worth of attempts shares a single TLS borrow, groups sizing, and context
// build; each attempt only refills the group slots and re-enters the code.
// ---------------------------------------------------------------------------

pub(crate) struct Session<'s> {
    code: &'s JitCode,
    ctx: JitCtx,
    groups: &'s mut Vec<u64>,
    loops: &'s mut Vec<u64>,
    bt: &'s mut Vec<u64>,
}

/// Open a session over `bytes` and run `f` inside it. The thread-local
/// scratch backs the session; if it is already borrowed (regress-internal
/// re-entry — none exists today) the session degrades to freshly allocated
/// buffers rather than panicking.
#[inline]
pub(crate) fn with_session<R>(
    code: &JitCode,
    bytes: &[u8],
    f: impl FnOnce(&mut Session) -> R,
) -> R {
    if session_count_enabled() {
        SESSIONS.fetch_add(1, Ordering::Relaxed);
    }
    with_scratch(|s| {
        f(&mut Session::new(
            code,
            bytes,
            &mut s.groups,
            &mut s.loops,
            &mut s.bt,
        ))
    })
}

impl<'s> Session<'s> {
    #[inline]
    fn new(
        code: &'s JitCode,
        bytes: &'s [u8],
        groups: &'s mut Vec<u64>,
        loops: &'s mut Vec<u64>,
        bt: &'s mut Vec<u64>,
    ) -> Self {
        let need = code.groups * 2;
        if groups.len() < need {
            groups.resize(need, u64::MAX);
        } else if !code.resets_groups && need > 0 {
            groups[..need].fill(u64::MAX);
        }
        let need_loops = code.loops * 2;
        if loops.len() < need_loops {
            loops.resize(need_loops, 0);
        } else if !code.resets_loops && need_loops > 0 {
            loops[..need_loops].fill(0);
        }
        let ctx = JitCtx {
            input: bytes.as_ptr(),
            len: bytes.len() as u64,
            start: 0,
            groups: groups.as_mut_ptr(),
            bt_base: bt.as_mut_ptr(),
            // Entries are 4 u64s; the last allowed entry starts 4 short.
            bt_limit: unsafe { bt.as_mut_ptr().add(bt.len() - 4) },
            skip_hint: u64::MAX,
            loops: loops.as_mut_ptr(),
            scan_mode: 0,
        };
        Self {
            code,
            ctx,
            groups,
            loops,
            bt,
        }
    }

    /// Run one native attempt at byte offset `start`; the per-attempt
    /// contract is `run_attempt`'s. On a match, `set_group` is called for
    /// every capture group with (index, start, end) — u64::MAX = unset.
    pub(crate) fn attempt(
        &mut self,
        start: usize,
        mut set_group: impl FnMut(usize, u64, u64),
    ) -> Outcome {
        debug_assert!(start as u64 <= self.ctx.len);
        loop {
            // A failed attempt leaves partial group writes behind, so every
            // entry starts from all-unset. The compiled prologue does that
            // itself when it owns the reset (`resets_groups`); otherwise the
            // refill happens here, as it always did.
            //
            // `self.groups` and `self.loops` are never resized inside a session
            // (only `bt` is, on the -2 retry below), so `ctx.groups`/`ctx.loops`
            // stay the pointers `Session::new` stored.
            if !self.code.resets_groups {
                self.groups.fill(u64::MAX);
            }
            if !self.code.resets_loops && !self.loops.is_empty() {
                self.loops.fill(0);
            }
            self.ctx.start = start as u64;
            self.ctx.skip_hint = u64::MAX;
            self.ctx.scan_mode = 0;
            // SAFETY: as in `run_attempt` — the code only reads the input
            // slice `with_session` was given (alive for the whole session)
            // and stays within the scratch bounds in `ctx`.
            let r = unsafe { (self.code.entry)(&mut self.ctx) };
            match r {
                -2 => {
                    let grown = self.bt.len() * 2;
                    if grown > MAX_BT_U64S {
                        BAILS.fetch_add(1, Ordering::Relaxed);
                        return Outcome::Bail;
                    }
                    self.bt.resize(grown, 0);
                    // The resize can move the buffer: recompute the context
                    // pointers before the retry.
                    self.ctx.bt_base = self.bt.as_mut_ptr();
                    self.ctx.bt_limit = unsafe { self.bt.as_mut_ptr().add(self.bt.len() - 4) };
                }
                -1 => {
                    if crate::classicalbacktrack::rxstats::enabled() {
                        NATIVE_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
                    }
                    return Outcome::NoMatch {
                        skip_hint: self.ctx.skip_hint,
                    };
                }
                end => {
                    if crate::classicalbacktrack::rxstats::enabled() {
                        NATIVE_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
                    }
                    for g in 0..self.code.groups {
                        set_group(g, self.groups[g * 2], self.groups[g * 2 + 1]);
                    }
                    return Outcome::Match {
                        end: end as usize,
                        skip_hint: self.ctx.skip_hint,
                    };
                }
            }
        }
    }

    /// Run a fused native search loop from byte offset `start` until the first
    /// match or end of subject, crossing the Win64 ABI ONCE instead of once per
    /// candidate position. Requires `self.code.scan_entry.is_some()`.
    pub(crate) fn scan_first(
        &mut self,
        start: usize,
        mut set_group: impl FnMut(usize, u64, u64),
    ) -> ScanOutcome {
        let scan_fn = self.code.scan_entry.expect("scan_first requires scan_entry");
        self.ctx.start = start as u64;
        self.ctx.skip_hint = u64::MAX;
        self.ctx.scan_mode = 1;
        loop {
            let r = unsafe { scan_fn(&mut self.ctx) };
            match r {
                -2 => {
                    let grown = self.bt.len() * 2;
                    if grown > MAX_BT_U64S {
                        BAILS.fetch_add(1, Ordering::Relaxed);
                        return ScanOutcome::BailAt(self.ctx.start as usize);
                    }
                    self.bt.resize(grown, 0);
                    self.ctx.bt_base = self.bt.as_mut_ptr();
                    self.ctx.bt_limit = unsafe { self.bt.as_mut_ptr().add(self.bt.len() - 4) };
                    // self.ctx.start still holds the exact candidate that overflowed.
                    self.ctx.skip_hint = u64::MAX;
                }
                -1 => return ScanOutcome::NoMatch,
                end => {
                    for g in 0..self.code.groups {
                        set_group(g, self.groups[g * 2], self.groups[g * 2 + 1]);
                    }
                    return ScanOutcome::Match {
                        start: self.ctx.start as usize,
                        end: end as usize,
                    };
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Compile-time planning: classify the insn stream, or decline.
// ---------------------------------------------------------------------------

/// Caps chosen far above anything hot real-world patterns need (e.g. large
/// HTML/CSS selector alternations); past them the interpreter is fine.
const MAX_INSNS: usize = 16384;
const MAX_GROUPS: usize = 1024;
const MAX_LOOPS: usize = 256;

enum LookStep {
    Test(usize),
    Seq(Vec<u8>),
    Sol { multiline: bool, lt: usize },
    Eol { multiline: bool, lt: usize },
    Wb { invert: bool, w: usize },
    /// Provably backtrack-free one-char loop inside a forward lookahead
    /// (followed by Goal, Eol, or a disjoint Test/Seq).
    DisjointLoop { t: usize, min: u64, max: u64 },
}

enum Node {
    /// Consume one byte matching table `t`.
    Test(usize),
    /// Consume a literal byte sequence.
    Seq(Vec<u8>),
    /// One-char loop over table `t`; continuation is the node after the
    /// (skipped) body.
    Loop {
        t: usize,
        min: u64,
        max: u64,
        greedy: bool,
        possessive: bool,
        hint: bool,
    },
    /// General loop entry (`Insn::EnterLoop`).
    EnterLoop {
        id: u32,
        min: u64,
        max: u64,
        greedy: bool,
        exit: usize,
    },
    /// General loop back-edge (`Insn::LoopAgain`).
    LoopAgain {
        begin: usize,
    },
    /// Backreference to capture group `group`; `fold` is `Some(tbl)` for `icase`.
    BackRef {
        group: u32,
        fold: Option<usize>,
    },
    /// Capture-free fixed-length lookahead or lookbehind assertion.
    Lookaround {
        negate: bool,
        backward: bool,
        steps: Vec<LookStep>,
        total_len: usize,
        continuation: usize,
    },
    /// The consumed body of a preceding Loop or Lookaround; nothing may jump here.
    Skip,
    Jump(usize),
    Alt(usize),
    Begin(u32),
    End(u32),
    Reset(u32),
    Sol {
        multiline: bool,
        lt: usize,
    },
    Eol {
        multiline: bool,
        lt: usize,
    },
    Wb {
        invert: bool,
        w: usize,
    },
    Goal,
    JustFail,
}

struct Plan {
    nodes: Vec<Node>,
    tables: Vec<[u8; 256]>,
}

fn intern(tables: &mut Vec<[u8; 256]>, t: [u8; 256]) -> usize {
    if let Some(i) = tables.iter().position(|x| x == &t) {
        return i;
    }
    tables.push(t);
    tables.len() - 1
}

fn build_table(tables: &mut Vec<[u8; 256]>, f: impl Fn(u8) -> bool) -> usize {
    let mut t = [0u8; 256];
    for b in 0..=255u8 {
        t[b as usize] = f(b) as u8;
    }
    intern(tables, t)
}

fn raw_table_for(re: &CompiledRegex, insn: &Insn) -> Option<[u8; 256]> {
    let unicode = re.flags.unicode_mode();
    let mut t = [0u8; 256];
    let fill = |t: &mut [u8; 256], f: &dyn Fn(u8) -> bool| {
        for b in 0..=255u8 {
            t[b as usize] = f(b) as u8;
        }
    };
    match insn {
        &Insn::Char(c) => match u8::try_from(c) {
            Ok(cb) => t[cb as usize] = 1,
            Err(_) => {}
        },
        &Insn::CharICase(c) => match u8::try_from(c) {
            Ok(cb) => fill(&mut t, &|b| {
                b == cb || ASCIICharProperties::fold(b, unicode) == cb
            }),
            Err(_) => {}
        },
        Insn::CharSet(chars) => fill(&mut t, &|b| charset_contains(chars, b as u32)),
        &Insn::Bracket(idx) => {
            let bc = &re.brackets[idx];
            fill(&mut t, &|b| ASCIICharProperties::bracket(bc, b));
        }
        Insn::AsciiBracket(bitmap) => fill(&mut t, &|b| bitmap.contains(b)),
        &Insn::ByteSet2(set) => fill(&mut t, &|b| set.contains(b)),
        &Insn::ByteSet3(set) => fill(&mut t, &|b| set.contains(b)),
        &Insn::ByteSet4(set) => fill(&mut t, &|b| set.contains(b)),
        Insn::MatchAny => t.fill(1),
        Insn::MatchAnyExceptLineTerminator => {
            fill(&mut t, &|b| !ASCIICharProperties::is_line_terminator(b));
        }
        Insn::ByteSeq(seq) if seq.bytes().len() == 1 => {
            t[seq.bytes()[0] as usize] = 1;
        }
        _ => return None,
    }
    Some(t)
}

/// The 256-entry table for a single-character matcher insn, built by
/// evaluating the same predicates the interpreter's `scm` matchers use for
/// `AsciiInput` (Element = u8) on every byte value. `None` if the insn is not
/// a supported one-byte matcher.
fn table_for(re: &CompiledRegex, insn: &Insn, tables: &mut Vec<[u8; 256]>) -> Option<usize> {
    raw_table_for(re, insn).map(|t| intern(tables, t))
}

fn plan(re: &CompiledRegex) -> Option<Plan> {
    let insns = &re.insns;
    let n = insns.len();
    if n == 0 || n > MAX_INSNS || re.groups as usize > MAX_GROUPS || re.loops as usize > MAX_LOOPS {
        DECLINED_LIMITS.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let mut tables = Vec::new();
    let mut nodes = Vec::with_capacity(n);
    let unsupported = || {
        DECLINED_UNSUPPORTED.fetch_add(1, Ordering::Relaxed);
        None::<Plan>
    };
    let mut i = 0usize;
    while i < n {
        let insn = &insns[i];
        // Loops first: they consume their body insn.
        if let &Insn::Loop1CharBody {
            min_iters,
            max_iters,
            greedy,
            possessive,
        } = insn
        {
            if i + 2 >= n {
                return unsupported();
            }
            // Only bodies that consume EXACTLY one byte per iteration are
            // sound here: backtracking a one-char loop steps one byte.
            let Some(t) = table_for(re, &insns[i + 1], &mut tables) else {
                return unsupported();
            };
            if min_iters as u64 > i32::MAX as u64 {
                DECLINED_LIMITS.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            nodes.push(Node::Loop {
                t,
                min: min_iters as u64,
                max: max_iters as u64,
                greedy,
                possessive,
                hint: re.skip_hint_ip == Some(i as u32),
            });
            nodes.push(Node::Skip);
            i += 2;
            continue;
        }
        if let &Insn::Lookahead {
            negate,
            start_group,
            end_group,
            continuation,
        }
        | &Insn::Lookbehind {
            negate,
            start_group,
            end_group,
            continuation,
        } = insn
        {
            let backward = matches!(insn, Insn::Lookbehind { .. });
            let cont = continuation as usize;
            if start_group != end_group
                || cont <= i + 1
                || cont > n
                || !matches!(insns[cont - 1], Insn::Goal)
            {
                return unsupported();
            }
            let mut steps = Vec::new();
            let mut total_len = 0usize;
            let mut k = i + 1;
            while k < cont - 1 {
                let body_insn = &insns[k];
                if !backward {
                    if let &Insn::Loop1CharBody {
                        min_iters,
                        max_iters,
                        ..
                    } = body_insn
                    {
                        if k + 1 >= cont - 1 || min_iters as u64 > i32::MAX as u64 {
                            return unsupported();
                        }
                        let Some(loop_tbl) = raw_table_for(re, &insns[k + 1]) else {
                            return unsupported();
                        };
                        let follow = &insns[k + 2];
                        let disjoint = match follow {
                            Insn::Goal => true,
                            Insn::EndOfLine { multiline: false } => true,
                            Insn::EndOfLine { multiline: true } => (0..=255u8).all(|b| {
                                loop_tbl[b as usize] == 0
                                    || !ASCIICharProperties::is_line_terminator(b)
                            }),
                            Insn::ByteSeq(seq) if !seq.bytes().is_empty() => {
                                loop_tbl[seq.bytes()[0] as usize] == 0
                            }
                            other => raw_table_for(re, other)
                                .is_some_and(|nt| (0..256).all(|b| loop_tbl[b] == 0 || nt[b] == 0)),
                        };
                        if !disjoint {
                            return unsupported();
                        }
                        let t = intern(&mut tables, loop_tbl);
                        steps.push(LookStep::DisjointLoop {
                            t,
                            min: min_iters as u64,
                            max: max_iters as u64,
                        });
                        k += 2;
                        continue;
                    }
                }
                let inner = if backward {
                    match body_insn {
                        Insn::Back(b) => b.as_ref(),
                        Insn::StartOfLine { .. }
                        | Insn::EndOfLine { .. }
                        | Insn::WordBoundary { .. }
                        | Insn::WordBoundaryUnicodeICase { .. } => body_insn,
                        _ => return unsupported(),
                    }
                } else {
                    body_insn
                };
                if let Some(t) = table_for(re, inner, &mut tables) {
                    steps.push(LookStep::Test(t));
                    total_len = total_len.checked_add(1)?;
                } else if let Insn::ByteSeq(seq) = inner {
                    let bytes = seq.bytes().to_vec();
                    total_len = total_len.checked_add(bytes.len())?;
                    steps.push(LookStep::Seq(bytes));
                } else {
                    match inner {
                        &Insn::StartOfLine { multiline } => {
                            let lt =
                                build_table(&mut tables, ASCIICharProperties::is_line_terminator);
                            steps.push(LookStep::Sol { multiline, lt });
                        }
                        &Insn::EndOfLine { multiline } => {
                            let lt =
                                build_table(&mut tables, ASCIICharProperties::is_line_terminator);
                            steps.push(LookStep::Eol { multiline, lt });
                        }
                        &Insn::WordBoundary { invert } => {
                            let w = build_table(&mut tables, ASCIICharProperties::is_word_char);
                            steps.push(LookStep::Wb { invert, w });
                        }
                        &Insn::WordBoundaryUnicodeICase { invert } => {
                            let w = build_table(&mut tables, |b| {
                                ASCIICharProperties::is_word_char_unicode_icase(b)
                            });
                            steps.push(LookStep::Wb { invert, w });
                        }
                        _ => return unsupported(),
                    }
                }
                k += 1;
            }
            if total_len > i32::MAX as usize {
                DECLINED_LIMITS.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            nodes.push(Node::Lookaround {
                negate,
                backward,
                steps,
                total_len,
                continuation: cont,
            });
            for _ in (i + 1)..cont {
                nodes.push(Node::Skip);
            }
            i = cont;
            continue;
        }
        if let Some(t) = table_for(re, insn, &mut tables) {
            nodes.push(Node::Test(t));
            i += 1;
            continue;
        }
        match insn {
            Insn::Goal => nodes.push(Node::Goal),
            Insn::JustFail => nodes.push(Node::JustFail),
            &Insn::Jump { target } => nodes.push(Node::Jump(target as usize)),
            &Insn::Alt { secondary } => nodes.push(Node::Alt(secondary as usize)),
            &Insn::BeginCaptureGroup(g) => nodes.push(Node::Begin(g as u32)),
            &Insn::EndCaptureGroup(g) => nodes.push(Node::End(g as u32)),
            &Insn::ResetCaptureGroup(g) => nodes.push(Node::Reset(g as u32)),
            Insn::EnterLoop(fields) => {
                if i + 1 >= n || fields.loop_id as u32 >= re.loops {
                    return unsupported();
                }
                nodes.push(Node::EnterLoop {
                    id: fields.loop_id as u32,
                    min: fields.min_iters as u64,
                    max: if fields.max_iters == usize::MAX {
                        u64::MAX
                    } else {
                        fields.max_iters as u64
                    },
                    greedy: fields.greedy,
                    exit: fields.exit as usize,
                });
            }
            &Insn::LoopAgain { begin } => nodes.push(Node::LoopAgain {
                begin: begin as usize,
            }),
            &Insn::BackRef { group, icase } => {
                if group >= re.groups {
                    return unsupported();
                }
                let fold = icase.then(|| {
                    let unicode = re.flags.unicode_mode();
                    let mut t = [0u8; 256];
                    for b in 0..=255u8 {
                        t[b as usize] = ASCIICharProperties::fold(b, unicode);
                    }
                    intern(&mut tables, t)
                });
                nodes.push(Node::BackRef { group, fold });
            }
            &Insn::StartOfLine { multiline } => {
                let lt = build_table(&mut tables, ASCIICharProperties::is_line_terminator);
                nodes.push(Node::Sol { multiline, lt });
            }
            &Insn::EndOfLine { multiline } => {
                let lt = build_table(&mut tables, ASCIICharProperties::is_line_terminator);
                nodes.push(Node::Eol { multiline, lt });
            }
            &Insn::WordBoundary { invert } => {
                let w = build_table(&mut tables, ASCIICharProperties::is_word_char);
                nodes.push(Node::Wb { invert, w });
            }
            &Insn::WordBoundaryUnicodeICase { invert } => {
                let w = build_table(&mut tables, |b| {
                    ASCIICharProperties::is_word_char_unicode_icase(b)
                });
                nodes.push(Node::Wb { invert, w });
            }
            Insn::ByteSeq(v) => nodes.push(Node::Seq(v.bytes().to_vec())),
            // Everything else — BackRefMulti, complex Lookahead/Lookbehind —
            // stays interpreted.
            _ => return unsupported(),
        }
        i += 1;
    }
    // No branch may land on a consumed body or out of bounds.
    for node in &nodes {
        match node {
            &Node::Jump(t) | &Node::Alt(t) | &Node::EnterLoop { exit: t, .. } => {
                if t >= nodes.len() || matches!(nodes[t], Node::Skip) {
                    return unsupported();
                }
            }
            &Node::Lookaround { continuation: t, .. } => {
                if t >= nodes.len() || matches!(nodes[t], Node::Skip) {
                    return unsupported();
                }
            }
            &Node::LoopAgain { begin } => {
                if begin >= nodes.len() || !matches!(nodes[begin], Node::EnterLoop { .. }) {
                    return unsupported();
                }
            }
            _ => {}
        }
    }
    Some(Plan { nodes, tables })
}

#[derive(Clone, Copy)]
enum TableStops {
    None,
    One(u8),
    Two(u8, u8),
    General,
}

fn classify_table_stops(tbl: &[u8; 256]) -> TableStops {
    let mut stops = [0u8; 2];
    let mut count = 0usize;
    for (b, &v) in tbl.iter().enumerate() {
        if v == 0 {
            if count < 2 {
                stops[count] = b as u8;
            }
            count += 1;
            if count > 2 {
                return TableStops::General;
            }
        }
    }
    match count {
        0 => TableStops::None,
        1 => TableStops::One(stops[0]),
        2 => TableStops::Two(stops[0], stops[1]),
        _ => TableStops::General,
    }
}

fn classify_table_range(tbl: &[u8; 256]) -> Option<(u8, u8)> {
    let mut lo = None;
    let mut hi = 0u8;
    let mut ended = false;
    for (b, &v) in tbl.iter().enumerate() {
        if v != 0 {
            if ended {
                return None;
            }
            if lo.is_none() {
                lo = Some(b as u8);
            }
            hi = b as u8;
        } else if lo.is_some() {
            ended = true;
        }
    }
    let lo = lo?;
    (hi.wrapping_sub(lo) < 127).then_some((lo, hi))
}

fn classify_bitmap_range(bm: &crate::bytesearch::ByteBitmap) -> Option<(u8, u8)> {
    let mut lo = None;
    let mut hi = 0u8;
    let mut ended = false;
    for b in 0..=255u8 {
        if bm.contains(b) {
            if ended {
                return None;
            }
            if lo.is_none() {
                lo = Some(b);
            }
            hi = b;
        } else if lo.is_some() {
            ended = true;
        }
    }
    let lo = lo?;
    (hi.wrapping_sub(lo) < 127).then_some((lo, hi))
}

/// What a greedy one-character loop's continuation begins with, when that
/// is one byte test: a table, or the first byte of a literal.
#[derive(Clone, Copy)]
enum GreedyFollow {
    Table(usize),
    Byte(u8),
}

/// The test the continuation of the greedy loop at `ip` makes first, past
/// the capture ends that close on the way (they store a position and decide
/// nothing).
fn greedy_follow(nodes: &[Node], ip: usize) -> Option<GreedyFollow> {
    let mut k = ip + 2;
    while matches!(nodes.get(k), Some(Node::End(_))) {
        k += 1;
    }
    match nodes.get(k) {
        Some(&Node::Test(ft)) => Some(GreedyFollow::Table(ft)),
        Some(Node::Seq(bytes)) if !bytes.is_empty() => Some(GreedyFollow::Byte(bytes[0])),
        _ => None,
    }
}

fn lazy_follow_byte(nodes: &[Node], tables: &[[u8; 256]], ip: usize) -> Option<u8> {
    let mut k = ip + 2;
    while matches!(nodes.get(k), Some(Node::End(_))) {
        k += 1;
    }
    match nodes.get(k) {
        Some(Node::Seq(bytes)) if !bytes.is_empty() => Some(bytes[0]),
        Some(&Node::Test(ft)) => {
            let mut found = None;
            for (b, &v) in tables[ft].iter().enumerate() {
                if v != 0 {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(b as u8);
                }
            }
            found
        }
        _ => None,
    }
}

/// A second byte of the literal that follows a lazy one-character loop, for
/// the block scan to test together with the first: `(offset, byte)` within
/// the literal. `.*?word3` stopped at every `w` to push a choice, compare
/// five bytes and come back through the handler: a stop every word of the
/// text, where only the positions that also hold `3` four bytes on are
/// worth an attempt. The byte chosen is the one least likely to turn up by
/// chance in text: not a lower-case letter or a space where there is a
/// choice.
fn lazy_follow_pair(nodes: &[Node], ip: usize) -> Option<(u8, u8)> {
    fn rank(b: u8) -> u8 {
        match b {
            b' ' => 6,
            b'e' | b't' | b'a' | b'o' | b'i' | b'n' | b's' | b'r' => 5,
            b'a'..=b'z' => 4,
            b'A'..=b'Z' => 2,
            b'0'..=b'9' => 1,
            _ => 0,
        }
    }
    let mut k = ip + 2;
    while matches!(nodes.get(k), Some(Node::End(_))) {
        k += 1;
    }
    let Some(Node::Seq(bytes)) = nodes.get(k) else {
        return None;
    };
    let mut best: Option<(u8, u8)> = None;
    for (off, &b) in bytes.iter().enumerate().take(48).skip(1) {
        if best.is_none_or(|(_, cur)| rank(b) < rank(cur)) {
            best = Some((off as u8, b));
        }
    }
    best
}

/// The candidates of a lazy loop's block scan, in `xmm5`: the positions of
/// the sixteen bytes at `rax` that hold `lfb`, and with a `pair` only those
/// that also hold its byte `off` further on. The block itself is left in
/// `xmm4` for the stop tests; `xmm0` is scratch (`xmm1`..`xmm3` belong to
/// the scan entry).
fn emit_lazy_candidates(
    ops: &mut dynasmrt::x64::Assembler,
    lfb: DynamicLabel,
    pair: Option<(i32, DynamicLabel)>,
) {
    match pair {
        Some((off, lp)) => dynasm!(ops
            ; movdqu xmm5, [r12 + rax + off]
            ; pcmpeqb xmm5, [=>lp]
            ; movdqu xmm4, [r12 + rax]
            ; movdqa xmm0, xmm4
            ; pcmpeqb xmm0, [=>lfb]
            ; pand xmm5, xmm0
        ),
        None => dynasm!(ops
            ; movdqu xmm4, [r12 + rax]
            ; movdqa xmm5, xmm4
            ; pcmpeqb xmm5, [=>lfb]
        ),
    }
}

/// The end of a lazy loop's block scan: fewer than `need` bytes lie between
/// `rax` and the loop's limit `r8`, so no further block fits. They were
/// scanned a byte at a time, up to seventeen of them with a pair, each with
/// three branches: for `.*?end$` over a line that does not end in `end`,
/// more time than the blocks before them took. One more block is tested
/// instead, the last that fits (`r8 - need`), laid over bytes already
/// scanned, and the positions before `rax` are shifted out of its mask.
///
/// What a hit means is what it means in the blocks before: the follow byte
/// (`found`), or with stops a byte the loop cannot consume (`pop`, or `->bt`
/// without one). With no hit and no pair every byte up to `r8` is the
/// loop's, and `atlim` decides the byte at `r8` itself as the byte loop
/// does. With a pair, `r8` is the input's length and the block leaves the
/// last `off` positions untested, which is their answer: the literal is
/// longer than `off` bytes, so it does not fit at any of them, and whatever
/// the byte loop found there (the follow byte, a stop, the limit) ended in
/// the same failure, through a candidate that could not match.
///
/// Falls through to the byte loop when the limit is nearer the start of the
/// input than one block. Uses `rcx`, `rdx`, `r10`, `xmm0`, `xmm4`, `xmm5`.
#[allow(clippy::too_many_arguments)]
fn emit_lazy_last_block(
    ops: &mut dynasmrt::x64::Assembler,
    splats: &mut Vec<(u8, DynamicLabel)>,
    lfb: DynamicLabel,
    pair: Option<(i32, DynamicLabel)>,
    stops: TableStops,
    fb: u8,
    need: i32,
    found: DynamicLabel,
    atlim: DynamicLabel,
    pop: Option<DynamicLabel>,
) {
    let miss = ops.new_dynamic_label();
    let short = ops.new_dynamic_label();
    let fail = |ops: &mut dynasmrt::x64::Assembler| match pop {
        Some(p) => dynasm!(ops ; jmp =>p),
        None => dynasm!(ops ; jmp ->bt),
    };
    dynasm!(ops
        ; cmp r8, need
        ; jb =>short
        ; mov r10, rax
        ; mov rax, r8
        ; sub rax, need
    );
    emit_lazy_candidates(ops, lfb, pair);
    match stops {
        TableStops::None | TableStops::General => {}
        TableStops::One(s0) => {
            let ls0 = intern_splat(splats, ops, s0);
            dynasm!(ops
                ; pcmpeqb xmm4, [=>ls0]
                ; por xmm5, xmm4
            );
        }
        TableStops::Two(s0, s1) => {
            let ls0 = intern_splat(splats, ops, s0);
            let ls1 = intern_splat(splats, ops, s1);
            dynasm!(ops
                ; movdqa xmm0, xmm4
                ; pcmpeqb xmm0, [=>ls0]
                ; por xmm5, xmm0
                ; pcmpeqb xmm4, [=>ls1]
                ; por xmm5, xmm4
            );
        }
    }
    // rcx = how many of the block's positions lie before `r10`, the position
    // the scan had reached: at least one, and all sixteen when it had
    // reached the positions the block does not test.
    dynasm!(ops
        ; pmovmskb edx, xmm5
        ; mov rcx, r10
        ; sub rcx, rax
        ; cmp rcx, 16
        ; jae =>miss
        ; shr edx, cl
        ; test edx, edx
        ; jz =>miss
        ; bsf edx, edx
        ; lea rax, [r10 + rdx]
    );
    if matches!(stops, TableStops::None) {
        dynasm!(ops ; jmp =>found);
    } else {
        dynasm!(ops
            ; cmp BYTE [r12 + rax], fb as i8
            ; je =>found
        );
        fail(ops);
    }
    dynasm!(ops ; =>miss);
    if pair.is_some() {
        fail(ops);
    } else {
        dynasm!(ops
            ; mov rax, r8
            ; jmp =>atlim
        );
    }
    dynasm!(ops ; =>short);
}

/// Forward dataflow over `nodes`: `has_choice_before[ip]` is true iff some
/// backtrack choice point (`Alt`, non-possessive `Loop`, or `EnterLoop`) can
/// execute on a path reaching `ip`. When false, `Begin(g)` / `Reset(g)` need
/// not push a 32-byte `->rg` restore entry onto the backtrack stack because no
/// choice point exists below them to observe a restored capture slot.
fn compute_choice_before(nodes: &[Node]) -> Vec<bool> {
    let n = nodes.len();
    let mut seen_no = vec![false; n];
    let mut seen_yes = vec![false; n];
    let mut work: Vec<(usize, bool)> = Vec::with_capacity(n);
    if n > 0 {
        seen_no[0] = true;
        work.push((0, false));
    }
    while let Some((ip, has_choice)) = work.pop() {
        let mut push = |target: usize, ch: bool| {
            if target >= n {
                return;
            }
            let slot = if ch {
                &mut seen_yes[target]
            } else {
                &mut seen_no[target]
            };
            if !*slot {
                *slot = true;
                work.push((target, ch));
            }
        };
        match &nodes[ip] {
            Node::Goal | Node::JustFail | Node::Skip => {}
            &Node::Jump(t) => push(t, has_choice),
            &Node::Alt(sec) => {
                // Primary runs with the Alt choice on the stack; secondary runs
                // after popping that Alt choice.
                push(ip + 1, true);
                push(sec, has_choice);
            }
            &Node::Loop {
                greedy, possessive, ..
            } => {
                let pushes_choice = !greedy || !possessive;
                push(ip + 2, has_choice || pushes_choice);
            }
            &Node::EnterLoop { exit, .. } => {
                push(ip + 1, true);
                push(exit, true);
            }
            &Node::LoopAgain { begin } => {
                push(begin, true);
            }
            Node::Lookaround { continuation, .. } => {
                push(*continuation, has_choice);
            }
            _ => {
                push(ip + 1, has_choice);
            }
        }
    }
    seen_yes
}

fn intern_splat(splats: &mut Vec<(u8, DynamicLabel)>, ops: &mut dynasmrt::x64::Assembler, b: u8) -> DynamicLabel {
    if let Some(&(_, lbl)) = splats.iter().find(|&&(x, _)| x == b) {
        return lbl;
    }
    let lbl = ops.new_dynamic_label();
    splats.push((b, lbl));
    lbl
}

// ---------------------------------------------------------------------------
// Code emission.
// ---------------------------------------------------------------------------

/// Backtrack entries are 4 u64s: [handler address, a, b, c].
/// On entry to a handler, r14 points one entry PAST the live entry, so its
/// fields are at [r14-32..r14). Register roles for the whole program:
///   r12 = input base   r13 = input length   rbx = position (byte offset)
///   rbp = capture-slot base (2 u64s per group; u64::MAX = unset)
///   rsi = backtrack stack base   r14 = stack top   r15 = last valid entry
///   rdi = ctx pointer (for the skip-hint store)
fn compile(re: &CompiledRegex) -> Option<JitCode> {
    let mut plan = plan(re)?;
    let ngroups = re.groups as usize;
    let resets_groups = groupinit_enabled() && ngroups <= MAX_PROLOGUE_RESET_GROUPS;
    let nloops = re.loops as usize;
    let resets_loops = nloops <= MAX_PROLOGUE_RESET_GROUPS;

    #[derive(Clone, Copy)]
    enum ScanPred {
        None,
        Arbitrary,
        Byte1(u8),
        Byte2(u8, u8),
        Byte3(u8, u8, u8),
        Seq { first: u8, last: u8, last_off: i32 },
        SeqICase {
            first_lo: u8,
            last_lo: u8,
            last_off: i32,
            first_alpha: bool,
            last_alpha: bool,
        },
        Range { lo: u8, hi: u8 },
        Table(usize),
    }

    /// Inspect leading fixed-byte / ASCII-icase-pair nodes of `plan` to extract
    /// a `>= 2`-byte case-insensitive literal prefix for SSE2 first+last scanning
    /// (e.g. `/hello\s+world/gi` -> `'h'|'H'` at 0 and `'o'|'O'` at 4).
    fn extract_icase_prefix(plan: &Plan) -> Option<(u8, bool, u8, bool, i32)> {
        let mut first: Option<(u8, bool)> = None;
        let mut last: Option<(u8, bool)> = None;
        let mut total = 0usize;
        for node in &plan.nodes {
            match node {
                Node::Begin(_) | Node::End(_) | Node::Reset(_) => continue,
                Node::Seq(bs) => {
                    for &b in bs {
                        if total >= 16 {
                            break;
                        }
                        let item = (b, false);
                        if first.is_none() {
                            first = Some(item);
                        }
                        last = Some(item);
                        total += 1;
                    }
                }
                &Node::Test(t) => {
                    if total >= 16 {
                        break;
                    }
                    let tbl = &plan.tables[t];
                    let mut cnt = 0usize;
                    let mut b0 = 0u8;
                    let mut b1 = 0u8;
                    for (idx, &v) in tbl.iter().enumerate() {
                        if v != 0 {
                            if cnt == 0 {
                                b0 = idx as u8;
                            } else if cnt == 1 {
                                b1 = idx as u8;
                            }
                            cnt += 1;
                            if cnt > 2 {
                                break;
                            }
                        }
                    }
                    let item = if cnt == 1 {
                        (b0, false)
                    } else if cnt == 2 && b0.is_ascii_alphabetic() && (b0 ^ 0x20) == b1 {
                        (b0 | 0x20, true)
                    } else {
                        break;
                    };
                    if first.is_none() {
                        first = Some(item);
                    }
                    last = Some(item);
                    total += 1;
                }
                _ => break,
            }
        }
        if total >= 2 {
            let (f, fa) = first?;
            let (l, la) = last?;
            Some((f, fa, l, la, (total - 1) as i32))
        } else {
            None
        }
    }

    let scan_pred = if resets_groups && resets_loops {
        match &re.start_pred {
            StartPredicate::Arbitrary => ScanPred::Arbitrary,
            &StartPredicate::ByteSet1([b0]) => {
                if let Some((first_lo, first_alpha, last_lo, last_alpha, last_off)) =
                    extract_icase_prefix(&plan)
                {
                    if first_alpha || last_alpha {
                        ScanPred::SeqICase {
                            first_lo,
                            last_lo,
                            last_off,
                            first_alpha,
                            last_alpha,
                        }
                    } else {
                        ScanPred::Seq {
                            first: first_lo,
                            last: last_lo,
                            last_off,
                        }
                    }
                } else {
                    ScanPred::Byte1(b0)
                }
            }
            &StartPredicate::ByteSet2([b0, b1]) => {
                if let Some((first_lo, first_alpha, last_lo, last_alpha, last_off)) =
                    extract_icase_prefix(&plan)
                {
                    ScanPred::SeqICase {
                        first_lo,
                        last_lo,
                        last_off,
                        first_alpha,
                        last_alpha,
                    }
                } else {
                    ScanPred::Byte2(b0, b1)
                }
            }
            &StartPredicate::ByteSet3([b0, b1, b2]) => ScanPred::Byte3(b0, b1, b2),
            StartPredicate::ByteSeq(finder) => {
                let needle = finder.needle();
                if needle.len() >= 2 && needle.len() <= 1024 {
                    ScanPred::Seq {
                        first: needle[0],
                        last: needle[needle.len() - 1],
                        last_off: (needle.len() - 1) as i32,
                    }
                } else {
                    ScanPred::None
                }
            }
            StartPredicate::ByteBracket(bm) => {
                if let Some((lo, hi)) = classify_bitmap_range(bm) {
                    ScanPred::Range { lo, hi }
                } else {
                    let t = build_table(&mut plan.tables, |b| bm.contains(b));
                    ScanPred::Table(t)
                }
            }
            StartPredicate::StartAnchored => ScanPred::None,
            #[cfg(not(feature = "compact-utf16"))]
            StartPredicate::MultiLiteral(_) | StartPredicate::StartAnchoredMultiLit(_) => {
                ScanPred::None
            }
        }
    } else {
        ScanPred::None
    };

    let has_choice_before = compute_choice_before(&plan.nodes);
    let mut ops = dynasmrt::x64::Assembler::new().ok()?;
    let mut splats: Vec<(u8, DynamicLabel)> = Vec::new();
    let nodes = &plan.nodes;
    let labels: Vec<DynamicLabel> = nodes.iter().map(|_| ops.new_dynamic_label()).collect();
    let run_loop_labels: Vec<Option<DynamicLabel>> = nodes
        .iter()
        .map(|node| {
            matches!(node, Node::EnterLoop { .. }).then(|| ops.new_dynamic_label())
        })
        .collect();
    let tbl_labels: Vec<DynamicLabel> = plan
        .tables
        .iter()
        .map(|_| ops.new_dynamic_label())
        .collect();
    // Trailer handlers emitted after the main stream:
    // (handler label, continuation/secondary label, kind).
    #[derive(Clone, Copy)]
    enum Handler {
        Alt(DynamicLabel, DynamicLabel),
        Greedy(DynamicLabel, DynamicLabel),
        /// A greedy one-character loop whose continuation begins with one
        /// byte test: handler, continuation, the test.
        GreedyFollow(DynamicLabel, DynamicLabel, GreedyFollow),
        /// A lazy one-character loop's entry: handler, continuation, and
        /// the body's byte table.
        Lazy(DynamicLabel, DynamicLabel, usize),
        /// A lazy one-character loop fast-forwarding directly to follow byte `fb`.
        LazySkip(DynamicLabel, DynamicLabel, usize, u8, TableStops, Option<(u8, u8)>),
        /// A non-greedy general loop's entry: handler, loop body label, loop byte offset.
        EnterNonGreedy(DynamicLabel, DynamicLabel, i32),
    }
    let mut handlers: Vec<Handler> = Vec::new();

    dynasm!(ops
        ; .arch x64
        ; push rbx
        ; push rbp
        ; push rsi
        ; push rdi
        ; push r12
        ; push r13
        ; push r14
        ; push r15
        ; mov rdi, rcx
        ; mov r12, [rdi + 0x00]
        ; mov r13, [rdi + 0x08]
        ; mov rbx, [rdi + 0x10]
        ; mov rbp, [rdi + 0x18]
        ; mov rsi, [rdi + 0x20]
        ; mov r14, rsi
        ; mov r15, [rdi + 0x28]
        ; ->attempt_reset:
    );

    // PATCH (`ZIPP_NO_RX_GROUPINIT=1` reverts): the per-attempt capture-slot
    // reset, emitted here instead of run in Rust before every entry. The
    // group count is a compile-time constant, so this is an unrolled run of
    // 16-byte stores at the ONE true entry point — which is also the target
    // the -2 backtrack-overflow retry and scan_entry loop re-enter through.
    // xmm0 is volatile under win64 and scan_entry preserves xmm1..xmm3 across
    // attempts (never clobbered here).
    if resets_groups && ngroups > 0 {
        dynasm!(ops ; pcmpeqd xmm0, xmm0);
        for g in 0..ngroups {
            let off = (g as i32) * 16;
            dynasm!(ops ; movdqu [rbp + off], xmm0);
        }
    }
    if resets_loops && nloops > 0 {
        dynasm!(ops
            ; mov r10, [rdi + 0x38]
            ; pxor xmm0, xmm0
        );
        for l in 0..nloops {
            let off = (l as i32) * 16;
            dynasm!(ops ; movdqu [r10 + off], xmm0);
        }
    }

    // Push a 32-byte backtrack entry whose handler is `h`; fields b/c are
    // stored by the caller-provided closure to keep register choices local.
    macro_rules! push_entry_header {
        (->rg) => {
            dynasm!(ops
                ; cmp r14, r15
                ; ja ->overflow
                ; lea rax, [->rg]
                ; mov [r14], rax
            )
        };
        ($h:expr) => {
            dynasm!(ops
                ; cmp r14, r15
                ; ja ->overflow
                ; lea rax, [=>$h]
                ; mov [r14], rax
            )
        };
    }

    for (ip, node) in nodes.iter().enumerate() {
        dynasm!(ops ; =>labels[ip]);
        match node {
            Node::Skip => {}
            Node::Test(t) => {
                dynasm!(ops
                    ; cmp rbx, r13
                    ; jae ->bt
                    ; movzx eax, BYTE [r12 + rbx]
                    ; lea rcx, [=>tbl_labels[*t]]
                    ; cmp BYTE [rcx + rax], 0
                    ; je ->bt
                    ; add rbx, 1
                );
            }
            Node::Seq(bytes) => {
                let len = bytes.len() as i32;
                dynasm!(ops
                    ; mov rax, rbx
                    ; add rax, len
                    ; cmp rax, r13
                    ; ja ->bt
                );
                let mut off = 0usize;
                while off < bytes.len() {
                    let rem = bytes.len() - off;
                    let disp = off as i32;
                    if rem >= 8 {
                        let chunk = i64::from_le_bytes(bytes[off..off + 8].try_into().unwrap());
                        dynasm!(ops
                            ; mov rcx, QWORD chunk
                            ; mov rdx, [r12 + rbx + disp]
                            ; cmp rdx, rcx
                            ; jne ->bt
                        );
                        off += 8;
                    } else if rem >= 4 {
                        let chunk = i32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
                        dynasm!(ops
                            ; cmp DWORD [r12 + rbx + disp], chunk
                            ; jne ->bt
                        );
                        off += 4;
                    } else if rem >= 2 {
                        let chunk = i16::from_le_bytes(bytes[off..off + 2].try_into().unwrap());
                        dynasm!(ops
                            ; cmp WORD [r12 + rbx + disp], chunk
                            ; jne ->bt
                        );
                        off += 2;
                    } else {
                        dynasm!(ops
                            ; cmp BYTE [r12 + rbx + disp], bytes[off] as i8
                            ; jne ->bt
                        );
                        off += 1;
                    }
                }
                dynasm!(ops ; mov rbx, rax);
            }
            &Node::Loop {
                t,
                min,
                max,
                greedy,
                possessive,
                hint,
            } => {
                // Scan forward while the byte matches, bounded by
                // min(len, pos + max), or by min(len, pos + min) for a lazy
                // loop, which takes further iterations only when the
                // matcher backtracks into it. rax = cursor; after the scan,
                // rdx = min_pos, rax = max_pos (mirrors run_scm_loop).
                let scan = if greedy { max } else { min };
                dynasm!(ops
                    ; lea r9, [=>tbl_labels[t]]
                    ; mov rax, rbx
                );
                if scan >= i32::MAX as u64 {
                    dynasm!(ops ; mov rcx, r13);
                } else {
                    dynasm!(ops
                        ; mov rcx, rbx
                        ; add rcx, scan as i32
                        ; cmp rcx, r13
                        ; jbe >limok
                        ; mov rcx, r13
                        ; limok:
                    );
                }
                if greedy && scan >= 16 {
                    match classify_table_stops(&plan.tables[t]) {
                        TableStops::None => {
                            dynasm!(ops ; mov rax, rcx ; jmp >scandone);
                        }
                        TableStops::One(s0) => {
                            let l0 = intern_splat(&mut splats, &mut ops, s0);
                            dynasm!(ops
                                ; gsimd1:
                                ; mov rdx, rcx
                                ; sub rdx, rax
                                ; cmp rdx, 16
                                ; jb >scan
                                ; movdqu xmm4, [r12 + rax]
                                ; pcmpeqb xmm4, [=>l0]
                                ; pmovmskb edx, xmm4
                                ; test edx, edx
                                ; jnz >ghit1
                                ; add rax, 16
                                ; jmp <gsimd1
                                ; ghit1:
                                ; bsf edx, edx
                                ; add rax, rdx
                                ; jmp >scandone
                            );
                        }
                        TableStops::Two(s0, s1) => {
                            let l0 = intern_splat(&mut splats, &mut ops, s0);
                            let l1 = intern_splat(&mut splats, &mut ops, s1);
                            dynasm!(ops
                                ; gsimd2:
                                ; mov rdx, rcx
                                ; sub rdx, rax
                                ; cmp rdx, 16
                                ; jb >scan
                                ; movdqu xmm4, [r12 + rax]
                                ; movdqa xmm5, xmm4
                                ; pcmpeqb xmm4, [=>l0]
                                ; pcmpeqb xmm5, [=>l1]
                                ; por xmm4, xmm5
                                ; pmovmskb edx, xmm4
                                ; test edx, edx
                                ; jnz >ghit2
                                ; add rax, 16
                                ; jmp <gsimd2
                                ; ghit2:
                                ; bsf edx, edx
                                ; add rax, rdx
                                ; jmp >scandone
                            );
                        }
                        TableStops::General => {
                            if let Some((lo, hi)) = classify_table_range(&plan.tables[t]) {
                                let lb = intern_splat(&mut splats, &mut ops, lo.wrapping_add(0x80));
                                let lt = intern_splat(
                                    &mut splats,
                                    &mut ops,
                                    (hi - lo + 1).wrapping_add(0x80),
                                );
                                dynasm!(ops
                                    ; gsimdr:
                                    ; mov rdx, rcx
                                    ; sub rdx, rax
                                    ; cmp rdx, 16
                                    ; jb >scan
                                    ; movdqu xmm4, [r12 + rax]
                                    ; psubb xmm4, [=>lb]
                                    ; movdqa xmm5, [=>lt]
                                    ; pcmpgtb xmm5, xmm4
                                    ; pmovmskb edx, xmm5
                                    ; xor edx, 0xFFFF
                                    ; test edx, edx
                                    ; jnz >ghitr
                                    ; add rax, 16
                                    ; jmp <gsimdr
                                    ; ghitr:
                                    ; bsf edx, edx
                                    ; add rax, rdx
                                    ; jmp >scandone
                                );
                            }
                        }
                    }
                }
                dynasm!(ops
                    ; scan:
                    ; cmp rax, rcx
                    ; jae >scandone
                    ; movzx edx, BYTE [r12 + rax]
                    ; cmp BYTE [r9 + rdx], 0
                    ; je >scandone
                    ; add rax, 1
                    ; jmp <scan
                    ; scandone:
                );
                if min > 0 {
                    dynasm!(ops
                        ; mov rdx, rbx
                        ; add rdx, min as i32
                        ; cmp rax, rdx
                        ; jb ->bt
                    );
                } else {
                    dynasm!(ops ; mov rdx, rbx);
                }
                if !greedy {
                    // Lazy (mirrors run_scm_loop): rax == rdx == min_pos.
                    // r8 = the last position an iteration may end at,
                    // min(len, start + max).
                    if max >= i32::MAX as u64 {
                        dynasm!(ops ; mov r8, r13);
                    } else {
                        dynasm!(ops
                            ; mov r8, rbx
                            ; add r8, max as i32
                            ; cmp r8, r13
                            ; jbe >lazylim
                            ; mov r8, r13
                            ; lazylim:
                        );
                    }
                    if let Some(fb) = lazy_follow_byte(nodes, &plan.tables, ip) {
                        let stops = classify_table_stops(&plan.tables[t]);
                        let lfb = intern_splat(&mut splats, &mut ops, fb);
                        // The second byte is read `off` past each block, so
                        // only where the loop may run to the end of the
                        // input (`r8` is then its length).
                        let pair = if max >= i32::MAX as u64 { lazy_follow_pair(nodes, ip) } else { None };
                        let pair_lbl = pair.map(|(off, b)| (off as i32, intern_splat(&mut splats, &mut ops, b)));
                        let need = 16 + pair.map_or(0, |(off, _)| off as i32);
                        dynasm!(ops ; mov rax, rdx);
                        match stops {
                            TableStops::None => {
                                dynasm!(ops
                                    ; lsimd0:
                                    ; mov rcx, r8
                                    ; sub rcx, rax
                                    ; cmp rcx, need
                                    ; jb >ltail
                                );
                                emit_lazy_candidates(&mut ops, lfb, pair_lbl);
                                dynasm!(ops
                                    ; pmovmskb ecx, xmm5
                                    ; test ecx, ecx
                                    ; jnz >lhit0
                                    ; add rax, 16
                                    ; jmp <lsimd0
                                    ; lhit0:
                                    ; bsf ecx, ecx
                                    ; add rax, rcx
                                    ; jmp >found_fb
                                );
                            }
                            TableStops::One(s0) => {
                                let ls0 = intern_splat(&mut splats, &mut ops, s0);
                                dynasm!(ops
                                    ; lsimd1:
                                    ; mov rcx, r8
                                    ; sub rcx, rax
                                    ; cmp rcx, need
                                    ; jb >ltail
                                );
                                emit_lazy_candidates(&mut ops, lfb, pair_lbl);
                                dynasm!(ops
                                    ; pcmpeqb xmm4, [=>ls0]
                                    ; por xmm5, xmm4
                                    ; pmovmskb ecx, xmm5
                                    ; test ecx, ecx
                                    ; jnz >lhit1
                                    ; add rax, 16
                                    ; jmp <lsimd1
                                    ; lhit1:
                                    ; bsf ecx, ecx
                                    ; add rax, rcx
                                    ; cmp BYTE [r12 + rax], fb as i8
                                    ; je >found_fb
                                    ; jmp ->bt
                                );
                            }
                            TableStops::Two(s0, s1) => {
                                let ls0 = intern_splat(&mut splats, &mut ops, s0);
                                let ls1 = intern_splat(&mut splats, &mut ops, s1);
                                dynasm!(ops
                                    ; lsimd2:
                                    ; mov rcx, r8
                                    ; sub rcx, rax
                                    ; cmp rcx, need
                                    ; jb >ltail
                                );
                                emit_lazy_candidates(&mut ops, lfb, pair_lbl);
                                dynasm!(ops
                                    ; movdqa xmm0, xmm4
                                    ; pcmpeqb xmm0, [=>ls0]
                                    ; por xmm5, xmm0
                                    ; pcmpeqb xmm4, [=>ls1]
                                    ; por xmm5, xmm4
                                    ; pmovmskb ecx, xmm5
                                    ; test ecx, ecx
                                    ; jnz >lhit2
                                    ; add rax, 16
                                    ; jmp <lsimd2
                                    ; lhit2:
                                    ; bsf ecx, ecx
                                    ; add rax, rcx
                                    ; cmp BYTE [r12 + rax], fb as i8
                                    ; je >found_fb
                                    ; jmp ->bt
                                );
                            }
                            TableStops::General => {}
                        }
                        let found = ops.new_dynamic_label();
                        let atlim = ops.new_dynamic_label();
                        dynasm!(ops ; ltail:);
                        if !matches!(stops, TableStops::General) && last_block_enabled() {
                            emit_lazy_last_block(
                                &mut ops,
                                &mut splats,
                                lfb,
                                pair_lbl,
                                stops,
                                fb,
                                need,
                                found,
                                atlim,
                                None,
                            );
                        }
                        dynasm!(ops
                            ; lbytes:
                            ; cmp rax, r8
                            ; jae =>atlim
                            ; movzx ecx, BYTE [r12 + rax]
                            ; cmp cl, fb as i8
                            ; je >found_fb
                            ; cmp BYTE [r9 + rcx], 0
                            ; je ->bt
                            ; add rax, 1
                            ; jmp <lbytes
                            ; =>atlim
                            ; cmp rax, r13
                            ; jae ->bt
                            ; cmp BYTE [r12 + rax], fb as i8
                            ; jne ->bt
                            ; =>found
                            ; found_fb:
                        );
                        if plan.tables[t][fb as usize] != 0 {
                            let h = ops.new_dynamic_label();
                            handlers.push(Handler::LazySkip(h, labels[ip + 2], t, fb, stops, pair));
                            dynasm!(ops
                                ; cmp rax, r8
                                ; jae >nolazy
                                ; cmp r14, r15
                                ; ja ->overflow
                                ; lea rcx, [=>h]
                                ; mov [r14], rcx
                                ; mov [r14 + 8], rax
                                ; mov [r14 + 16], r8
                                ; add r14, 32
                                ; nolazy:
                            );
                        }
                        dynasm!(ops ; mov rbx, rax);
                    } else {
                        let h = ops.new_dynamic_label();
                        handlers.push(Handler::Lazy(h, labels[ip + 2], t));
                        dynasm!(ops
                            ; cmp rdx, r8
                            ; jae >nolazy
                            ; movzx ecx, BYTE [r12 + rdx]
                            ; cmp BYTE [r9 + rcx], 0
                            ; je >nolazy
                            ; cmp r14, r15
                            ; ja ->overflow
                            ; lea rcx, [=>h]
                            ; mov [r14], rcx
                            ; mov [r14 + 8], rdx
                            ; mov [r14 + 16], r8
                            ; add r14, 32
                            ; nolazy:
                            ; mov rbx, rdx
                        );
                    }
                } else if possessive {
                    // Provably-dead backtrack entry elided (possessify.rs);
                    // record the run end for the failed-attempt skip.
                    if hint {
                        dynasm!(ops ; mov [rdi + 0x30], rax);
                    }
                    dynasm!(ops ; mov rbx, rax);
                } else {
                    // rax/rdx are live (max_pos/min_pos): push via r8.
                    let h = ops.new_dynamic_label();
                    handlers.push(match greedy_follow(nodes, ip) {
                        Some(f) if greedy_retreat_enabled() => Handler::GreedyFollow(h, labels[ip + 2], f),
                        _ => Handler::Greedy(h, labels[ip + 2]),
                    });
                    dynasm!(ops
                        ; cmp rdx, rax
                        ; je >nopush
                        ; cmp r14, r15
                        ; ja ->overflow
                        ; lea r8, [=>h]
                        ; mov [r14], r8
                        ; mov [r14 + 8], rdx
                        ; mov [r14 + 16], rax
                        ; add r14, 32
                        ; nopush:
                    );
                    dynasm!(ops ; mov rbx, rax);
                }
            }
            &Node::Jump(t) => {
                dynasm!(ops ; jmp =>labels[t]);
            }
            &Node::Alt(sec) => {
                // Fast-fail primary first-byte peek: when the primary branch
                // (past any leading Begin captures) starts with an immediate
                // Test, Seq, or min>=1 Loop, reject non-matching bytes directly
                // to `sec` without pushing a 32-byte backtrack entry or taking
                // an indirect branch through `->bt`.
                let mut peek_ip = ip + 1;
                while peek_ip < nodes.len() && matches!(nodes[peek_ip], Node::Begin(_)) {
                    peek_ip += 1;
                }
                match nodes.get(peek_ip) {
                    Some(&Node::Test(t)) => {
                        dynasm!(ops
                            ; cmp rbx, r13
                            ; jae =>labels[sec]
                            ; movzx eax, BYTE [r12 + rbx]
                            ; lea rcx, [=>tbl_labels[t]]
                            ; cmp BYTE [rcx + rax], 0
                            ; je =>labels[sec]
                        );
                    }
                    Some(&Node::Loop { t, min, .. }) if min >= 1 => {
                        dynasm!(ops
                            ; cmp rbx, r13
                            ; jae =>labels[sec]
                            ; movzx eax, BYTE [r12 + rbx]
                            ; lea rcx, [=>tbl_labels[t]]
                            ; cmp BYTE [rcx + rax], 0
                            ; je =>labels[sec]
                        );
                    }
                    Some(Node::Seq(bytes)) if !bytes.is_empty() => {
                        if bytes.len() == 1 {
                            dynasm!(ops
                                ; cmp rbx, r13
                                ; jae =>labels[sec]
                                ; cmp BYTE [r12 + rbx], bytes[0] as i8
                                ; jne =>labels[sec]
                            );
                        } else {
                            let len = bytes.len() as i32;
                            let first2 = i16::from_le_bytes([bytes[0], bytes[1]]);
                            dynasm!(ops
                                ; mov rax, rbx
                                ; add rax, len
                                ; cmp rax, r13
                                ; ja =>labels[sec]
                                ; cmp WORD [r12 + rbx], first2
                                ; jne =>labels[sec]
                            );
                        }
                    }
                    _ => {}
                }
                let h = ops.new_dynamic_label();
                handlers.push(Handler::Alt(h, labels[sec]));
                push_entry_header!(h);
                dynasm!(ops
                    ; mov [r14 + 8], rbx
                    ; add r14, 32
                );
            }
            &Node::Begin(g) => {
                let off = (g as i32) * 16;
                if has_choice_before[ip] {
                    push_entry_header!(->rg);
                    dynasm!(ops
                        ; mov QWORD [r14 + 8], off
                        ; mov rax, [rbp + off]
                        ; mov [r14 + 16], rax
                        ; mov rcx, [rbp + off + 8]
                        ; mov [r14 + 24], rcx
                        ; add r14, 32
                        ; mov [rbp + off], rbx
                    );
                } else {
                    dynasm!(ops ; mov [rbp + off], rbx);
                }
            }
            &Node::End(g) => {
                let off = (g as i32) * 16;
                dynasm!(ops ; mov [rbp + off + 8], rbx);
            }
            &Node::Reset(g) => {
                let off = (g as i32) * 16;
                if has_choice_before[ip] {
                    push_entry_header!(->rg);
                    dynasm!(ops
                        ; mov QWORD [r14 + 8], off
                        ; mov rax, [rbp + off]
                        ; mov [r14 + 16], rax
                        ; mov rcx, [rbp + off + 8]
                        ; mov [r14 + 24], rcx
                        ; add r14, 32
                        ; mov QWORD [rbp + off], -1
                        ; mov QWORD [rbp + off + 8], -1
                    );
                } else {
                    dynasm!(ops
                        ; mov QWORD [rbp + off], -1
                        ; mov QWORD [rbp + off + 8], -1
                    );
                }
            }
            &Node::Sol { multiline, lt } => {
                dynasm!(ops
                    ; test rbx, rbx
                    ; je >ok
                );
                if multiline {
                    dynasm!(ops
                        ; movzx eax, BYTE [r12 + rbx - 1]
                        ; lea rcx, [=>tbl_labels[lt]]
                        ; cmp BYTE [rcx + rax], 0
                        ; je ->bt
                    );
                } else {
                    dynasm!(ops ; jmp ->bt);
                }
                dynasm!(ops ; ok:);
            }
            &Node::Eol { multiline, lt } => {
                dynasm!(ops
                    ; cmp rbx, r13
                    ; jae >ok
                );
                if multiline {
                    dynasm!(ops
                        ; movzx eax, BYTE [r12 + rbx]
                        ; lea rcx, [=>tbl_labels[lt]]
                        ; cmp BYTE [rcx + rax], 0
                        ; je ->bt
                    );
                } else {
                    dynasm!(ops ; jmp ->bt);
                }
                dynasm!(ops ; ok:);
            }
            &Node::Wb { invert, w } => {
                dynasm!(ops
                    ; lea rcx, [=>tbl_labels[w]]
                    ; xor eax, eax
                    ; test rbx, rbx
                    ; je >noleft
                    ; movzx edx, BYTE [r12 + rbx - 1]
                    ; movzx eax, BYTE [rcx + rdx]
                    ; noleft:
                    ; xor edx, edx
                    ; cmp rbx, r13
                    ; jae >noright
                    ; movzx r8d, BYTE [r12 + rbx]
                    ; movzx edx, BYTE [rcx + r8]
                    ; noright:
                    ; cmp eax, edx
                );
                if invert {
                    // Boundary present (prev != curr) fails when inverted.
                    dynasm!(ops ; jne ->bt);
                } else {
                    dynasm!(ops ; je ->bt);
                }
            }
            Node::Goal => {
                dynasm!(ops
                    ; mov rax, rbx
                    ; jmp ->fin
                );
            }
            Node::JustFail => {
                dynasm!(ops ; jmp ->bt);
            }
            &Node::EnterLoop {
                id,
                min,
                max,
                greedy,
                exit,
            } => {
                let off = (id as i32) * 16;
                let rl_lbl = run_loop_labels[ip].unwrap();
                // EnterLoop: save old LoopData BEFORE resetting iters to 0.
                dynasm!(ops
                    ; mov r10, [rdi + 0x38]
                    ; mov rax, [r10 + off]
                    ; mov rcx, [r10 + off + 8]
                    ; cmp r14, r15
                    ; ja ->overflow
                    ; lea rdx, [->rl]
                    ; mov [r14], rdx
                    ; mov QWORD [r14 + 8], off
                    ; mov [r14 + 16], rax
                    ; mov [r14 + 24], rcx
                    ; add r14, 32
                    ; mov QWORD [r10 + off], 0
                    ; =>rl_lbl
                    ; mov r10, [rdi + 0x38]
                    ; mov rax, [r10 + off]
                    ; mov rcx, [r10 + off + 8]
                    // Empty-match rejection: if entry == pos && iters > min { bt }
                    ; cmp rcx, rbx
                    ; jne >not_empty
                );
                if min <= i32::MAX as u64 {
                    dynasm!(ops ; cmp rax, min as i32 ; ja ->bt);
                } else {
                    dynasm!(ops ; mov rdx, QWORD min as i64 ; cmp rax, rdx ; ja ->bt);
                }
                dynasm!(ops ; not_empty:);
                // Check do_taken = iters < max.
                if max != u64::MAX {
                    if max <= i32::MAX as u64 {
                        dynasm!(ops ; cmp rax, max as i32 ; jb >can_take);
                    } else {
                        dynasm!(ops ; mov rdx, QWORD max as i64 ; cmp rax, rdx ; jb >can_take);
                    }
                    // do_taken == false: viable iff iters >= min.
                    if min > 0 {
                        if min <= i32::MAX as u64 {
                            dynasm!(ops ; cmp rax, min as i32 ; jb ->bt);
                        } else {
                            dynasm!(ops ; mov rdx, QWORD min as i64 ; cmp rax, rdx ; jb ->bt);
                        }
                    }
                    dynasm!(ops
                        ; jmp =>labels[exit]
                        ; can_take:
                    );
                }
                // Now do_taken == true. Check do_not_taken = iters >= min.
                if min > 0 {
                    if min <= i32::MAX as u64 {
                        dynasm!(ops ; cmp rax, min as i32 ; jb >only_taken);
                    } else {
                        dynasm!(ops ; mov rdx, QWORD min as i64 ; cmp rax, rdx ; jb >only_taken);
                    }
                }
                // Both arms viable.
                if greedy {
                    let h = ops.new_dynamic_label();
                    handlers.push(Handler::Alt(h, labels[exit]));
                    dynasm!(ops
                        ; cmp r14, r15
                        ; ja ->overflow
                        ; lea rdx, [=>h]
                        ; mov [r14], rdx
                        ; mov [r14 + 8], rbx
                        ; add r14, 32
                    );
                } else {
                    let h = ops.new_dynamic_label();
                    handlers.push(Handler::EnterNonGreedy(h, labels[ip + 1], off));
                    dynasm!(ops
                        ; cmp r14, r15
                        ; ja ->overflow
                        ; lea rdx, [=>h]
                        ; mov [r14], rdx
                        ; mov [r14 + 8], rcx
                        ; mov [r14 + 16], rax
                        ; mov [r14 + 24], rbx
                        ; add r14, 32
                        ; mov [r10 + off + 8], rbx
                        ; jmp =>labels[exit]
                    );
                }
                if greedy || min > 0 {
                    // prepare_to_enter_loop: save old LoopData, iters += 1, entry = pos.
                    dynasm!(ops
                        ; only_taken:
                        ; cmp r14, r15
                        ; ja ->overflow
                        ; lea rdx, [->rl]
                        ; mov [r14], rdx
                        ; mov QWORD [r14 + 8], off
                        ; mov [r14 + 16], rax
                        ; mov [r14 + 24], rcx
                        ; add r14, 32
                        ; add rax, 1
                        ; mov [r10 + off], rax
                        ; mov [r10 + off + 8], rbx
                    );
                }
            }
            &Node::LoopAgain { begin } => {
                let rl_lbl = run_loop_labels[begin].unwrap();
                dynasm!(ops ; jmp =>rl_lbl);
            }
            &Node::BackRef { group, fold } => {
                let off = (group as i32) * 16;
                dynasm!(ops
                    ; mov rax, [rbp + off]
                    ; mov rdx, [rbp + off + 8]
                    ; cmp rax, -1
                    ; je >br_ok
                    ; cmp rdx, -1
                    ; je >br_ok
                    ; sub rdx, rax
                    ; je >br_ok
                    ; mov rcx, r13
                    ; sub rcx, rbx
                    ; cmp rcx, rdx
                    ; jb ->bt
                    ; lea r8, [r12 + rax]
                    ; lea r9, [r12 + rbx]
                    ; xor ecx, ecx
                );
                if let Some(f_tbl) = fold {
                    dynasm!(ops
                        ; lea r11, [=>tbl_labels[f_tbl]]
                        ; br_loop_i:
                        ; movzx eax, BYTE [r8 + rcx]
                        ; movzx r10d, BYTE [r9 + rcx]
                        ; movzx eax, BYTE [r11 + rax]
                        ; cmp al, BYTE [r11 + r10]
                        ; jne ->bt
                        ; add rcx, 1
                        ; cmp rcx, rdx
                        ; jb <br_loop_i
                    );
                } else {
                    dynasm!(ops
                        ; br_loop:
                        ; movzx r10d, BYTE [r8 + rcx]
                        ; cmp r10b, BYTE [r9 + rcx]
                        ; jne ->bt
                        ; add rcx, 1
                        ; cmp rcx, rdx
                        ; jb <br_loop
                    );
                }
                dynasm!(ops
                    ; add rbx, rdx
                    ; br_ok:
                );
            }
            Node::Lookaround {
                negate,
                backward,
                steps,
                total_len,
                continuation,
            } => {
                if steps.is_empty() {
                    if *negate {
                        dynasm!(ops ; jmp ->bt);
                    } else {
                        dynasm!(ops ; jmp =>labels[*continuation]);
                    }
                } else {
                    let fail_lbl = ops.new_dynamic_label();
                    if *backward {
                        dynasm!(ops
                            ; cmp rbx, *total_len as i32
                            ; jb =>fail_lbl
                        );
                        let mut back_off = 0i32;
                        for step in steps {
                            match step {
                                &LookStep::Test(t) => {
                                    back_off += 1;
                                    let disp = -back_off;
                                    dynasm!(ops
                                        ; movzx eax, BYTE [r12 + rbx + disp]
                                        ; lea rcx, [=>tbl_labels[t]]
                                        ; cmp BYTE [rcx + rax], 0
                                        ; je =>fail_lbl
                                    );
                                }
                                LookStep::Seq(bytes) => {
                                    back_off += bytes.len() as i32;
                                    let base_disp = -back_off;
                                    let mut sub = 0usize;
                                    while sub < bytes.len() {
                                        let rem = bytes.len() - sub;
                                        let disp = base_disp + sub as i32;
                                        if rem >= 8 {
                                            let chunk = i64::from_le_bytes(
                                                bytes[sub..sub + 8].try_into().unwrap(),
                                            );
                                            dynasm!(ops
                                                ; mov rcx, QWORD chunk
                                                ; mov rdx, [r12 + rbx + disp]
                                                ; cmp rdx, rcx
                                                ; jne =>fail_lbl
                                            );
                                            sub += 8;
                                        } else if rem >= 4 {
                                            let chunk = i32::from_le_bytes(
                                                bytes[sub..sub + 4].try_into().unwrap(),
                                            );
                                            dynasm!(ops
                                                ; cmp DWORD [r12 + rbx + disp], chunk
                                                ; jne =>fail_lbl
                                            );
                                            sub += 4;
                                        } else if rem >= 2 {
                                            let chunk = i16::from_le_bytes(
                                                bytes[sub..sub + 2].try_into().unwrap(),
                                            );
                                            dynasm!(ops
                                                ; cmp WORD [r12 + rbx + disp], chunk
                                                ; jne =>fail_lbl
                                            );
                                            sub += 2;
                                        } else {
                                            dynasm!(ops
                                                ; cmp BYTE [r12 + rbx + disp], bytes[sub] as i8
                                                ; jne =>fail_lbl
                                            );
                                            sub += 1;
                                        }
                                    }
                                }
                                &LookStep::Sol { multiline, lt } => {
                                    dynasm!(ops
                                        ; mov r10, rbx
                                        ; sub r10, back_off
                                        ; test r10, r10
                                        ; je >sol_ok
                                    );
                                    if multiline {
                                        dynasm!(ops
                                            ; movzx eax, BYTE [r12 + r10 - 1]
                                            ; lea rcx, [=>tbl_labels[lt]]
                                            ; cmp BYTE [rcx + rax], 0
                                            ; je =>fail_lbl
                                        );
                                    } else {
                                        dynasm!(ops ; jmp =>fail_lbl);
                                    }
                                    dynasm!(ops ; sol_ok:);
                                }
                                &LookStep::Eol { multiline, lt } => {
                                    dynasm!(ops
                                        ; mov r10, rbx
                                        ; sub r10, back_off
                                        ; cmp r10, r13
                                        ; jae >eol_ok
                                    );
                                    if multiline {
                                        dynasm!(ops
                                            ; movzx eax, BYTE [r12 + r10]
                                            ; lea rcx, [=>tbl_labels[lt]]
                                            ; cmp BYTE [rcx + rax], 0
                                            ; je =>fail_lbl
                                        );
                                    } else {
                                        dynasm!(ops ; jmp =>fail_lbl);
                                    }
                                    dynasm!(ops ; eol_ok:);
                                }
                                &LookStep::Wb { invert, w } => {
                                    dynasm!(ops
                                        ; mov r10, rbx
                                        ; sub r10, back_off
                                        ; lea rcx, [=>tbl_labels[w]]
                                        ; xor eax, eax
                                        ; test r10, r10
                                        ; je >noleft
                                        ; movzx edx, BYTE [r12 + r10 - 1]
                                        ; movzx eax, BYTE [rcx + rdx]
                                        ; noleft:
                                        ; xor edx, edx
                                        ; cmp r10, r13
                                        ; jae >noright
                                        ; movzx r8d, BYTE [r12 + r10]
                                        ; movzx edx, BYTE [rcx + r8]
                                        ; noright:
                                        ; cmp eax, edx
                                    );
                                    if invert {
                                        dynasm!(ops ; jne =>fail_lbl);
                                    } else {
                                        dynasm!(ops ; je =>fail_lbl);
                                    }
                                }
                                LookStep::DisjointLoop { .. } => {
                                    unreachable!("DisjointLoop only planned for forward Lookahead");
                                }
                            }
                        }
                    } else {
                        // Forward lookahead with dynamic cursor r10 = rbx.
                        dynasm!(ops ; mov r10, rbx);
                        for step in steps {
                            match step {
                                &LookStep::Test(t) => {
                                    dynasm!(ops
                                        ; cmp r10, r13
                                        ; jae =>fail_lbl
                                        ; movzx eax, BYTE [r12 + r10]
                                        ; lea rcx, [=>tbl_labels[t]]
                                        ; cmp BYTE [rcx + rax], 0
                                        ; je =>fail_lbl
                                        ; add r10, 1
                                    );
                                }
                                LookStep::Seq(bytes) => {
                                    let len = bytes.len() as i32;
                                    dynasm!(ops
                                        ; mov rax, r10
                                        ; add rax, len
                                        ; cmp rax, r13
                                        ; ja =>fail_lbl
                                    );
                                    let mut sub = 0usize;
                                    while sub < bytes.len() {
                                        let rem = bytes.len() - sub;
                                        let disp = sub as i32;
                                        if rem >= 8 {
                                            let chunk = i64::from_le_bytes(
                                                bytes[sub..sub + 8].try_into().unwrap(),
                                            );
                                            dynasm!(ops
                                                ; mov rcx, QWORD chunk
                                                ; mov rdx, [r12 + r10 + disp]
                                                ; cmp rdx, rcx
                                                ; jne =>fail_lbl
                                            );
                                            sub += 8;
                                        } else if rem >= 4 {
                                            let chunk = i32::from_le_bytes(
                                                bytes[sub..sub + 4].try_into().unwrap(),
                                            );
                                            dynasm!(ops
                                                ; cmp DWORD [r12 + r10 + disp], chunk
                                                ; jne =>fail_lbl
                                            );
                                            sub += 4;
                                        } else if rem >= 2 {
                                            let chunk = i16::from_le_bytes(
                                                bytes[sub..sub + 2].try_into().unwrap(),
                                            );
                                            dynasm!(ops
                                                ; cmp WORD [r12 + r10 + disp], chunk
                                                ; jne =>fail_lbl
                                            );
                                            sub += 2;
                                        } else {
                                            dynasm!(ops
                                                ; cmp BYTE [r12 + r10 + disp], bytes[sub] as i8
                                                ; jne =>fail_lbl
                                            );
                                            sub += 1;
                                        }
                                    }
                                    dynasm!(ops ; mov r10, rax);
                                }
                                &LookStep::Sol { multiline, lt } => {
                                    dynasm!(ops
                                        ; test r10, r10
                                        ; je >sol_ok
                                    );
                                    if multiline {
                                        dynasm!(ops
                                            ; movzx eax, BYTE [r12 + r10 - 1]
                                            ; lea rcx, [=>tbl_labels[lt]]
                                            ; cmp BYTE [rcx + rax], 0
                                            ; je =>fail_lbl
                                        );
                                    } else {
                                        dynasm!(ops ; jmp =>fail_lbl);
                                    }
                                    dynasm!(ops ; sol_ok:);
                                }
                                &LookStep::Eol { multiline, lt } => {
                                    dynasm!(ops
                                        ; cmp r10, r13
                                        ; jae >eol_ok
                                    );
                                    if multiline {
                                        dynasm!(ops
                                            ; movzx eax, BYTE [r12 + r10]
                                            ; lea rcx, [=>tbl_labels[lt]]
                                            ; cmp BYTE [rcx + rax], 0
                                            ; je =>fail_lbl
                                        );
                                    } else {
                                        dynasm!(ops ; jmp =>fail_lbl);
                                    }
                                    dynasm!(ops ; eol_ok:);
                                }
                                &LookStep::Wb { invert, w } => {
                                    dynasm!(ops
                                        ; lea rcx, [=>tbl_labels[w]]
                                        ; xor eax, eax
                                        ; test r10, r10
                                        ; je >noleft
                                        ; movzx edx, BYTE [r12 + r10 - 1]
                                        ; movzx eax, BYTE [rcx + rdx]
                                        ; noleft:
                                        ; xor edx, edx
                                        ; cmp r10, r13
                                        ; jae >noright
                                        ; movzx r8d, BYTE [r12 + r10]
                                        ; movzx edx, BYTE [rcx + r8]
                                        ; noright:
                                        ; cmp eax, edx
                                    );
                                    if invert {
                                        dynasm!(ops ; jne =>fail_lbl);
                                    } else {
                                        dynasm!(ops ; je =>fail_lbl);
                                    }
                                }
                                &LookStep::DisjointLoop { t, min, max } => {
                                    dynasm!(ops
                                        ; lea r9, [=>tbl_labels[t]]
                                        ; mov rax, r10
                                    );
                                    if max >= i32::MAX as u64 {
                                        dynasm!(ops ; mov rcx, r13);
                                    } else {
                                        dynasm!(ops
                                            ; mov rcx, r10
                                            ; add rcx, max as i32
                                            ; cmp rcx, r13
                                            ; jbe >limok
                                            ; mov rcx, r13
                                            ; limok:
                                        );
                                    }
                                    dynasm!(ops
                                        ; lscan:
                                        ; cmp rax, rcx
                                        ; jae >lscandone
                                        ; movzx edx, BYTE [r12 + rax]
                                        ; cmp BYTE [r9 + rdx], 0
                                        ; je >lscandone
                                        ; add rax, 1
                                        ; jmp <lscan
                                        ; lscandone:
                                    );
                                    if min > 0 {
                                        dynasm!(ops
                                            ; mov rdx, r10
                                            ; add rdx, min as i32
                                            ; cmp rax, rdx
                                            ; jb =>fail_lbl
                                        );
                                    }
                                    dynasm!(ops ; mov r10, rax);
                                }
                            }
                        }
                    }
                    if *negate {
                        dynasm!(ops
                            ; jmp ->bt
                            ; =>fail_lbl
                            ; jmp =>labels[*continuation]
                        );
                    } else {
                        dynasm!(ops
                            ; jmp =>labels[*continuation]
                            ; =>fail_lbl
                            ; jmp ->bt
                        );
                    }
                }
            }
        }
    }

    // --- Trailer: the backtrack dispatcher and shared/per-site handlers. ---
    dynasm!(ops
        // Pop-and-dispatch. The stack base means "exhausted": no match.
        ; ->bt:
        ; cmp r14, rsi
        ; jbe ->nomatch
        ; mov rax, [r14 - 32]
        ; jmp rax
        // Shared capture-group restore: [off, start, end]; keep unwinding.
        ; ->rg:
        ; mov rax, [r14 - 24]
        ; mov rcx, [r14 - 16]
        ; mov rdx, [r14 - 8]
        ; mov [rbp + rax], rcx
        ; mov [rbp + rax + 8], rdx
        ; sub r14, 32
        ; jmp ->bt
        // Shared loop-data restore: [off, iters, entry]; keep unwinding.
        ; ->rl:
        ; mov r10, [rdi + 0x38]
        ; mov rax, [r14 - 24]
        ; mov rcx, [r14 - 16]
        ; mov rdx, [r14 - 8]
        ; mov [r10 + rax], rcx
        ; mov [r10 + rax + 8], rdx
        ; sub r14, 32
        ; jmp ->bt
    );
    for h in &handlers {
        match *h {
            // Alt: restore the saved position, take the secondary branch.
            Handler::Alt(h, sec) => {
                dynasm!(ops
                    ; =>h
                    ; mov rbx, [r14 - 24]
                    ; sub r14, 32
                    ; jmp =>sec
                );
            }
            // GreedyLoop1Char: retreat max one byte toward min, or pop.
            Handler::Greedy(h, cont) => {
                dynasm!(ops
                    ; =>h
                    ; mov rax, [r14 - 24]
                    ; mov rcx, [r14 - 16]
                    ; cmp rcx, rax
                    ; jne >step
                    ; sub r14, 32
                    ; jmp ->bt
                    ; step:
                    ; sub rcx, 1
                    ; mov [r14 - 16], rcx
                    ; mov rbx, rcx
                    ; jmp =>cont
                );
            }
            // GreedyLoop1Char whose continuation begins with a byte test:
            // retreat to the next position where that test holds, or pop.
            // `Greedy` gave back one byte and jumped to the continuation,
            // whose test sent it straight back here through the stack while
            // the byte was not the one: `[^@]+\.` over `host.org` came
            // through four times to find its dot. The positions passed over
            // are the ones that test fails at, and the capture ends between
            // the loop and the test are stored again by the continuation.
            // Every position read is one the loop consumed, below the end
            // of the input.
            Handler::GreedyFollow(h, cont, follow) => {
                dynasm!(ops
                    ; =>h
                    ; mov rax, [r14 - 24]
                    ; mov rcx, [r14 - 16]
                );
                if let GreedyFollow::Table(ft) = follow {
                    dynasm!(ops ; lea r9, [=>tbl_labels[ft]]);
                }
                dynasm!(ops
                    ; back:
                    ; cmp rcx, rax
                    ; je >pop
                    ; sub rcx, 1
                );
                match follow {
                    GreedyFollow::Table(_) => dynasm!(ops
                        ; movzx edx, BYTE [r12 + rcx]
                        ; cmp BYTE [r9 + rdx], 0
                        ; je <back
                    ),
                    GreedyFollow::Byte(b) => dynasm!(ops
                        ; cmp BYTE [r12 + rcx], b as i8
                        ; jne <back
                    ),
                }
                dynasm!(ops
                    ; mov [r14 - 16], rcx
                    ; mov rbx, rcx
                    ; jmp =>cont
                    ; pop:
                    ; sub r14, 32
                    ; jmp ->bt
                );
            }
            // NonGreedyLoop1Char: one more iteration at the position
            // reached, if it is below the limit and the byte matches the
            // body; otherwise pop.
            Handler::Lazy(h, cont, t) => {
                dynasm!(ops
                    ; =>h
                    ; mov rax, [r14 - 24]
                    ; cmp rax, [r14 - 16]
                    ; jae >pop
                    ; lea r9, [=>tbl_labels[t]]
                    ; movzx edx, BYTE [r12 + rax]
                    ; cmp BYTE [r9 + rdx], 0
                    ; je >pop
                    ; add rax, 1
                    ; mov [r14 - 24], rax
                    ; mov rbx, rax
                    ; jmp =>cont
                    ; pop:
                    ; sub r14, 32
                    ; jmp ->bt
                );
            }
            // NonGreedyLoop1Char with follow-byte fast-forward: consume the
            // failed `fb` byte and jump straight to the next `fb` candidate.
            Handler::LazySkip(h, cont, t, fb, stops, pair) => {
                let lfb = intern_splat(&mut splats, &mut ops, fb);
                let pair_lbl = pair.map(|(off, b)| (off as i32, intern_splat(&mut splats, &mut ops, b)));
                let need = 16 + pair.map_or(0, |(off, _)| off as i32);
                dynasm!(ops
                    ; =>h
                    ; mov rax, [r14 - 24]
                    ; mov r8, [r14 - 16]
                    ; add rax, 1
                    ; lea r9, [=>tbl_labels[t]]
                );
                match stops {
                    TableStops::None => {
                        dynasm!(ops
                            ; hsimd0:
                            ; mov rcx, r8
                            ; sub rcx, rax
                            ; cmp rcx, need
                            ; jb >htail
                        );
                        emit_lazy_candidates(&mut ops, lfb, pair_lbl);
                        dynasm!(ops
                            ; pmovmskb ecx, xmm5
                            ; test ecx, ecx
                            ; jnz >hhit0
                            ; add rax, 16
                            ; jmp <hsimd0
                            ; hhit0:
                            ; bsf ecx, ecx
                            ; add rax, rcx
                            ; jmp >hfound
                        );
                    }
                    TableStops::One(s0) => {
                        let ls0 = intern_splat(&mut splats, &mut ops, s0);
                        dynasm!(ops
                            ; hsimd1:
                            ; mov rcx, r8
                            ; sub rcx, rax
                            ; cmp rcx, need
                            ; jb >htail
                        );
                        emit_lazy_candidates(&mut ops, lfb, pair_lbl);
                        dynasm!(ops
                            ; pcmpeqb xmm4, [=>ls0]
                            ; por xmm5, xmm4
                            ; pmovmskb ecx, xmm5
                            ; test ecx, ecx
                            ; jnz >hhit1
                            ; add rax, 16
                            ; jmp <hsimd1
                            ; hhit1:
                            ; bsf ecx, ecx
                            ; add rax, rcx
                            ; cmp BYTE [r12 + rax], fb as i8
                            ; je >hfound
                            ; jmp >hpop
                        );
                    }
                    TableStops::Two(s0, s1) => {
                        let ls0 = intern_splat(&mut splats, &mut ops, s0);
                        let ls1 = intern_splat(&mut splats, &mut ops, s1);
                        dynasm!(ops
                            ; hsimd2:
                            ; mov rcx, r8
                            ; sub rcx, rax
                            ; cmp rcx, need
                            ; jb >htail
                        );
                        emit_lazy_candidates(&mut ops, lfb, pair_lbl);
                        dynasm!(ops
                            ; movdqa xmm0, xmm4
                            ; pcmpeqb xmm0, [=>ls0]
                            ; por xmm5, xmm0
                            ; pcmpeqb xmm4, [=>ls1]
                            ; por xmm5, xmm4
                            ; pmovmskb ecx, xmm5
                            ; test ecx, ecx
                            ; jnz >hhit2
                            ; add rax, 16
                            ; jmp <hsimd2
                            ; hhit2:
                            ; bsf ecx, ecx
                            ; add rax, rcx
                            ; cmp BYTE [r12 + rax], fb as i8
                            ; je >hfound
                            ; jmp >hpop
                        );
                    }
                    TableStops::General => {}
                }
                let found = ops.new_dynamic_label();
                let atlim = ops.new_dynamic_label();
                let pop = ops.new_dynamic_label();
                dynasm!(ops ; htail:);
                if !matches!(stops, TableStops::General) && last_block_enabled() {
                    emit_lazy_last_block(
                        &mut ops,
                        &mut splats,
                        lfb,
                        pair_lbl,
                        stops,
                        fb,
                        need,
                        found,
                        atlim,
                        Some(pop),
                    );
                }
                dynasm!(ops
                    ; hbytes:
                    ; cmp rax, r8
                    ; jae =>atlim
                    ; movzx ecx, BYTE [r12 + rax]
                    ; cmp cl, fb as i8
                    ; je >hfound
                    ; cmp BYTE [r9 + rcx], 0
                    ; je >hpop
                    ; add rax, 1
                    ; jmp <hbytes
                    ; =>atlim
                    ; cmp rax, r13
                    ; jae >hpop
                    ; cmp BYTE [r12 + rax], fb as i8
                    ; jne >hpop
                    ; =>found
                    ; hfound:
                    ; cmp rax, r8
                    ; jae >hlast
                    ; mov [r14 - 24], rax
                    ; mov rbx, rax
                    ; jmp =>cont
                    ; hlast:
                    ; sub r14, 32
                    ; mov rbx, rax
                    ; jmp =>cont
                    ; =>pop
                    ; hpop:
                    ; sub r14, 32
                    ; jmp ->bt
                );
            }
            // EnterNonGreedyLoop: replace top entry with SetLoopData(orig_pos),
            // push SetLoopData(entry_pos), advance iters/entry, enter body.
            Handler::EnterNonGreedy(h, taken, off) => {
                dynasm!(ops
                    ; =>h
                    ; mov rax, [r14 - 24]
                    ; mov rcx, [r14 - 16]
                    ; mov rbx, [r14 - 8]
                    ; lea rdx, [->rl]
                    ; mov [r14 - 32], rdx
                    ; mov QWORD [r14 - 24], off
                    ; mov [r14 - 16], rcx
                    ; mov [r14 - 8], rax
                    ; cmp r14, r15
                    ; ja ->overflow
                    ; mov [r14], rdx
                    ; mov QWORD [r14 + 8], off
                    ; mov [r14 + 16], rcx
                    ; mov [r14 + 24], rbx
                    ; add r14, 32
                    ; mov r10, [rdi + 0x38]
                    ; add rcx, 1
                    ; mov [r10 + off], rcx
                    ; mov [r10 + off + 8], rbx
                    ; jmp =>taken
                );
            }
        }
    }
    let scan_offset = if !matches!(scan_pred, ScanPred::None) {
        let scan_next = ops.new_dynamic_label();
        let scan_loop = ops.new_dynamic_label();
        dynasm!(ops
            ; ->nomatch:
            ; cmp QWORD [rdi + 0x40], 0
            ; jne =>scan_next
            ; ->ret_nomatch:
            ; mov rax, -1
            ; jmp ->fin
            ; ->overflow:
            ; mov rax, -2
            ; ->fin:
            ; pop r15
            ; pop r14
            ; pop r13
            ; pop r12
            ; pop rdi
            ; pop rsi
            ; pop rbp
            ; pop rbx
            ; ret
        );
        let off = ops.offset();
        dynasm!(ops
            ; push rbx
            ; push rbp
            ; push rsi
            ; push rdi
            ; push r12
            ; push r13
            ; push r14
            ; push r15
            ; mov rdi, rcx
            ; mov r12, [rdi + 0x00]
            ; mov r13, [rdi + 0x08]
            ; mov rbx, [rdi + 0x10]
            ; mov rbp, [rdi + 0x18]
            ; mov rsi, [rdi + 0x20]
            ; mov r15, [rdi + 0x28]
        );
        // Preload SIMD needle constants into volatile xmm1..xmm3 ONCE for the
        // entire scan (the regex body only ever touches xmm0).
        match scan_pred {
            ScanPred::Byte1(b0) => {
                let s0 = u32::from_ne_bytes([b0, b0, b0, b0]) as i32;
                dynasm!(ops
                    ; mov eax, s0
                    ; movd xmm1, eax
                    ; pshufd xmm1, xmm1, 0
                );
            }
            ScanPred::Byte2(b0, b1) => {
                let s0 = u32::from_ne_bytes([b0, b0, b0, b0]) as i32;
                let s1 = u32::from_ne_bytes([b1, b1, b1, b1]) as i32;
                dynasm!(ops
                    ; mov eax, s0
                    ; movd xmm1, eax
                    ; pshufd xmm1, xmm1, 0
                    ; mov eax, s1
                    ; movd xmm2, eax
                    ; pshufd xmm2, xmm2, 0
                );
            }
            ScanPred::Byte3(b0, b1, b2) => {
                let s0 = u32::from_ne_bytes([b0, b0, b0, b0]) as i32;
                let s1 = u32::from_ne_bytes([b1, b1, b1, b1]) as i32;
                let s2 = u32::from_ne_bytes([b2, b2, b2, b2]) as i32;
                dynasm!(ops
                    ; mov eax, s0
                    ; movd xmm1, eax
                    ; pshufd xmm1, xmm1, 0
                    ; mov eax, s1
                    ; movd xmm2, eax
                    ; pshufd xmm2, xmm2, 0
                    ; mov eax, s2
                    ; movd xmm3, eax
                    ; pshufd xmm3, xmm3, 0
                );
            }
            ScanPred::Seq { first, last, .. } => {
                let s0 = u32::from_ne_bytes([first, first, first, first]) as i32;
                let s1 = u32::from_ne_bytes([last, last, last, last]) as i32;
                dynasm!(ops
                    ; mov eax, s0
                    ; movd xmm1, eax
                    ; pshufd xmm1, xmm1, 0
                    ; mov eax, s1
                    ; movd xmm2, eax
                    ; pshufd xmm2, xmm2, 0
                );
            }
            ScanPred::SeqICase {
                first_lo, last_lo, ..
            } => {
                let s0 = u32::from_ne_bytes([0x20, 0x20, 0x20, 0x20]) as i32;
                let s1 = u32::from_ne_bytes([first_lo, first_lo, first_lo, first_lo]) as i32;
                let s2 = u32::from_ne_bytes([last_lo, last_lo, last_lo, last_lo]) as i32;
                dynasm!(ops
                    ; mov eax, s0
                    ; movd xmm1, eax
                    ; pshufd xmm1, xmm1, 0
                    ; mov eax, s1
                    ; movd xmm2, eax
                    ; pshufd xmm2, xmm2, 0
                    ; mov eax, s2
                    ; movd xmm3, eax
                    ; pshufd xmm3, xmm3, 0
                );
            }
            ScanPred::Range { lo, hi } => {
                let bias = lo.wrapping_add(0x80);
                let thresh = (hi - lo + 1).wrapping_add(0x80);
                let s0 = u32::from_ne_bytes([bias, bias, bias, bias]) as i32;
                let s1 = u32::from_ne_bytes([thresh, thresh, thresh, thresh]) as i32;
                dynasm!(ops
                    ; mov eax, s0
                    ; movd xmm1, eax
                    ; pshufd xmm1, xmm1, 0
                    ; mov eax, s1
                    ; movd xmm2, eax
                    ; pshufd xmm2, xmm2, 0
                );
            }
            ScanPred::Arbitrary | ScanPred::Table(_) | ScanPred::None => {}
        }
        dynasm!(ops
            ; jmp =>scan_loop
            ; =>scan_next
            ; mov rbx, [rdi + 0x10]
            ; add rbx, 1
            ; mov rax, [rdi + 0x30]
            ; cmp rax, -1
            ; je =>scan_loop
            ; cmp rax, rbx
            ; cmova rbx, rax
            ; =>scan_loop
        );
        match scan_pred {
            ScanPred::Arbitrary => {
                dynasm!(ops
                    ; cmp rbx, r13
                    ; ja ->ret_nomatch
                );
            }
            ScanPred::Byte1(b0) => {
                dynasm!(ops
                    ; cmp rbx, r13
                    ; jae ->ret_nomatch
                    ; simd1:
                    ; mov rax, r13
                    ; sub rax, rbx
                    ; cmp rax, 16
                    ; jb >tail1
                    ; movdqu xmm4, [r12 + rbx]
                    ; pcmpeqb xmm4, xmm1
                    ; pmovmskb eax, xmm4
                    ; test eax, eax
                    ; jnz >hit1
                    ; add rbx, 16
                    ; jmp <simd1
                    ; hit1:
                    ; bsf eax, eax
                    ; add rbx, rax
                    ; jmp >try_cand
                    ; tail1:
                    ; cmp rbx, r13
                    ; jae ->ret_nomatch
                    ; cmp BYTE [r12 + rbx], b0 as i8
                    ; je >try_cand
                    ; add rbx, 1
                    ; jmp <tail1
                    ; try_cand:
                );
            }
            ScanPred::Byte2(b0, b1) => {
                dynasm!(ops
                    ; cmp rbx, r13
                    ; jae ->ret_nomatch
                    ; simd2:
                    ; mov rax, r13
                    ; sub rax, rbx
                    ; cmp rax, 16
                    ; jb >tail2
                    ; movdqu xmm4, [r12 + rbx]
                    ; movdqa xmm5, xmm4
                    ; pcmpeqb xmm4, xmm1
                    ; pcmpeqb xmm5, xmm2
                    ; por xmm4, xmm5
                    ; pmovmskb eax, xmm4
                    ; test eax, eax
                    ; jnz >hit2
                    ; add rbx, 16
                    ; jmp <simd2
                    ; hit2:
                    ; bsf eax, eax
                    ; add rbx, rax
                    ; jmp >try_cand
                    ; tail2:
                    ; cmp rbx, r13
                    ; jae ->ret_nomatch
                    ; mov al, BYTE [r12 + rbx]
                    ; cmp al, b0 as i8
                    ; je >try_cand
                    ; cmp al, b1 as i8
                    ; je >try_cand
                    ; add rbx, 1
                    ; jmp <tail2
                    ; try_cand:
                );
            }
            ScanPred::Byte3(b0, b1, b2) => {
                dynasm!(ops
                    ; cmp rbx, r13
                    ; jae ->ret_nomatch
                    ; simd3:
                    ; mov rax, r13
                    ; sub rax, rbx
                    ; cmp rax, 16
                    ; jb >tail3
                    ; movdqu xmm4, [r12 + rbx]
                    ; movdqa xmm5, xmm4
                    ; movdqa xmm0, xmm4
                    ; pcmpeqb xmm4, xmm1
                    ; pcmpeqb xmm5, xmm2
                    ; pcmpeqb xmm0, xmm3
                    ; por xmm4, xmm5
                    ; por xmm4, xmm0
                    ; pmovmskb eax, xmm4
                    ; test eax, eax
                    ; jnz >hit3
                    ; add rbx, 16
                    ; jmp <simd3
                    ; hit3:
                    ; bsf eax, eax
                    ; add rbx, rax
                    ; jmp >try_cand
                    ; tail3:
                    ; cmp rbx, r13
                    ; jae ->ret_nomatch
                    ; mov al, BYTE [r12 + rbx]
                    ; cmp al, b0 as i8
                    ; je >try_cand
                    ; cmp al, b1 as i8
                    ; je >try_cand
                    ; cmp al, b2 as i8
                    ; je >try_cand
                    ; add rbx, 1
                    ; jmp <tail3
                    ; try_cand:
                );
            }
            ScanPred::Seq {
                first,
                last,
                last_off,
            } => {
                dynasm!(ops
                    ; mov r8, r13
                    ; sub r8, last_off
                    ; jbe ->ret_nomatch
                    ; cmp rbx, r8
                    ; jae ->ret_nomatch
                    ; simdseq:
                    ; mov rax, r8
                    ; sub rax, rbx
                    ; cmp rax, 16
                    ; jb >tailseq
                    ; movdqu xmm4, [r12 + rbx]
                    ; movdqu xmm5, [r12 + rbx + last_off]
                    ; pcmpeqb xmm4, xmm1
                    ; pcmpeqb xmm5, xmm2
                    ; pand xmm4, xmm5
                    ; pmovmskb eax, xmm4
                    ; test eax, eax
                    ; jnz >hitseq
                    ; add rbx, 16
                    ; jmp <simdseq
                    ; hitseq:
                    ; bsf eax, eax
                    ; add rbx, rax
                    ; jmp >try_cand
                    ; tailseq:
                    ; cmp rbx, r8
                    ; jae ->ret_nomatch
                    ; cmp BYTE [r12 + rbx], first as i8
                    ; jne >seqnext
                    ; cmp BYTE [r12 + rbx + last_off], last as i8
                    ; je >try_cand
                    ; seqnext:
                    ; add rbx, 1
                    ; jmp <tailseq
                    ; try_cand:
                );
            }
            ScanPred::SeqICase {
                first_lo,
                last_lo,
                last_off,
                first_alpha,
                last_alpha,
            } => {
                dynasm!(ops
                    ; mov r8, r13
                    ; sub r8, last_off
                    ; jbe ->ret_nomatch
                    ; cmp rbx, r8
                    ; jae ->ret_nomatch
                    ; simdseqi:
                    ; mov rax, r8
                    ; sub rax, rbx
                    ; cmp rax, 16
                    ; jb >tailseqi
                    ; movdqu xmm4, [r12 + rbx]
                    ; movdqu xmm5, [r12 + rbx + last_off]
                );
                if first_alpha {
                    dynasm!(ops ; por xmm4, xmm1);
                }
                if last_alpha {
                    dynasm!(ops ; por xmm5, xmm1);
                }
                dynasm!(ops
                    ; pcmpeqb xmm4, xmm2
                    ; pcmpeqb xmm5, xmm3
                    ; pand xmm4, xmm5
                    ; pmovmskb eax, xmm4
                    ; test eax, eax
                    ; jnz >hitseqi
                    ; add rbx, 16
                    ; jmp <simdseqi
                    ; hitseqi:
                    ; bsf eax, eax
                    ; add rbx, rax
                    ; jmp >try_cand
                    ; tailseqi:
                    ; cmp rbx, r8
                    ; jae ->ret_nomatch
                    ; mov al, BYTE [r12 + rbx]
                );
                if first_alpha {
                    dynasm!(ops ; or al, 0x20);
                }
                dynasm!(ops
                    ; cmp al, first_lo as i8
                    ; jne >seqinext
                    ; mov al, BYTE [r12 + rbx + last_off]
                );
                if last_alpha {
                    dynasm!(ops ; or al, 0x20);
                }
                dynasm!(ops
                    ; cmp al, last_lo as i8
                    ; je >try_cand
                    ; seqinext:
                    ; add rbx, 1
                    ; jmp <tailseqi
                    ; try_cand:
                );
            }
            ScanPred::Range { lo, hi } => {
                let span = (hi - lo) as i32;
                dynasm!(ops
                    ; cmp rbx, r13
                    ; jae ->ret_nomatch
                    ; simdr:
                    ; mov rax, r13
                    ; sub rax, rbx
                    ; cmp rax, 16
                    ; jb >tailr
                    ; movdqu xmm4, [r12 + rbx]
                    ; psubb xmm4, xmm1
                    ; movdqa xmm5, xmm2
                    ; pcmpgtb xmm5, xmm4
                    ; pmovmskb eax, xmm5
                    ; test eax, eax
                    ; jnz >hitr
                    ; add rbx, 16
                    ; jmp <simdr
                    ; hitr:
                    ; bsf eax, eax
                    ; add rbx, rax
                    ; jmp >try_cand
                    ; tailr:
                    ; cmp rbx, r13
                    ; jae ->ret_nomatch
                    ; movzx eax, BYTE [r12 + rbx]
                    ; sub eax, lo as i32
                    ; cmp eax, span
                    ; jbe >try_cand
                    ; add rbx, 1
                    ; jmp <tailr
                    ; try_cand:
                );
            }
            ScanPred::Table(t) => {
                dynasm!(ops
                    ; lea r8, [=>tbl_labels[t]]
                    ; br_loop:
                    ; cmp rbx, r13
                    ; jae ->ret_nomatch
                    ; movzx eax, BYTE [r12 + rbx]
                    ; cmp BYTE [r8 + rax], 0
                    ; jne >try_cand
                    ; add rbx, 1
                    ; jmp <br_loop
                    ; try_cand:
                );
            }
            ScanPred::None => unreachable!(),
        }
        dynasm!(ops
            ; mov [rdi + 0x10], rbx
            ; mov QWORD [rdi + 0x30], -1
            ; mov r14, rsi
            ; jmp ->attempt_reset
        );
        Some(off)
    } else {
        dynasm!(ops
            ; ->nomatch:
            ; mov rax, -1
            ; jmp ->fin
            ; ->overflow:
            ; mov rax, -2
            ; ->fin:
            ; pop r15
            ; pop r14
            ; pop r13
            ; pop r12
            ; pop rdi
            ; pop rsi
            ; pop rbp
            ; pop rbx
            ; ret
        );
        None
    };
    // --- Data: 16-byte aligned SIMD splat constants, then byte-class tables. ---
    if !splats.is_empty() {
        while ops.offset().0 & 15 != 0 {
            ops.push(0);
        }
        for (b, lbl) in splats {
            dynasm!(ops ; =>lbl);
            for _ in 0..16 {
                ops.push(b);
            }
        }
    }
    for (i, tbl) in plan.tables.iter().enumerate() {
        dynasm!(ops ; =>tbl_labels[i]);
        for &b in tbl.iter() {
            ops.push(b);
        }
    }

    let buf = ops.finalize().ok()?;
    debug_assert_eq!(buf.ptr(dynasmrt::AssemblyOffset(0)) as usize & 15, 0);
    let entry = unsafe {
        core::mem::transmute::<*const u8, unsafe extern "win64" fn(*mut JitCtx) -> i64>(
            buf.ptr(dynasmrt::AssemblyOffset(0)),
        )
    };
    let scan_entry = scan_offset.map(|off| unsafe {
        core::mem::transmute::<*const u8, unsafe extern "win64" fn(*mut JitCtx) -> i64>(buf.ptr(off))
    });
    COMPILED.fetch_add(1, Ordering::Relaxed);
    Some(JitCode {
        _buf: buf,
        entry,
        scan_entry,
        groups: ngroups,
        loops: nloops,
        resets_groups,
        resets_loops,
    })
}
