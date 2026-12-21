//! Classical backtracking execution engine

#[cfg(feature = "bounded-backtracking")]
use crate::api::LimitedScanResult;
#[cfg(feature = "bounded-backtracking")]
use crate::api::MatchLimitError;
use crate::api::{Match, MatchLimits, MatchUsage, ScanSink};
use crate::bytesearch;
use crate::cursor;
use crate::cursor::{Backward, Direction, Forward};
use crate::exec;
use crate::indexing;
use crate::indexing::{AsciiInput, ElementType, InputIndexer, Utf8Input};
use crate::insn::StartPredicate;
use crate::insn::{CompiledRegex, Insn, LoopFields};
use crate::matchers;
use crate::matchers::CharProperties;
use crate::position::PositionType;
use crate::scm;
use crate::scm::SingleCharMatcher;
use crate::suffix_start;
use crate::types::{CaptureGroupID, GroupData, IP, LoopData, LoopID, MAX_CAPTURE_GROUPS};
use crate::util::DebugCheckIndex;
#[cfg(not(feature = "std"))]
use alloc::vec::Vec;
use core::ops::Range;

/// PATCH (see VENDORED.md): `ZIPP_RXSTATS=1` mechanism counters for the
/// possessify pass — how many match attempts ran, how many GreedyLoop1Char
/// backtrack entries were pushed vs elided as possessive, how many retry
/// iterations the pushed entries cost, and how many failed-run skips fired.
#[cfg(all(feature = "std", not(target_arch = "wasm32")))]
pub(crate) mod rxstats {
    use core::sync::atomic::{AtomicU8, AtomicU64, Ordering};

    pub static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
    pub static GREEDY1_PUSHES: AtomicU64 = AtomicU64::new(0);
    pub static GREEDY1_RETRIES: AtomicU64 = AtomicU64::new(0);
    pub static POSSESSIVE_ELIDED: AtomicU64 = AtomicU64::new(0);
    pub static SKIPS: AtomicU64 = AtomicU64::new(0);
    pub static SUFFIX_LITERAL_HITS: AtomicU64 = AtomicU64::new(0);
    pub static SUFFIX_CANDIDATES: AtomicU64 = AtomicU64::new(0);
    pub static SUFFIX_CAP_FALLBACKS: AtomicU64 = AtomicU64::new(0);

    /// Cached read of `ZIPP_RXSTATS`.
    #[inline(always)]
    pub fn enabled() -> bool {
        // 0 = unread; 1 = off; 2 = on.
        static CACHE: AtomicU8 = AtomicU8::new(0);
        match CACHE.load(Ordering::Relaxed) {
            0 => {
                let v = std::env::var_os("ZIPP_RXSTATS").is_some() as u8;
                CACHE.store(v + 1, Ordering::Relaxed);
                v == 1
            }
            v => v == 2,
        }
    }

    #[inline(always)]
    pub fn bump(c: &AtomicU64) {
        if enabled() {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(all(feature = "std", target_arch = "wasm32"))]
pub(crate) mod rxstats {
    #[allow(dead_code)]
    #[inline(always)]
    pub fn enabled() -> bool {
        false
    }
}

/// `ZIPP_RXSTATS=1` counters: (attempts, greedy 1-char backtrack pushes,
/// retry iterations, possessive pushes elided, failed-run skips).
#[cfg(feature = "std")]
pub fn rx_stats() -> (u64, u64, u64, u64, u64) {
    #[cfg(target_arch = "wasm32")]
    {
        (0, 0, 0, 0, 0)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use core::sync::atomic::Ordering::Relaxed;
        (
            rxstats::ATTEMPTS.load(Relaxed),
            rxstats::GREEDY1_PUSHES.load(Relaxed),
            rxstats::GREEDY1_RETRIES.load(Relaxed),
            rxstats::POSSESSIVE_ELIDED.load(Relaxed),
            rxstats::SKIPS.load(Relaxed),
        )
    }
}

/// Local `ZIPP_RXSTATS=1` counters for the ASCII suffix-start mechanism:
/// (derived-literal hits, engine candidates, cap-triggered incumbent fallbacks).
#[cfg(feature = "std")]
pub fn rx_suffix_start_stats() -> (u64, u64, u64) {
    #[cfg(target_arch = "wasm32")]
    {
        (0, 0, 0)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use core::sync::atomic::Ordering::Relaxed;
        (
            rxstats::SUFFIX_LITERAL_HITS.load(Relaxed),
            rxstats::SUFFIX_CANDIDATES.load(Relaxed),
            rxstats::SUFFIX_CAP_FALLBACKS.load(Relaxed),
        )
    }
}

/// No-op counter bump for no_std and wasm32 builds.
#[cfg(any(not(feature = "std"), target_arch = "wasm32"))]
macro_rules! rxstat {
    ($name:ident) => {};
}
#[cfg(all(feature = "std", not(target_arch = "wasm32")))]
macro_rules! rxstat {
    ($name:ident) => {
        rxstats::bump(&rxstats::$name)
    };
}

#[derive(Clone, Debug)]
enum BacktrackInsn<Pos: PositionType> {
    /// Restore the IP and position.
    SetPosition { ip: IP, pos: Pos },

    SetLoopData {
        id: LoopID,
        data: LoopData<Pos>,
    },

    SetCaptureGroup {
        id: CaptureGroupID,
        data: GroupData<Pos>,
    },

    EnterNonGreedyLoop {
        // The IP of the loop.
        // This is guaranteed to point to an EnterLoopInsn.
        ip: IP,
        // The input position of the loop before entering it.
        // This is used to set up backtracking that restores this position.
        orig_pos: Pos,
        data: LoopData<Pos>,
    },

    GreedyLoop1Char {
        continuation: IP,
        min: Pos,
        max: Pos,
    },

    /// A lazy one-character loop at `loop_ip` stopped at `pos`: backtracking
    /// into it takes one more iteration there, if `remaining` allows one and
    /// the body matches, and resumes after the loop.
    NonGreedyLoop1Char {
        loop_ip: IP,
        pos: Pos,
        remaining: usize,
    },

    /// The two above for a loop that runs right to left (in a lookbehind):
    /// `min` and `max` are ordered the other way, and a retry steps the
    /// other way.
    GreedyLoop1CharBack {
        continuation: IP,
        min: Pos,
        max: Pos,
    },

    NonGreedyLoop1CharBack {
        loop_ip: IP,
        pos: Pos,
        remaining: usize,
    },
}

/// What a right-to-left instruction ([`Insn::Back`]) leaves the matcher to
/// do next.
enum BackStep {
    /// Continue at this instruction.
    Next(IP),
    /// Backtrack.
    Fail,
    /// Stop the attempt: the match budget or its memory ran out.
    Abort,
}

/// Per-search meter. The non-bounded definition is zero-sized, so calls to
/// `consume` and the bookkeeping around stack pushes disappear completely in
/// ordinary builds after inlining.
#[cfg(feature = "bounded-backtracking")]
#[derive(Debug)]
struct MatchBudget {
    remaining: u64,
    #[cfg(not(feature = "compact-utf16"))]
    used: u64,
    #[cfg(feature = "compact-utf16")]
    initial_steps: u64,
    max_scratch_bytes: usize,
    max_memory_bytes: usize,
    reserved_scratch_bytes: usize,
    reserved_memory_bytes: usize,
    exhaustion: Option<MatchLimitError>,
}

#[cfg(feature = "bounded-backtracking")]
impl MatchBudget {
    fn new(limits: MatchLimits) -> Self {
        Self {
            remaining: limits.max_steps,
            #[cfg(not(feature = "compact-utf16"))]
            used: 0,
            #[cfg(feature = "compact-utf16")]
            initial_steps: limits.max_steps,
            max_scratch_bytes: limits.max_backtrack_bytes.min(limits.max_memory_bytes),
            max_memory_bytes: limits.max_memory_bytes,
            reserved_scratch_bytes: 0,
            reserved_memory_bytes: 0,
            exhaustion: None,
        }
    }

    /// Safe bound for a loop whose matcher cannot consume budget or allocate
    /// backtracking state. The caller charges only iterations actually tried.
    #[cfg(feature = "compact-utf16")]
    #[inline(always)]
    fn loop_allowance(&self, requested: usize) -> usize {
        if self.exhaustion.is_some() {
            0
        } else {
            (requested as u64).min(self.remaining) as usize
        }
    }

    #[inline(always)]
    fn consume(&mut self, n: usize) -> bool {
        if self.exhaustion.is_some() {
            return false;
        }
        let n = n as u64;
        if n > self.remaining {
            self.exhaustion = Some(MatchLimitError::Steps);
            return false;
        }
        self.remaining -= n;
        #[cfg(not(feature = "compact-utf16"))]
        {
            self.used = self.used.saturating_add(n);
        }
        true
    }

    #[inline(always)]
    fn can_reserve_total(&mut self, bytes: usize) -> bool {
        if self.exhaustion.is_some()
            || bytes
                > self
                    .max_memory_bytes
                    .saturating_sub(self.reserved_memory_bytes)
        {
            self.exhaustion
                .get_or_insert(MatchLimitError::BacktrackMemory);
            return false;
        }
        true
    }

    #[inline(always)]
    fn can_reserve_scratch(&mut self, bytes: usize) -> bool {
        if bytes
            > self
                .max_scratch_bytes
                .saturating_sub(self.reserved_scratch_bytes)
        {
            self.exhaustion
                .get_or_insert(MatchLimitError::BacktrackMemory);
            return false;
        }
        self.can_reserve_total(bytes)
    }

    #[inline(always)]
    fn reserve_scratch(&mut self, bytes: usize) {
        self.reserved_scratch_bytes += bytes;
        self.reserved_memory_bytes += bytes;
    }

    #[inline]
    fn release_scratch_capacity(&mut self, bytes: usize) {
        self.reserved_scratch_bytes = self.reserved_scratch_bytes.saturating_sub(bytes);
        self.reserved_memory_bytes = self.reserved_memory_bytes.saturating_sub(bytes);
    }

    #[inline]
    fn allocation_failed(&mut self) {
        self.exhaustion
            .get_or_insert(MatchLimitError::BacktrackMemory);
    }

    fn try_vec_with_capacity_impl<T>(&mut self, capacity: usize, scratch: bool) -> Option<Vec<T>> {
        let element_bytes = core::mem::size_of::<T>();
        let Some(requested) = capacity.checked_mul(element_bytes) else {
            self.allocation_failed();
            return None;
        };
        let can_reserve = if scratch {
            self.can_reserve_scratch(requested)
        } else {
            self.can_reserve_total(requested)
        };
        if !can_reserve {
            return None;
        }
        let mut values = Vec::new();
        if values.try_reserve_exact(capacity).is_err() {
            self.allocation_failed();
            return None;
        }
        let actual = values.capacity().checked_mul(element_bytes);
        let Some(actual) = actual else {
            self.allocation_failed();
            return None;
        };
        let can_reserve = if scratch {
            self.can_reserve_scratch(actual)
        } else {
            self.can_reserve_total(actual)
        };
        if !can_reserve {
            return None;
        }
        if scratch {
            self.reserve_scratch(actual);
        } else {
            self.reserved_memory_bytes += actual;
        }
        Some(values)
    }

    fn try_vec_with_capacity<T>(&mut self, capacity: usize) -> Option<Vec<T>> {
        self.try_vec_with_capacity_impl(capacity, true)
    }

    fn try_capture_vec_with_capacity<T>(&mut self, capacity: usize) -> Option<Vec<T>> {
        self.try_vec_with_capacity_impl(capacity, false)
    }

    fn try_vec_filled<T: Clone>(&mut self, len: usize, value: T) -> Option<Vec<T>> {
        let mut values = self.try_vec_with_capacity(len)?;
        values.resize(len, value);
        Some(values)
    }

    #[inline]
    fn usage(&self) -> MatchUsage {
        MatchUsage {
            #[cfg(not(feature = "compact-utf16"))]
            steps: self.used,
            // remaining only decreases after n <= remaining. Its difference
            // from the initial allowance is exactly the old accumulated usage.
            #[cfg(feature = "compact-utf16")]
            steps: self.initial_steps - self.remaining,
            exhaustion: self.exhaustion,
        }
    }

    #[inline(always)]
    fn exhausted(&self) -> bool {
        self.exhaustion.is_some()
    }
}

#[cfg(not(feature = "bounded-backtracking"))]
#[derive(Debug)]
struct MatchBudget;

#[cfg(not(feature = "bounded-backtracking"))]
impl MatchBudget {
    #[inline(always)]
    fn new(_limits: MatchLimits) -> Self {
        Self
    }

    #[cfg(feature = "compact-utf16")]
    #[inline(always)]
    fn loop_allowance(&self, requested: usize) -> usize {
        requested
    }

    #[inline(always)]
    fn consume(&mut self, _n: usize) -> bool {
        true
    }

    #[inline]
    fn usage(&self) -> MatchUsage {
        MatchUsage::UNMETERED
    }

    #[inline(always)]
    fn exhausted(&self) -> bool {
        false
    }
}

// Bounded exec calls build a fresh matcher on each search. Keep common
// capture sets in that matcher, retaining the same logical scratch charge.
#[cfg(feature = "bounded-backtracking")]
const INLINE_GROUPS: usize = 4;

#[cfg(feature = "bounded-backtracking")]
#[derive(Debug, Default)]
enum CaptureStorage<P: PositionType> {
    #[default]
    Empty,
    Inline { len: usize, slots: [GroupData<P>; INLINE_GROUPS] },
    Heap(Vec<GroupData<P>>),
}

#[cfg(feature = "bounded-backtracking")]
impl<P: PositionType> CaptureStorage<P> {
    #[inline]
    fn is_empty(&self) -> bool {
        // A matcher never changes its capture count after initialization.
        matches!(self, Self::Empty)
    }
}

#[cfg(feature = "bounded-backtracking")]
impl<P: PositionType> core::ops::Deref for CaptureStorage<P> {
    type Target = [GroupData<P>];

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Empty => &[],
            Self::Inline { len, slots } => &slots[..*len],
            Self::Heap(v) => v,
        }
    }
}

#[cfg(feature = "bounded-backtracking")]
impl<P: PositionType> core::ops::DerefMut for CaptureStorage<P> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Empty => &mut [],
            Self::Inline { len, slots } => &mut slots[..*len],
            Self::Heap(v) => v,
        }
    }
}

#[cfg(not(feature = "bounded-backtracking"))]
type CaptureStorage<P> = Vec<GroupData<P>>;

#[cfg(all(test, feature = "bounded-backtracking"))]
#[test]
fn capture_storage_respects_exact_scratch_budget() {
    use crate::position::IndexPosition;

    for n in [1, INLINE_GROUPS, INLINE_GROUPS + 1] {
        let bytes = n * core::mem::size_of::<GroupData<IndexPosition<'_>>>();
        for cap in [bytes - 1, bytes] {
            let mut budget = MatchBudget::new(MatchLimits {
                max_backtrack_bytes: cap,
                ..MatchLimits::SANDBOX
            });
            let mut state = State { loops: Vec::new(), groups: CaptureStorage::Empty };
            let ok = ensure_state_cold_pos(&mut state, &mut budget, IndexPosition::new(0), 0, n);
            assert_eq!(ok, cap == bytes);
            if ok {
                assert_eq!(budget.reserved_scratch_bytes, bytes);
                assert_eq!(budget.reserved_memory_bytes, bytes);
                assert_eq!(state.groups.len(), n);
                assert_eq!(matches!(state.groups, CaptureStorage::Inline { .. }), n <= INLINE_GROUPS);
            } else {
                assert_eq!(budget.exhaustion, Some(MatchLimitError::BacktrackMemory));
                assert!(state.groups.is_empty());
            }
        }
    }
}

#[derive(Debug, Default)]
struct State<Position: PositionType> {
    loops: Vec<LoopData<Position>>,
    groups: CaptureStorage<Position>,
}

enum SuffixSearch<Position> {
    Found {
        candidate: Position,
        /// If this candidate fails, every other possible start using the same
        /// delimiter fails too. Resume at delimiter+1 to retain overlaps.
        /// None at the end of the input, where ordinary advance terminates.
        fail_resume: Option<Position>,
    },
    Exhausted,
    /// The bounded proof became ambiguous. Retry the incumbent search from the
    /// caller's original position; do not advance past any untested start.
    Fallback,
}

#[cfg(feature = "bounded-backtracking")]
#[cold]
#[inline(never)]
fn grow_backtrack_vec<Pos: PositionType>(
    bts: &mut Vec<BacktrackInsn<Pos>>,
    budget: &mut MatchBudget,
) -> bool {
    let bytes = core::mem::size_of::<BacktrackInsn<Pos>>();
    let old_capacity = bts.capacity();
    let available_bytes = budget
        .max_scratch_bytes
        .saturating_sub(budget.reserved_scratch_bytes)
        .min(
            budget
                .max_memory_bytes
                .saturating_sub(budget.reserved_memory_bytes),
        );
    let available_entries = available_bytes / bytes.max(1);
    let grow_by = if old_capacity == 0 {
        4.min(available_entries)
    } else {
        old_capacity.min(available_entries)
    };
    if grow_by == 0 {
        budget.allocation_failed();
        return false;
    }
    if !budget.can_reserve_scratch(grow_by.saturating_mul(bytes)) {
        return false;
    }
    // Geometric but hard-capped growth avoids a realloc per push.
    // `try_reserve_exact` converts allocator failure into the same
    // fail-closed resource result rather than aborting the process.
    if bts.try_reserve_exact(grow_by).is_err() {
        budget.allocation_failed();
        return false;
    }
    let capacity_growth = bts.capacity().saturating_sub(old_capacity);
    let allocated_bytes = capacity_growth.saturating_mul(bytes);
    if allocated_bytes
        > budget
            .max_scratch_bytes
            .saturating_sub(budget.reserved_scratch_bytes)
            .min(
                budget
                    .max_memory_bytes
                    .saturating_sub(budget.reserved_memory_bytes),
            )
    {
        // The allocator granted more than `reserve_exact` asked
        // for. We cannot make that allocation disappear without a
        // second allocation, so fail closed and never expose a
        // match. Standard allocators take the exact path here.
        budget.allocation_failed();
        return false;
    }
    budget.reserve_scratch(allocated_bytes);
    true
}

// Inline at the shared loop and group helpers so they can write their
// known backtrack variant directly, without copying the largest variant.
#[inline(always)]
fn push_backtrack_pos<Pos: PositionType>(
    bts: &mut Vec<BacktrackInsn<Pos>>,
    budget: &mut MatchBudget,
    bt: BacktrackInsn<Pos>,
) -> bool {
    #[cfg(not(feature = "bounded-backtracking"))]
    let _ = budget;
    #[cfg(feature = "bounded-backtracking")]
    if bts.len() == bts.capacity() && !grow_backtrack_vec(bts, budget) {
        return false;
    }
    bts.push(bt);
    true
}

#[cold]
#[cfg_attr(feature = "compact-utf16", inline(never))]
fn ensure_state_cold_pos<Pos: PositionType>(
    s: &mut State<Pos>,
    budget: &mut MatchBudget,
    entry: Pos,
    need_loops: usize,
    need_groups: usize,
) -> bool {
    #[cfg(feature = "bounded-backtracking")]
    {
        if !budget.consume(need_loops.saturating_add(need_groups)) {
            return false;
        }
        if need_loops > 0 && s.loops.is_empty() {
            let Some(v) = budget.try_vec_filled(need_loops, LoopData::new(entry)) else {
                return false;
            };
            s.loops = v;
        }
        if need_groups > 0 && s.groups.is_empty() {
            s.groups = if need_groups <= INLINE_GROUPS {
                let bytes = need_groups * core::mem::size_of::<GroupData<Pos>>();
                if !budget.can_reserve_scratch(bytes) {
                    return false;
                }
                budget.reserve_scratch(bytes);
                CaptureStorage::Inline {
                    len: need_groups,
                    slots: [GroupData::new(); INLINE_GROUPS],
                }
            } else {
                let Some(v) = budget.try_vec_filled(need_groups, GroupData::new()) else {
                    return false;
                };
                CaptureStorage::Heap(v)
            };
        }
        true
    }
    #[cfg(not(feature = "bounded-backtracking"))]
    {
        let _ = budget;
        if need_loops > 0 && s.loops.is_empty() {
            s.loops.reserve_exact(need_loops);
            s.loops.resize(need_loops, LoopData::new(entry));
        }
        if need_groups > 0 && s.groups.is_empty() {
            s.groups.reserve_exact(need_groups);
            s.groups.resize(need_groups, GroupData::new());
        }
        true
    }
}

#[cfg_attr(feature = "compact-utf16", inline(never))]
fn run_loop_pos<Pos: PositionType>(
    bts: &mut Vec<BacktrackInsn<Pos>>,
    s: &mut State<Pos>,
    budget: &mut MatchBudget,
    loop_fields: &LoopFields,
    pos: Pos,
    ip: IP,
) -> Option<IP> {
    let slot = &mut s.loops[loop_fields.loop_id as usize];
    let loop_data = *slot;
    let iteration = loop_data.iters;

    let do_taken = iteration < loop_fields.max_iters;
    let do_not_taken = iteration >= loop_fields.min_iters;

    let loop_taken_ip = ip + 1;
    let loop_not_taken_ip = loop_fields.exit as IP;

    // If we have looped more than the minimum number of iterations, reject empty
    // matches. ES6 21.2.2.5.1 Note 4: "once the minimum number of
    // repetitions has been satisfied, any more expansions of Atom that match the
    // empty character sequence are not considered for further repetitions."
    if loop_data.entry == pos && iteration > loop_fields.min_iters {
        return None;
    }

    match (do_taken, do_not_taken) {
        (false, false) => None,
        (false, true) => Some(loop_not_taken_ip),
        (true, true) if !loop_fields.greedy => {
            // Both arms are viable; backtrack into the loop.
            let orig_pos = loop_data.entry;
            let mut pushed_data = loop_data;
            pushed_data.entry = pos;
            if !push_backtrack_pos(
                bts,
                budget,
                BacktrackInsn::EnterNonGreedyLoop {
                    ip,
                    orig_pos,
                    data: pushed_data,
                },
            ) {
                return None;
            }
            slot.entry = pos;
            Some(loop_not_taken_ip)
        }
        (true, _) => {
            // Mandatory and greedy iterations share the same state save.
            // When an exit is possible, put it below the undo record.
            if do_not_taken
                && !push_backtrack_pos(
                    bts,
                    budget,
                    BacktrackInsn::SetPosition {
                        ip: loop_not_taken_ip,
                        pos,
                    },
                )
            {
                return None;
            }
            if !push_backtrack_pos(
                bts,
                budget,
                BacktrackInsn::SetLoopData {
                    id: loop_fields.loop_id,
                    data: loop_data,
                },
            ) {
                return None;
            }
            slot.iters = iteration + 1;
            slot.entry = pos;
            Some(loop_taken_ip)
        }
    }
}

#[cfg_attr(feature = "compact-utf16", inline(never))]
#[cfg_attr(not(feature = "compact-utf16"), inline(always))]
fn enter_group_pos<Pos: PositionType>(
    bts: &mut Vec<BacktrackInsn<Pos>>,
    s: &mut State<Pos>,
    budget: &mut MatchBudget,
    cg_idx: CaptureGroupID,
    pos: Pos,
    forward: bool,
) -> bool {
    let cg = &mut s.groups[cg_idx as usize];
    if !push_backtrack_pos(
        bts,
        budget,
        BacktrackInsn::SetCaptureGroup {
            id: cg_idx,
            data: *cg,
        },
    ) {
        return false;
    }
    if forward {
        cg.start = Some(pos);
        debug_assert!(
            cg.end.is_none(),
            "Should not have already exited capture group we are entering"
        )
    } else {
        cg.end = Some(pos);
        debug_assert!(
            cg.start.is_none(),
            "Should not have already exited capture group we are entering"
        )
    }
    true
}

#[derive(Debug)]
pub(crate) struct MatchAttempter<'a, Input: InputIndexer> {
    re: &'a CompiledRegex,
    bts: Vec<BacktrackInsn<Input::Position>>,
    s: State<Input::Position>,
    // PATCH (see possessify.rs): end of the maximal run consumed by the
    // pattern's first-atom possessive unbounded loop during the current
    // attempt. When the attempt fails, no match starts inside that run, so
    // the search may resume here instead of at start+1.
    skip_hint: Option<Input::Position>,
    budget: MatchBudget,
}

impl<'a, Input: InputIndexer> MatchAttempter<'a, Input> {
    // PATCH (see FORK.md, "Searches build their executor in place"): these
    // constructors and the executor's are inlined. Out of line, each
    // returned its ~100-byte value through a stack temporary, which the
    // caller copied on with 16-byte loads over the callee's 8-byte stores:
    // a store-forwarding stall on every search. Inlining only these two
    // moved the copy up a level and was slower; all of them: 5.7% fewer
    // cycles for a one-character `re.test(ch)`, 1% for expr-compiler.
    #[inline(always)]
    pub(crate) fn new(re: &'a CompiledRegex, entry: Input::Position) -> Self {
        #[cfg(feature = "bounded-backtracking")]
        let limits = MatchLimits::SANDBOX;
        #[cfg(not(feature = "bounded-backtracking"))]
        let limits = MatchLimits::UNLIMITED;
        Self::new_with_limits(re, entry, limits)
    }

    #[inline(always)]
    pub(crate) fn new_with_limits(
        re: &'a CompiledRegex,
        _entry: Input::Position,
        limits: MatchLimits,
    ) -> Self {
        Self {
            re,
            bts: Vec::new(),
            s: State {
                loops: Vec::new(),
                groups: Default::default(),
            },
            skip_hint: None,
            budget: MatchBudget::new(limits),
        }
    }

    /// Lazily allocate the interpreter's loop/group state vectors on first
    /// interpreter entry so `rx-jit` hits and fast-rejected attempts allocate
    /// nothing.
    #[inline(always)]
    fn ensure_state(&mut self, entry: Input::Position) -> bool {
        let need_loops = self.re.loops as usize;
        let need_groups = self.re.groups as usize;
        if (need_loops == 0 || !self.s.loops.is_empty())
            && (need_groups == 0 || !self.s.groups.is_empty())
        {
            return true;
        }
        self.ensure_state_cold(entry, need_loops, need_groups)
    }

    #[cold]
    fn ensure_state_cold(
        &mut self,
        entry: Input::Position,
        need_loops: usize,
        need_groups: usize,
    ) -> bool {
        ensure_state_cold_pos(&mut self.s, &mut self.budget, entry, need_loops, need_groups)
    }

    #[inline]
    fn match_usage(&self) -> MatchUsage {
        self.budget.usage()
    }

    #[inline(always)]
    fn push_backtrack(&mut self, bt: BacktrackInsn<Input::Position>) -> bool {
        Self::push_backtrack_parts(&mut self.bts, &mut self.budget, bt)
    }

    #[cfg_attr(feature = "compact-utf16", inline(never))]
    #[cfg_attr(not(feature = "compact-utf16"), inline(always))]
    fn push_backtrack_parts(
        bts: &mut Vec<BacktrackInsn<Input::Position>>,
        budget: &mut MatchBudget,
        bt: BacktrackInsn<Input::Position>,
    ) -> bool {
        push_backtrack_pos(bts, budget, bt)
    }

    #[inline(always)]
    fn pop_backtrack(&mut self) {
        // Note we never pop the last instruction so this will never be empty.
        debug_assert!(!self.bts.is_empty());
        #[cfg(feature = "prohibit-unsafe")]
        {
            self.bts.pop();
        }
        #[cfg(not(feature = "prohibit-unsafe"))]
        {
            unsafe { self.bts.set_len(self.bts.len() - 1) }
        }
    }

    #[inline]
    fn truncate_backtrack(&mut self, len: usize) {
        self.bts.truncate(len);
    }

    #[inline(always)]
    fn run_loop(
        &mut self,
        loop_fields: &'a LoopFields,
        pos: Input::Position,
        ip: IP,
    ) -> Option<IP> {
        run_loop_pos(&mut self.bts, &mut self.s, &mut self.budget, loop_fields, pos, ip)
    }

    // Single-character matchers cannot re-enter the budget or allocate a
    // backtrack frame. Bound the loop before running it and charge attempts in
    // one operation, including a final failed match. No over-budget character
    // is inspected; hitting the allowance is not exhaustion until another
    // attempt would have been made by the scalar loop.
    #[cfg(feature = "compact-utf16")]
    #[inline(never)]
    fn scan_scm_loop<Dir: Direction, Scm: SingleCharMatcher<Input, Dir>>(
        input: &Input,
        pos: Input::Position,
        limit: usize,
        dir: Dir,
        matcher: &Scm,
        budget: &mut MatchBudget,
    ) -> Option<(Input::Position, bool)> {
        if limit == 0 {
            return Some((pos, true));
        }
        let allowed = budget.loop_allowance(limit);
        let (pos, matched) = matcher.scan(input, dir, pos, allowed);
        if matched < allowed {
            return budget.consume(matched + 1).then_some((pos, false));
        }
        if !budget.consume(allowed) {
            return None;
        }
        if allowed < limit {
            // The next scalar iteration would fail its consume(1), before
            // invoking the matcher. Preserve that exact exhaustion boundary.
            let consumed = budget.consume(1);
            debug_assert!(!consumed);
            return None;
        }
        Some((pos, true))
    }

    // Drive the loop up to max times and return its mandatory/optional bounds.
    #[cfg(feature = "compact-utf16")]
    #[inline(always)]
    fn run_scm_loop_impl<Dir: Direction, Scm: SingleCharMatcher<Input, Dir>>(
        input: &Input,
        mut pos: Input::Position,
        min: usize,
        max: usize,
        dir: Dir,
        matcher: Scm,
        budget: &mut MatchBudget,
    ) -> Option<(Input::Position, Input::Position)> {
        debug_assert!(min <= max, "min should be <= max");
        // Avoid scanner calls for the common zero/one mandatory characters.
        // A zero-iteration phase must not inspect an exhausted budget.
        let min_pos = match min {
            0 => pos,
            1 => {
                if !budget.consume(1) || !matcher.matches(input, dir, &mut pos) {
                    return None;
                }
                pos
            }
            _ => {
                let (pos, matched) = Self::scan_scm_loop(input, pos, min, dir, &matcher, budget)?;
                if !matched {
                    return None;
                }
                pos
            }
        };
        if min == max {
            return Some((min_pos, min_pos));
        }
        let (max_pos, _) = Self::scan_scm_loop(input, min_pos, max - min, dir, &matcher, budget)?;
        Some((min_pos, max_pos))
    }

    // Drive the loop up to \p max times.
    // \return the position (min, max), or None on failure.
    #[cfg(not(feature = "compact-utf16"))]
    #[inline(always)]
    fn run_scm_loop_impl<Dir: Direction, Scm: SingleCharMatcher<Input, Dir>>(
        input: &Input,
        mut pos: Input::Position,
        min: usize,
        max: usize,
        dir: Dir,
        matcher: Scm,
        budget: &mut MatchBudget,
    ) -> Option<(Input::Position, Input::Position)> {
        debug_assert!(min <= max, "min should be <= max");
        // Drive the iteration min times.
        // That tells us the min position.
        for _ in 0..min {
            if !budget.consume(1) {
                return None;
            }
            if !matcher.matches(input, dir, &mut pos) {
                return None;
            }
        }
        let min_pos = pos;

        // Drive it up to the max.
        for _ in 0..(max - min) {
            if !budget.consume(1) {
                return None;
            }
            let saved = pos;
            if !matcher.matches(input, dir, &mut pos) {
                pos = saved;
                break;
            }
        }
        let max_pos = pos;
        Some((min_pos, max_pos))
    }

    // Helper function to extract the duplicated match blocks that handle different instruction types
    // with different matcher functions. This significantly reduces code duplication and compile times.
    fn with_scm_loop_impl<Dir: Direction>(
        re: &CompiledRegex,
        input: &Input,
        pos: Input::Position,
        bounds: (usize, usize),
        dir: Dir,
        ip: IP,
        budget: &mut MatchBudget,
    ) -> Option<(Input::Position, Input::Position)> {
        let (min, max) = bounds;
        // Keep a single scanner and budget check per input. Dyn::scan
        // specializes only the inner character loop for common classes.
        #[cfg(feature = "compact-utf16")]
        {
            let insn = re.insns.iat(ip + 1);
            if let &Insn::Char(c) | &Insn::CharICase(c) = insn {
                <<Input as InputIndexer>::Element as ElementType>::try_from(c)?;
            }
            let matcher = scm::Dyn { re, insn };
            // The ASCII twin advances one byte per class match. Discover the
            // whole run with one allowance and derive the minimum position
            // from the byte count. Do not infer widths for UTF-8 or UTF-16.
            if Input::ASCII_ELEMENTS
                && Dir::FORWARD
                && min != 0
                && max > min
                && matches!(
                    insn,
                    Insn::AsciiBracket(_) | Insn::Bracket(_) | Insn::CharSet(_)
                )
            {
                let (end, _) = Self::scan_scm_loop(input, pos, max, dir, &matcher, budget)?;
                if end - pos < min {
                    return None;
                }
                return Some((pos + min, end));
            }
            Self::run_scm_loop_impl(input, pos, min, max, dir, matcher, budget)
        }
        #[cfg(not(feature = "compact-utf16"))]
        match re.insns.iat(ip + 1) {
            &Insn::Char(c) => {
                let c = <<Input as InputIndexer>::Element as ElementType>::try_from(c)?;
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::Char { c }, budget)
            }
            &Insn::CharICase(c) => {
                let c = <<Input as InputIndexer>::Element as ElementType>::try_from(c)?;
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::CharICase { c }, budget)
            }
            &Insn::Bracket(idx) => {
                let bc = &re.brackets[idx];
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::Bracket { bc }, budget)
            }
            Insn::AsciiBracket(bitmap) => Self::run_scm_loop_impl(
                input,
                pos,
                min,
                max,
                dir,
                scm::MatchByteSet { bytes: bitmap },
                budget,
            ),
            Insn::MatchAny => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::MatchAny::new(), budget)
            }
            Insn::MatchAnyExceptLineTerminator => Self::run_scm_loop_impl(
                input,
                pos,
                min,
                max,
                dir,
                scm::MatchAnyExceptLineTerminator::new(),
                budget,
            ),
            Insn::CharSet(chars) => {
                Self::run_scm_loop_impl(input, pos, min, max, dir, scm::CharSet { chars }, budget)
            }
            &Insn::ByteSet2(bytes) => Self::run_scm_loop_impl(
                input,
                pos,
                min,
                max,
                dir,
                scm::MatchByteArraySet(bytes),
                budget,
            ),
            &Insn::ByteSet3(bytes) => Self::run_scm_loop_impl(
                input,
                pos,
                min,
                max,
                dir,
                scm::MatchByteArraySet(bytes),
                budget,
            ),
            &Insn::ByteSet4(bytes) => Self::run_scm_loop_impl(
                input,
                pos,
                min,
                max,
                dir,
                scm::MatchByteArraySet(bytes),
                budget,
            ),
            Insn::ByteSeq(seq) => Self::run_scm_loop_impl(
                input,
                pos,
                min,
                max,
                dir,
                scm::MatchByteSeq(seq.bytes()),
                budget,
            ),
            // No instruction in the message: formatting one here was the only
            // thing that kept `Insn`'s derived `Debug`, and every type it
            // reaches, in a release module (about 22 KB of WebAssembly).
            _ => {
                unreachable!("Missing SCM");
            }
        }
    }

    /// The body of the right-to-left one-character loop at `ip`, tested
    /// through `scm::Dyn`: one instance of the loop machinery serves every
    /// body type, where the forward direction keeps one per type. A body
    /// character the input's element type cannot hold fails the loop before
    /// it runs, as `with_scm_loop_impl` does going forward.
    fn back_loop_body(&self, ip: IP) -> Option<scm::Dyn<'a>> {
        let re: &'a CompiledRegex = self.re;
        let body = match re.insns.iat(ip + 1) {
            Insn::Back(inner) => &**inner,
            body => body,
        };
        if let &Insn::Char(c) | &Insn::CharICase(c) = body {
            <<Input as InputIndexer>::Element as ElementType>::try_from(c)?;
        }
        Some(scm::Dyn { re, insn: body })
    }

    /// One more iteration of the lazy one-character loop at `ip`, from `at`:
    /// one step, and its body tested there, through the same loop machinery
    /// as the loop's minimum. \return the position after it, or Some(None) if
    /// the body does not match; None when the budget is spent.
    fn lazy_step<Dir: Direction>(
        &mut self,
        input: &Input,
        dir: Dir,
        ip: IP,
        at: Input::Position,
    ) -> Option<Option<Input::Position>> {
        let one = if Dir::FORWARD {
            Self::with_scm_loop_impl(self.re, input, at, (1, 1), dir, ip, &mut self.budget)
        } else {
            let body = self.back_loop_body(ip)?;
            Self::run_scm_loop_impl(input, at, 1, 1, dir, body, &mut self.budget)
        };
        if self.budget.exhausted() {
            return None;
        }
        Some(one.map(|(next, _)| next))
    }

    // Given that ip points at a loop whose body matches exactly one character, run
    // a "single character loop". The big idea here is that we don't need to save
    // our position every iteration: we know that our loop body matches a single
    // character so we can backtrack by matching a character backwards.
    // \return the next IP, or None if the loop failed.
    #[allow(clippy::too_many_arguments)]
    fn run_scm_loop<Dir: Direction>(
        &mut self,
        input: &Input,
        dir: Dir,
        pos: &mut Input::Position,
        min: usize,
        max: usize,
        ip: IP,
        greedy: bool,
        possessive: bool,
    ) -> Option<IP> {
        let continuation = ip + 2;
        if !greedy {
            // A lazy loop takes its minimum now, and one more iteration each
            // time the matcher backtracks into it (NonGreedyLoop1Char): the
            // run beyond the minimum is read only as far as the match needs,
            // where it used to be scanned to its end on every entry, which
            // made `(.*?)` quadratic in the distance to a line terminator.
            let min_pos = if Dir::FORWARD {
                Self::with_scm_loop_impl(
                    self.re,
                    input,
                    *pos,
                    (min, min),
                    dir,
                    ip,
                    &mut self.budget,
                )?
                .0
            } else {
                let body = self.back_loop_body(ip)?;
                Self::run_scm_loop_impl(input, *pos, min, min, dir, body, &mut self.budget)?.0
            };
            // No entry if the loop cannot take another iteration here.
            if min < max && self.lazy_step(input, dir, ip, min_pos)?.is_some() {
                let (loop_ip, pos, remaining) = (ip, min_pos, max - min);
                let bti = if Dir::FORWARD {
                    BacktrackInsn::NonGreedyLoop1Char {
                        loop_ip,
                        pos,
                        remaining,
                    }
                } else {
                    BacktrackInsn::NonGreedyLoop1CharBack {
                        loop_ip,
                        pos,
                        remaining,
                    }
                };
                if !self.push_backtrack(bti) {
                    return None;
                }
            }
            *pos = min_pos;
            return Some(continuation);
        }
        let (min_pos, max_pos) = if Dir::FORWARD {
            Self::with_scm_loop_impl(self.re, input, *pos, (min, max), dir, ip, &mut self.budget)?
        } else {
            let body = self.back_loop_body(ip)?;
            Self::run_scm_loop_impl(input, *pos, min, max, dir, body, &mut self.budget)?
        };

        debug_assert!(
            if Dir::FORWARD {
                min_pos <= max_pos
            } else {
                min_pos >= max_pos
            },
            "min should be <= (>=) max if cursor is tracking forwards (backwards)"
        );

        // PATCH (see possessify.rs): a possessive greedy loop's backtrack
        // entry is provably dead — every retry re-tests a disjoint follow at
        // a position holding a loop-class character — so skip the push. If
        // this loop is also the pattern's first atom and unbounded, record
        // the run end: a failed attempt then proves no match starts inside
        // the run (the Phase 2 argument), letting the search skip it.
        if greedy && possessive {
            if min_pos != max_pos {
                rxstat!(POSSESSIVE_ELIDED);
            }
            if Dir::FORWARD && self.re.skip_hint_ip == Some(ip as u32) {
                self.skip_hint = Some(max_pos);
            }
            *pos = max_pos;
            return Some(continuation);
        }
        if min_pos != max_pos {
            // Backtracking is possible.
            rxstat!(GREEDY1_PUSHES);
            let (min, max) = (min_pos, max_pos);
            let bti = if Dir::FORWARD {
                BacktrackInsn::GreedyLoop1Char {
                    continuation,
                    min,
                    max,
                }
            } else {
                BacktrackInsn::GreedyLoop1CharBack {
                    continuation,
                    min,
                    max,
                }
            };
            if !self.push_backtrack(bti) {
                return None;
            }
        }

        *pos = max_pos;
        Some(continuation)
    }

    // Run a lookaround instruction's body, from `ip`. A lookbehind's body is
    // made of right-to-left instructions (`Insn::Back`), so the body says
    // which way it runs. The half-open range start_group..end_group is the
    // range of contained capture groups.
    // \return whether we matched and negate was false, or did not match but negate
    // is true.
    fn run_lookaround(
        &mut self,
        input: &Input,
        ip: IP,
        pos: Input::Position,
        start_group: CaptureGroupID,
        end_group: CaptureGroupID,
        negate: bool,
    ) -> bool {
        // A literal assertion cannot push alternatives or change a group.
        // Its second step is either Goal or the empty-stack probe on a miss.
        // Charge separately to preserve exhaustion with one step remaining.
        #[cfg(feature = "compact-utf16")]
        if Input::ASCII_ELEMENTS
            && start_group == end_group
            && matches!(self.re.insns.get(ip + 1), Some(Insn::Goal))
        {
            let (body, backward) = match self.re.insns.iat(ip) {
                Insn::Back(inner) => (inner.as_ref(), true),
                body => (body, false),
            };
            if let Insn::ByteSeq(seq) = body {
                if !self.budget.consume(1) {
                    return false;
                }
                let mut probe = pos;
                let matched = if backward {
                    input.match_bytes(Backward, &mut probe, seq.bytes())
                } else {
                    input.match_bytes(Forward, &mut probe, seq.bytes())
                };
                return self.budget.consume(1) && matched != negate;
            }
        }
        #[cfg(not(feature = "bounded-backtracking"))]
        {
            // Copy capture groups, because a failed/inverted assertion restores them.
            let range = (start_group as usize)..(end_group as usize);
            let saved_groups = self.s.groups.iat(range.clone()).to_vec();
            let mut saved_bts = Vec::new();
            core::mem::swap(&mut self.bts, &mut saved_bts);
            let matched = self.try_at_pos(*input, ip, pos).is_some();
            core::mem::swap(&mut self.bts, &mut saved_bts);

            if matched && !negate {
                for (idx, cg) in saved_groups.iter().enumerate() {
                    debug_assert!(idx + (start_group as usize) < MAX_CAPTURE_GROUPS);
                    self.push_backtrack(BacktrackInsn::SetCaptureGroup {
                        id: (idx as CaptureGroupID) + start_group,
                        data: *cg,
                    });
                }
            } else {
                self.s.groups.splice(range, saved_groups);
            }
            matched != negate
        }
        #[cfg(feature = "bounded-backtracking")]
        {
            let range = (start_group as usize)..(end_group as usize);
            if !self.budget.consume(range.len()) {
                return false;
            }
            let Some(mut saved_groups) = self.budget.try_vec_with_capacity(range.len()) else {
                return false;
            };
            saved_groups.extend_from_slice(self.s.groups.iat(range.clone()));
            let saved_group_bytes = saved_groups
                .capacity()
                .saturating_mul(core::mem::size_of::<GroupData<Input::Position>>());

            // Every nested assertion owns a separate explicit stack while the
            // outer stack remains live. Both capacities stay charged.
            let mut saved_bts = Vec::new();
            core::mem::swap(&mut self.bts, &mut saved_bts);

            let matched = self.try_at_pos(*input, ip, pos).is_some();
            core::mem::swap(&mut self.bts, &mut saved_bts);
            let inner_bytes = saved_bts
                .capacity()
                .saturating_mul(core::mem::size_of::<BacktrackInsn<Input::Position>>());
            drop(saved_bts);
            self.budget.release_scratch_capacity(inner_bytes);

            let mut restoration_ok = true;
            if matched && !negate {
                for (idx, cg) in saved_groups.iter().enumerate() {
                    debug_assert!(idx + (start_group as usize) < MAX_CAPTURE_GROUPS);
                    if !self.push_backtrack(BacktrackInsn::SetCaptureGroup {
                        id: (idx as CaptureGroupID) + start_group,
                        data: *cg,
                    }) {
                        restoration_ok = false;
                        break;
                    }
                }
            } else {
                self.s.groups[range].copy_from_slice(&saved_groups);
            }
            drop(saved_groups);
            self.budget.release_scratch_capacity(saved_group_bytes);
            restoration_ok && matched != negate
        }
    }

    /// After one successful lazy retry, an intervening byte that cannot
    /// start the following literal necessarily costs three steps: a failed
    /// literal, re-entering the top backtrack frame, and advancing the loop.
    /// A closing capture costs one more step. Its end is overwritten by
    /// the next retry before it can be observed. Stop before a candidate,
    /// a rejected line break, or an incomplete retry allowance.
    #[cfg(feature = "compact-utf16")]
    fn skip_lazy_misses(&mut self, ip: IP, rest: &[u8], remaining: usize) -> Option<usize> {
        let (next, cost) = match self.re.insns.iat(ip + 2) {
            Insn::EndCaptureGroup(_) => (self.re.insns.iat(ip + 3), 4),
            next => (next, 3),
        };
        let target = match next {
            Insn::ByteSeq(seq) => seq.bytes()[0],
            &Insn::Char(c) if c <= 127 => c as u8,
            _ => return Some(0),
        };
        let count = remaining.min(rest.len());
        let allowed = self.budget.loop_allowance(count.saturating_mul(cost)) / cost;
        let bytes = &rest[..allowed];
        let skip = match self.re.insns.iat(ip + 1) {
            Insn::ByteSeq(seq) if seq.bytes().len() == 1 && seq.bytes()[0] != target => {
                bytes.iter().position(|&b| b != seq.bytes()[0])
            }
            Insn::MatchAny => memchr::memchr(target, bytes),
            Insn::MatchAnyExceptLineTerminator => {
                bytesearch::find_three(target, b'\n', b'\r', bytes)
            }
            _ => return Some(0),
        }
        .unwrap_or(allowed);
        self.budget.consume(skip * cost).then_some(skip)
    }

    /// Backtrack into the lazy loop entry on top of the stack (`loop_ip`,
    /// stopped at `at` with `remaining` iterations allowed). \return
    /// Some(true) after moving into its next iteration, Some(false) after
    /// popping it, None when the budget is spent.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn lazy_retry<Dir: Direction>(
        &mut self,
        input: &Input,
        dir: Dir,
        loop_ip: IP,
        at: Input::Position,
        remaining: usize,
        ip: &mut IP,
        pos: &mut Input::Position,
    ) -> Option<bool> {
        let next = if remaining == 0 {
            None
        } else {
            self.lazy_step(input, dir, loop_ip, at)?
        };
        let Some(next) = next else {
            self.pop_backtrack();
            return Some(false);
        };
        #[cfg(feature = "compact-utf16")]
        let (next, advance) = if Dir::FORWARD
            && remaining > 1
            && let Some(bytes) = input.ascii_bytes()
        {
            let rest = &bytes[input.pos_to_offset(next)..];
            let skip = self.skip_lazy_misses(loop_ip, rest, remaining - 1)?;
            (next + skip, 1 + skip)
        } else {
            (next, 1)
        };
        #[cfg(not(feature = "compact-utf16"))]
        let advance = 1;
        match self.bts.last_mut() {
            Some(
                BacktrackInsn::NonGreedyLoop1Char { pos, remaining, .. }
                | BacktrackInsn::NonGreedyLoop1CharBack { pos, remaining, .. },
            ) => {
                *pos = next;
                *remaining -= advance;
            }
            _ => rs_unreachable!("lazy loop entry on top of the stack"),
        }
        *pos = next;
        *ip = loop_ip + 2;
        Some(true)
    }

    /// Attempt to backtrack.
    /// \return true if we backtracked, false if we exhaust the backtrack stack.
    fn try_backtrack(&mut self, input: &Input, ip: &mut IP, pos: &mut Input::Position) -> bool {
        loop {
            if !self.budget.consume(1) {
                return false;
            }
            let Some(bt) = self.bts.last_mut() else {
                return false;
            };
            match bt {
                BacktrackInsn::SetPosition {
                    ip: saved_ip,
                    pos: saved_pos,
                } => {
                    *ip = *saved_ip;
                    *pos = *saved_pos;
                    self.pop_backtrack();
                    return true;
                }
                BacktrackInsn::SetLoopData { id, data } => {
                    *self.s.loops.mat(*id as usize) = *data;
                    self.pop_backtrack();
                }
                BacktrackInsn::SetCaptureGroup { id, data } => {
                    *self.s.groups.mat(*id as usize) = *data;
                    self.pop_backtrack();
                }

                &mut BacktrackInsn::EnterNonGreedyLoop {
                    ip: loop_ip,
                    orig_pos,
                    data,
                } => {
                    *ip = loop_ip + 1;
                    *pos = data.entry;
                    let loop_fields = match &self.re.insns.iat(loop_ip) {
                        Insn::EnterLoop(loop_fields) => loop_fields,
                        _ => rs_unreachable!("EnterNonGreedyLoop must point at a loop instruction"),
                    };
                    let loop_data = self.s.loops.mat(loop_fields.loop_id as usize);
                    // Need to restore the position should we backtrack out of the loop (#131).
                    *bt = BacktrackInsn::SetLoopData {
                        id: loop_fields.loop_id,
                        data: LoopData {
                            entry: orig_pos,
                            ..data
                        },
                    };
                    *loop_data = data;
                    let old_loop_data = *loop_data;
                    if !Self::push_backtrack_parts(
                        &mut self.bts,
                        &mut self.budget,
                        BacktrackInsn::SetLoopData {
                            id: loop_fields.loop_id,
                            data: old_loop_data,
                        },
                    ) {
                        return false;
                    }
                    loop_data.iters += 1;
                    loop_data.entry = *pos;
                    return true;
                }

                // The match failed at the max location. If min is equal to max,
                // there is no more backtracking to be done; otherwise move
                // opposite the direction of the cursor.
                //
                // PATCH (FORK.md B8): the cursors are compared by ORDER, and a
                // step that lands past `min` (or finds no position at all)
                // clamps to `min`. The step is surrogate-aware for UTF-16, so
                // when `min` sits inside a surrogate pair (a search started on
                // the trailing half) stepping left from just past the pair
                // jumps over `min`; the equality test never fired and the next
                // step reached `rs_unreachable!` — undefined behaviour in the
                // unchecked build.
                BacktrackInsn::GreedyLoop1Char {
                    continuation,
                    min,
                    max,
                } => {
                    debug_assert!(max >= min, "max should be >= min");
                    if *max <= *min {
                        // We have backtracked this loop as far as possible.
                        self.pop_backtrack();
                        continue;
                    }
                    let newmax = input
                        .next_left_pos(*max)
                        .filter(|p| *p > *min)
                        .unwrap_or(*min);
                    // When a capture is followed by a class, each shorter
                    // prefix ending at an excluded byte must fail. Each
                    // skipped retry costs EndCaptureGroup, Bracket and the
                    // next stack probe, with no other observable effects.
                    #[cfg(feature = "compact-utf16")]
                    let newmax = if let Some(bytes) = input.ascii_bytes()
                        && let [Insn::EndCaptureGroup(group), Insn::Bracket(idx), ..] =
                            &self.re.insns[*continuation..]
                    {
                        let count = *max - *min;
                        let allowed = self.budget.loop_allowance(count.saturating_mul(3)) / 3;
                        let end = input.pos_to_offset(*max);
                        let class = &self.re.brackets[*idx];
                        let skip = bytes[end - allowed..end]
                            .iter()
                            .rev()
                            .position(|&c| matchers::ASCIICharProperties::bracket(class, c))
                            .unwrap_or(allowed);
                        if !self.budget.consume(skip * 3) {
                            return false;
                        }
                        if skip == count {
                            // The last probe pops this loop. Keep the final
                            // capture and failed class cursor as in scalar
                            // execution before unwinding the outer frame.
                            self.s.groups.mat(*group as usize).end = Some(*min);
                            *pos = *min + 1;
                            *ip = *continuation + 1;
                            self.pop_backtrack();
                            continue;
                        }
                        *min + (count - 1 - skip)
                    } else {
                        newmax
                    };
                    *pos = newmax;
                    *max = newmax;
                    *ip = *continuation;
                    rxstat!(GREEDY1_RETRIES);
                    return true;
                }
                // The same, for a loop that ran right to left.
                BacktrackInsn::GreedyLoop1CharBack {
                    continuation,
                    min,
                    max,
                } => {
                    debug_assert!(max <= min, "max should be <= min tracking backwards");
                    if *max >= *min {
                        self.pop_backtrack();
                        continue;
                    }
                    let newmax = input
                        .next_right_pos(*max)
                        .filter(|p| *p < *min)
                        .unwrap_or(*min);
                    *pos = newmax;
                    *max = newmax;
                    *ip = *continuation;
                    rxstat!(GREEDY1_RETRIES);
                    return true;
                }

                // The continuation of a lazy loop failed: take one more
                // iteration where it stopped, if it may and the body matches
                // there, or give the loop up.
                &mut BacktrackInsn::NonGreedyLoop1Char {
                    loop_ip,
                    pos: at,
                    remaining,
                } => match self.lazy_retry(input, Forward, loop_ip, at, remaining, ip, pos) {
                    Some(true) => return true,
                    Some(false) => continue,
                    None => return false,
                },
                &mut BacktrackInsn::NonGreedyLoop1CharBack {
                    loop_ip,
                    pos: at,
                    remaining,
                } => match self.lazy_retry(input, Backward, loop_ip, at, remaining, ip, pos) {
                    Some(true) => return true,
                    Some(false) => continue,
                    None => return false,
                },
            }
        }
    }

    /// Enter capture group `cg_idx` at `pos`: running forward the group
    /// starts there, running backward it ends there. \return false if the
    /// backtrack entry that restores the group could not be pushed.
    #[inline(always)]
    fn enter_group<Dir: Direction>(
        &mut self,
        cg_idx: CaptureGroupID,
        pos: Input::Position,
    ) -> bool {
        enter_group_pos(&mut self.bts, &mut self.s, &mut self.budget, cg_idx, pos, Dir::FORWARD)
    }

    /// Leave capture group `cg_idx` at `pos` (the other end from `enter_group`).
    #[inline(always)]
    fn exit_group<Dir: Direction>(&mut self, cg_idx: CaptureGroupID, pos: Input::Position) {
        let cg = self.s.groups.mat(cg_idx as usize);
        if Dir::FORWARD {
            debug_assert!(cg.start_matched(), "Capture group should have been entered");
            cg.end = Some(pos);
        } else {
            debug_assert!(cg.end_matched(), "Capture group should have been entered");
            cg.start = Some(pos)
        }
    }

    /// A backreference to the first group that participated (a name
    /// shared by groups in distinct alternatives lists them all; at most one
    /// can have participated). A backreference to a group that did not
    /// participate matches the empty string (ES 22.2.2.9). \return whether
    /// it matched, or None when the match budget ran out.
    #[inline(always)]
    fn backref<Dir: Direction>(
        &mut self,
        input: &Input,
        dir: Dir,
        insn: &Insn,
        pos: &mut Input::Position,
    ) -> Option<bool> {
        // Share the budget and comparison paths without turning an ordinary
        // numbered reference into a group search.
        let capture = |&g: &u32| self.s.groups.iat(g as usize).as_range();
        let (range, icase) = match insn {
            Insn::BackRef { group, icase } => (capture(group), *icase),
            Insn::BackRefMulti { groups, icase } => (groups.iter().find_map(capture), *icase),
            _ => unreachable!(),
        };
        // The group may still be open, e.g. /(abc\1)/.
        let Some(range) = range else { return Some(true) };
        if !self.budget.consume(range.end - range.start) {
            return None;
        }
        Some(if icase {
            matchers::backref_icase(input, dir, range, pos)
        } else {
            matchers::backref(input, dir, range, pos)
        })
    }

    /// Run the right-to-left instruction `insn` (the content of `Insn::Back`
    /// at `ip`): a lookbehind's body. Kept out of `try_at_pos` so the forward
    /// loop stays as tight as it was; each instruction still counts as one
    /// step.
    #[inline(never)]
    fn back_step(
        &mut self,
        input: &Input,
        ip: IP,
        insn: &Insn,
        pos: &mut Input::Position,
    ) -> BackStep {
        let dir = Backward;
        let matched = match insn {
            #[cfg(feature = "compact-utf16")]
            Insn::Char(_)
            | Insn::CharICase(_)
            | Insn::CharSet(_)
            | Insn::ByteSet2(_)
            | Insn::ByteSet3(_)
            | Insn::ByteSet4(_)
            | Insn::ByteSeq(_)
            | Insn::AsciiBracket(_)
            | Insn::Bracket(_)
            | Insn::MatchAny
            | Insn::MatchAnyExceptLineTerminator => {
                scm::Dyn { re: self.re, insn }.matches(input, dir, pos)
            }
            #[cfg(not(feature = "compact-utf16"))]
            &Insn::Char(c) => {
                match <<Input as InputIndexer>::Element as ElementType>::try_from(c) {
                    Some(c) => scm::Char { c }.matches(input, dir, pos),
                    None => false,
                }
            }
            #[cfg(not(feature = "compact-utf16"))]
            &Insn::CharICase(c) => {
                match <<Input as InputIndexer>::Element as ElementType>::try_from(c) {
                    Some(c) => scm::CharICase { c }.matches(input, dir, pos),
                    None => false,
                }
            }
            #[cfg(not(feature = "compact-utf16"))]
            Insn::CharSet(chars) => scm::CharSet { chars }.matches(input, dir, pos),
            #[cfg(not(feature = "compact-utf16"))]
            &Insn::ByteSet2(bytes) => scm::MatchByteArraySet(bytes).matches(input, dir, pos),
            #[cfg(not(feature = "compact-utf16"))]
            &Insn::ByteSet3(bytes) => scm::MatchByteArraySet(bytes).matches(input, dir, pos),
            #[cfg(not(feature = "compact-utf16"))]
            &Insn::ByteSet4(bytes) => scm::MatchByteArraySet(bytes).matches(input, dir, pos),
            #[cfg(not(feature = "compact-utf16"))]
            Insn::ByteSeq(seq) => input.match_bytes(dir, pos, seq.bytes()),
            #[cfg(not(feature = "compact-utf16"))]
            Insn::AsciiBracket(bitmap) => {
                scm::MatchByteSet { bytes: bitmap }.matches(input, dir, pos)
            }
            #[cfg(not(feature = "compact-utf16"))]
            &Insn::Bracket(idx) => scm::Bracket {
                bc: &self.re.brackets[idx],
            }
            .matches(input, dir, pos),
            #[cfg(not(feature = "compact-utf16"))]
            Insn::MatchAny => scm::MatchAny::new().matches(input, dir, pos),
            #[cfg(not(feature = "compact-utf16"))]
            Insn::MatchAnyExceptLineTerminator => {
                scm::MatchAnyExceptLineTerminator::new().matches(input, dir, pos)
            }
            &Insn::BeginCaptureGroup(cg_idx) => {
                if !self.enter_group::<Backward>(cg_idx, *pos) {
                    return BackStep::Abort;
                }
                true
            }
            &Insn::EndCaptureGroup(cg_idx) => {
                self.exit_group::<Backward>(cg_idx, *pos);
                true
            }
            Insn::BackRef { .. } | Insn::BackRefMulti { .. } => {
                match self.backref(input, dir, insn, pos) {
                    Some(matched) => matched,
                    None => return BackStep::Abort,
                }
            }
            &Insn::Loop1CharBody {
                min_iters,
                max_iters,
                greedy,
                possessive,
            } => {
                return match self.run_scm_loop(
                    input, dir, pos, min_iters, max_iters, ip, greedy, possessive,
                ) {
                    Some(next_ip) => BackStep::Next(next_ip),
                    None => BackStep::Fail,
                };
            }
            _ => unreachable!("not a right-to-left instruction"),
        };
        if matched {
            BackStep::Next(ip + 1)
        } else {
            BackStep::Fail
        }
    }

    /// Attempt to match at a given IP and position. Instructions run left to
    /// right, except those wrapped in `Insn::Back` (see `back_step`).
    fn try_at_pos(
        &mut self,
        inp: Input,
        mut ip: IP,
        mut pos: Input::Position,
    ) -> Option<Input::Position> {
        let dir = Forward;
        if self.budget.exhausted() || !self.ensure_state(inp.left_end()) {
            return None;
        }
        debug_assert!(
            self.bts.is_empty(),
            "Backtrack stack should start empty"
        );
        // TODO: we are inconsistent about passing Input by reference or value.
        let input = &inp;
        let re = self.re;
        // These are not really loops, they are just labels that we effectively 'goto'
        // to.
        #[allow(clippy::never_loop)]
        'nextinsn: loop {
            if !self.budget.consume(1) {
                self.truncate_backtrack(0);
                return None;
            }
            'backtrack: loop {
                // Helper macro to either increment ip and go to the next insn, or backtrack.
                macro_rules! next_or_bt {
                    ($e:expr) => {
                        if $e {
                            ip += 1;
                            continue 'nextinsn;
                        } else {
                            break 'backtrack;
                        }
                    };
                }

                match re.insns.iat(ip) {
                    #[cfg(feature = "compact-utf16")]
                    insn @ (Insn::CharICase(_)
                    | Insn::CharSet(_)
                    | Insn::ByteSet2(_)
                    | Insn::ByteSet3(_)
                    | Insn::ByteSet4(_)
                    | Insn::MatchAny
                    | Insn::MatchAnyExceptLineTerminator) => {
                        next_or_bt!(scm::Dyn { re, insn }.matches(input, dir, &mut pos))
                    }
                    &Insn::Char(c) => {
                        let m = match <<Input as InputIndexer>::Element as ElementType>::try_from(c)
                        {
                            Some(c) => scm::Char { c }.matches(input, dir, &mut pos),
                            None => false,
                        };
                        next_or_bt!(m);
                    }

                    #[cfg(not(feature = "compact-utf16"))]
                    Insn::CharSet(chars) => {
                        let m = scm::CharSet { chars }.matches(input, dir, &mut pos);
                        next_or_bt!(m);
                    }

                    #[cfg(not(feature = "compact-utf16"))]
                    &Insn::ByteSet2(bytes) => {
                        next_or_bt!(scm::MatchByteArraySet(bytes).matches(input, dir, &mut pos))
                    }
                    #[cfg(not(feature = "compact-utf16"))]
                    &Insn::ByteSet3(bytes) => {
                        next_or_bt!(scm::MatchByteArraySet(bytes).matches(input, dir, &mut pos))
                    }
                    #[cfg(not(feature = "compact-utf16"))]
                    &Insn::ByteSet4(bytes) => {
                        next_or_bt!(scm::MatchByteArraySet(bytes).matches(input, dir, &mut pos))
                    }

                    Insn::ByteSeq(seq) => {
                        next_or_bt!(cursor::try_match_lit(input, dir, &mut pos, seq.bytes()))
                    }

                    #[cfg(not(feature = "compact-utf16"))]
                    &Insn::CharICase(c) => {
                        let m = match <<Input as indexing::InputIndexer>::Element as indexing::ElementType>::try_from(c) {
                            Some(c) => scm::CharICase { c }.matches(input, dir, &mut pos),
                            None => false,
                        };
                        next_or_bt!(m)
                    }

                    Insn::AsciiBracket(bitmap) => next_or_bt!(
                        scm::MatchByteSet { bytes: bitmap }.matches(input, dir, &mut pos)
                    ),

                    &Insn::Bracket(idx) => {
                        next_or_bt!(
                            scm::Bracket {
                                bc: &self.re.brackets[idx]
                            }
                            .matches(input, dir, &mut pos)
                        )
                    }

                    #[cfg(not(feature = "compact-utf16"))]
                    Insn::MatchAny => {
                        next_or_bt!(scm::MatchAny::new().matches(input, dir, &mut pos))
                    }

                    #[cfg(not(feature = "compact-utf16"))]
                    Insn::MatchAnyExceptLineTerminator => {
                        next_or_bt!(
                            scm::MatchAnyExceptLineTerminator::new().matches(input, dir, &mut pos)
                        )
                    }

                    &Insn::WordBoundary { invert } => {
                        // Copy the positions since these destructively move them.
                        let prev_wordchar = input
                            .peek_left(pos)
                            .is_some_and(Input::CharProps::is_word_char);
                        let curr_wordchar = input
                            .peek_right(pos)
                            .is_some_and(Input::CharProps::is_word_char);
                        let is_boundary = prev_wordchar != curr_wordchar;
                        next_or_bt!(is_boundary != invert)
                    }

                    &Insn::WordBoundaryUnicodeICase { invert } => {
                        let prev_wordchar = input
                            .peek_left(pos)
                            .is_some_and(Input::CharProps::is_word_char_unicode_icase);
                        let curr_wordchar = input
                            .peek_right(pos)
                            .is_some_and(Input::CharProps::is_word_char_unicode_icase);
                        let is_boundary = prev_wordchar != curr_wordchar;
                        next_or_bt!(is_boundary != invert)
                    }

                    Insn::StartOfLine { multiline } => {
                        let multiline = *multiline;
                        let matches = match input.peek_left(pos) {
                            None => true,
                            Some(c) if multiline && Input::CharProps::is_line_terminator(c) => true,
                            _ => false,
                        };
                        next_or_bt!(matches)
                    }
                    Insn::EndOfLine { multiline } => {
                        let multiline = *multiline;
                        let matches = match input.peek_right(pos) {
                            None => true, // we're at the right of the string
                            Some(c) if multiline && Input::CharProps::is_line_terminator(c) => true,
                            _ => false,
                        };
                        next_or_bt!(matches)
                    }

                    &Insn::Jump { target } => {
                        ip = target as usize;
                        continue 'nextinsn;
                    }

                    &Insn::BeginCaptureGroup(cg_idx) => {
                        if !self.enter_group::<Forward>(cg_idx, pos) {
                            self.truncate_backtrack(0);
                            return None;
                        }
                        next_or_bt!(true)
                    }

                    &Insn::EndCaptureGroup(cg_idx) => {
                        self.exit_group::<Forward>(cg_idx, pos);
                        next_or_bt!(true)
                    }

                    &Insn::ResetCaptureGroup(cg_idx) => {
                        let old = self.s.groups[cg_idx as usize];
                        if !self.push_backtrack(BacktrackInsn::SetCaptureGroup {
                            id: cg_idx,
                            data: old,
                        }) {
                            self.truncate_backtrack(0);
                            return None;
                        }
                        let cg = self.s.groups.mat(cg_idx as usize);
                        cg.reset();
                        next_or_bt!(true)
                    }

                    insn @ (Insn::BackRef { .. } | Insn::BackRefMulti { .. }) => {
                        match self.backref(input, dir, insn, &mut pos) {
                            Some(matched) => next_or_bt!(matched),
                            None => {
                                self.truncate_backtrack(0);
                                return None;
                            }
                        }
                    }

                    Insn::Back(insn) => match self.back_step(input, ip, insn, &mut pos) {
                        BackStep::Next(next) => {
                            ip = next;
                            continue 'nextinsn;
                        }
                        BackStep::Fail => break 'backtrack,
                        BackStep::Abort => {
                            self.truncate_backtrack(0);
                            return None;
                        }
                    },

                    &(Insn::Lookahead {
                        negate,
                        start_group,
                        end_group,
                        continuation,
                    }
                    | Insn::Lookbehind {
                        negate,
                        start_group,
                        end_group,
                        continuation,
                    }) => {
                        if self.run_lookaround(input, ip + 1, pos, start_group, end_group, negate) {
                            ip = continuation as IP;
                            continue 'nextinsn;
                        } else {
                            break 'backtrack;
                        }
                    }

                    &Insn::Alt { secondary } => {
                        if !push_backtrack_pos(
                            &mut self.bts,
                            &mut self.budget,
                            BacktrackInsn::SetPosition { ip: secondary as IP, pos },
                        ) {
                            self.truncate_backtrack(0);
                            return None;
                        }
                        // Enter a literal-leading alternative directly. Keep
                        // the normal push before charging or testing the
                        // character so both scratch and step limits agree.
                        #[cfg(feature = "compact-utf16")]
                        if !Input::CODE_UNITS_ARE_BYTES
                            && let &Insn::Char(c) = re.insns.iat(ip + 1)
                        {
                            if !self.budget.consume(1) {
                                self.truncate_backtrack(0);
                                return None;
                            }
                            let value = input.next_right(&mut pos).map(|v| v.as_u32());
                            if value == Some(c) {
                                ip += 2;
                                continue 'nextinsn;
                            }
                            // Both arms start at the same cursor. A failed
                            // literal can reuse its decode for the second
                            // literal, including at end of input. Keep the
                            // stack probe and instruction charges separate.
                            if let &Insn::Char(other) = re.insns.iat(secondary as IP) {
                                if !self.budget.consume(1) || !self.budget.consume(1) {
                                    self.truncate_backtrack(0);
                                    return None;
                                }
                                self.pop_backtrack();
                                ip = secondary as IP;
                                next_or_bt!(value == Some(other));
                            }
                            break 'backtrack;
                        }
                        next_or_bt!(true);
                    }

                    Insn::EnterLoop(fields) => {
                        // Entering a loop, not re-entering it. Save the loop's
                        // data BEFORE the reset: an enclosing loop enters this
                        // one again on its next iteration, and backtracking
                        // into that iteration must restore the count and entry
                        // position this loop had. Resetting first made
                        // `prepare_to_enter_loop` save the already-zeroed
                        // count, so the empty-iteration check (ES2025
                        // 22.2.2.4, Note 4) never fired and
                        // `/(?:(?:a?)?)+n/.test("a")` ran until the process
                        // ran out of memory.
                        let id = fields.loop_id;
                        let saved = *self.s.loops.mat(id as usize);
                        if !self.push_backtrack(BacktrackInsn::SetLoopData { id, data: saved }) {
                            break 'backtrack;
                        }
                        self.s.loops.mat(id as usize).iters = 0;
                        match self.run_loop(fields, pos, ip) {
                            Some(next_ip) => {
                                ip = next_ip;
                                continue 'nextinsn;
                            }
                            None => {
                                break 'backtrack;
                            }
                        }
                    }

                    &Insn::LoopAgain { begin } => {
                        let act = match re.insns.iat(begin as IP) {
                            Insn::EnterLoop(fields) => self.run_loop(fields, pos, begin as IP),
                            _ => rs_unreachable!("EnterLoop should always refer to loop field"),
                        };
                        match act {
                            Some(next_ip) => {
                                ip = next_ip;
                                continue 'nextinsn;
                            }
                            None => break 'backtrack,
                        }
                    }

                    &Insn::Loop1CharBody {
                        min_iters,
                        max_iters,
                        greedy,
                        possessive,
                    } => {
                        if let Some(next_ip) = self.run_scm_loop(
                            input, dir, &mut pos, min_iters, max_iters, ip, greedy, possessive,
                        ) {
                            ip = next_ip;
                            continue 'nextinsn;
                        } else {
                            break 'backtrack;
                        }
                    }

                    Insn::Goal => {
                        // Keep all but the initial give-up bts.
                        self.truncate_backtrack(0);
                        return Some(pos);
                    }

                    Insn::JustFail => {
                        break 'backtrack;
                    }
                }
            }

            // This after the backtrack loop.
            // A break 'backtrack will jump here.
            // A failed leading assertion often has no alternatives. Keep
            // the empty-stack probe's charge without entering the unwinder.
            #[cfg(feature = "compact-utf16")]
            if self.bts.is_empty() {
                self.budget.consume(1);
                return None;
            }
            // A failed captured prefix often leaves just one undo and no
            // alternative. Charge both the undo and the empty stack probe.
            #[cfg(feature = "compact-utf16")]
            if Input::ASCII_ELEMENTS
                && let &[BacktrackInsn::SetCaptureGroup { id, data }] = self.bts.as_slice()
            {
                if self.budget.consume(1) {
                    *self.s.groups.mat(id as usize) = data;
                    self.pop_backtrack();
                    self.budget.consume(1);
                }
                return None;
            }
            // A failed greedy iteration leaves a loop undo above its exit.
            // Restore it before the common position probe. Charge the two
            // records separately, even at the last allowed step.
            #[cfg(feature = "compact-utf16")]
            if !Input::CODE_UNITS_ARE_BYTES {
                if let Some(&BacktrackInsn::SetLoopData { id, data }) = self.bts.last() {
                    if !self.budget.consume(1) {
                        return None;
                    }
                    *self.s.loops.mat(id as usize) = data;
                    self.pop_backtrack();
                }
                if let Some(&BacktrackInsn::SetPosition { ip: target, pos: saved }) = self.bts.last() {
                    if !self.budget.consume(1) {
                        return None;
                    }
                    self.pop_backtrack();
                    ip = target;
                    pos = saved;
                    continue 'nextinsn;
                }
            }
            if self.try_backtrack(input, &mut ip, &mut pos) {
                continue 'nextinsn;
            } else {
                // We have exhausted the backtracking stack.
                debug_assert!(
                    self.budget.exhausted() || self.bts.is_empty(),
                    "Should have exhausted backtrack stack"
                );
                return None;
            }
        }

        // This is outside the nextinsn loop.
        // It is an error to get here.
        // Every instruction should either continue 'nextinsn, or break 'backtrack.
        {
            #![allow(unreachable_code)]
            rs_unreachable!("Should not fall to end of nextinsn loop")
        }
    }
}

/// A single UTF-16 search from a compiled exec loop. The iterator normally
/// owns these three allocations for its whole scan, but JavaScript can
/// change lastIndex, the expression or the subject between any two calls.
/// Retain only empty storage, never a position or a continuation.
#[cfg(all(feature = "utf16", feature = "rx-jit", not(feature = "bounded-backtracking")))]
pub(crate) fn first_units<'t, I>(
    input: I,
    re: &CompiledRegex,
    start: usize,
    sticky: bool,
    caps: Option<&mut [Option<Range<usize>>]>,
) -> Option<Match>
where
    I: InputIndexer<Position = crate::position::IndexPosition<'t>>,
{
    use crate::position::IndexPosition;
    use std::cell::Cell;
    type Pos = IndexPosition<'static>;
    type Scratch = (Vec<BacktrackInsn<Pos>>, Vec<LoopData<Pos>>, Vec<GroupData<Pos>>);
    thread_local! {
        static SPARE: Cell<Scratch> = const { Cell::new((Vec::new(), Vec::new(), Vec::new())) };
    }
    // Change the phantom input lifetime only on empty buffers. Vec's
    // in-place collection reuses the allocation for equal element layouts.
    fn recycle<T, U>(mut v: Vec<T>, max: usize) -> Vec<U> {
        if v.capacity() > max {
            return Vec::new();
        }
        v.clear();
        v.into_iter().map(|_| unreachable!()).collect()
    }
    let pos = input.try_move_right(input.left_end(), start)?;
    let (bts, loops, groups) = SPARE.try_with(Cell::take).unwrap_or_default();
    let mut matcher = MatchAttempter::new(re, input.left_end());
    matcher.bts = bts;
    matcher.s = State { loops, groups };
    let mut ex = BacktrackExecutor::new(input, matcher);
    // Unit input has no byte prefilter. An anchored search and a sticky
    // search both attempt just the initial position. Keep the same search
    // and backtracking semantics for owned and caller-supplied results.
    let anchored = match &re.start_pred {
        StartPredicate::StartAnchored => true,
        #[cfg(not(feature = "compact-utf16"))]
        StartPredicate::StartAnchoredMultiLit(_) => true,
        _ => sticky,
    };
    let hit = if anchored {
        rxstat!(ATTEMPTS);
        ex.attempt_at(pos).map(|end| (pos, end))
    } else {
        ex.search_with_prefix(pos, &mut None, &re.start_pred)
    };
    let found = hit.map(|(begin, end)| {
        let Some(out) = caps else {
            return ex.successful_match(begin, end);
        };
        // A one-shot executor recycles only empty storage below. Its groups
        // have no next use and need no individual reset after the copy.
        let groups = &ex.matcher.s.groups;
        if groups.is_empty() {
            out.fill(None);
        } else {
            debug_assert_eq!(out.len(), groups.len());
            for (slot, gd) in out.iter_mut().zip(groups) {
                *slot = gd.as_range().map(|r| input.pos_to_offset(r.start)..input.pos_to_offset(r.end));
            }
        }
        Match {
            range: input.pos_to_offset(begin)..input.pos_to_offset(end),
            captures: Vec::new(),
            group_names: None,
        }
    });
    let m = ex.matcher;
    let _ = SPARE.try_with(|slot| {
        slot.set((recycle(m.bts, 64), recycle(m.s.loops, 16), recycle(m.s.groups, 16)));
    });
    found
}

#[derive(Debug)]
pub struct BacktrackExecutor<'r, Input: InputIndexer> {
    input: Input,
    matcher: MatchAttempter<'r, Input>,
}

#[cfg(feature = "utf16")]
impl<'r, Input: InputIndexer> BacktrackExecutor<'r, Input> {
    // PATCH: inlined, as `MatchAttempter`'s constructors are (see there).
    #[inline(always)]
    pub(crate) fn new(input: Input, matcher: MatchAttempter<'r, Input>) -> Self {
        Self { input, matcher }
    }

    #[cfg(feature = "bounded-backtracking")]
    #[inline(always)]
    pub(crate) fn new_with_limits(
        input: Input,
        re: &'r CompiledRegex,
        limits: MatchLimits,
    ) -> Self {
        Self {
            input,
            matcher: MatchAttempter::new_with_limits(re, input.left_end(), limits),
        }
    }
}

impl<Input: InputIndexer> BacktrackExecutor<'_, Input> {
    #[inline(always)]
    fn suffix_candidate(&self, start: Input::Position) -> SuffixSearch<Input::Position> {
        debug_assert!(Input::ASCII_ELEMENTS);
        let inp = self.input;
        let Some(plan) = self.matcher.re.suffix_start.as_ref() else {
            return SuffixSearch::Fallback;
        };
        let Some(bytes) = inp.ascii_bytes() else {
            return SuffixSearch::Fallback;
        };
        let origin = inp.left_end();
        let start_off = inp.pos_to_offset(start);
        match plan.next_candidate(bytes, start_off) {
            suffix_start::ByteSuffixSearch::Found {
                candidate,
                fail_resume,
            } => {
                rxstat!(SUFFIX_LITERAL_HITS);
                rxstat!(SUFFIX_CANDIDATES);
                SuffixSearch::Found {
                    candidate: origin + candidate,
                    // A lookbehind literal may end at EOF. Its next search
                    // offset is then len + 1, which is not a valid position
                    // even transiently when positions are raw pointers.
                    fail_resume: inp.try_move_right(origin, fail_resume),
                }
            }
            suffix_start::ByteSuffixSearch::Exhausted => SuffixSearch::Exhausted,
            suffix_start::ByteSuffixSearch::Fallback => {
                rxstat!(SUFFIX_CAP_FALLBACKS);
                SuffixSearch::Fallback
            }
        }
    }

    /// Resolve one attempt position. A cap ambiguity disables the prefilter
    /// for the rest of this search call and immediately retries the incumbent
    /// prefix search from the unmodified `start`.
    #[inline(always)]
    fn find_attempt_start<PrefixSearch: bytesearch::ByteSearcher>(
        &self,
        start: Input::Position,
        prefix_search: &PrefixSearch,
        suffix_active: &mut bool,
    ) -> Option<(Input::Position, Option<Input::Position>)> {
        if *suffix_active {
            match self.suffix_candidate(start) {
                SuffixSearch::Found {
                    candidate,
                    fail_resume,
                } => return Some((candidate, fail_resume)),
                SuffixSearch::Exhausted => return None,
                SuffixSearch::Fallback => *suffix_active = false,
            }
        }
        let candidate = if Input::CODE_UNITS_ARE_BYTES {
            self.input.find_bytes(start, prefix_search)?
        } else {
            #[cfg(feature = "utf16")]
            match &self.matcher.re.unit_start {
                Some(filter) => self.input.find_unit_start(start, filter)?,
                None => start,
            }
            #[cfg(not(feature = "utf16"))]
            start
        };
        Some((candidate, None))
    }

    /// PATCH (see rxjit.rs): one top-level forward match attempt — native
    /// code when this regex has compiled and the input is byte-addressed,
    /// the interpreter otherwise. Both paths leave identical observable
    /// state: capture groups in `matcher.s.groups`, `matcher.skip_hint`,
    /// and the returned end position.
    #[inline(always)]
    fn attempt_at(&mut self, pos: Input::Position) -> Option<Input::Position> {
        let inp = self.input;
        #[cfg(all(
            feature = "rx-jit",
            target_arch = "x86_64",
            not(feature = "bounded-backtracking")
        ))]
        if let Some(bytes) = inp.rxjit_bytes() {
            let re: &CompiledRegex = self.matcher.re;
            if let Some(code) = re.rxjit.acquire(re) {
                let origin = inp.left_end();
                let groups = &mut self.matcher.s.groups;
                let ngroups = re.groups as usize;
                let outcome =
                    crate::rxjit::run_attempt(code, bytes, inp.pos_to_offset(pos), |g, s, e| {
                        if groups.is_empty() {
                            groups.resize(ngroups, GroupData::new());
                        }
                        let gd = groups.mat(g);
                        gd.start = (s != u64::MAX).then(|| origin + s as usize);
                        gd.end = (e != u64::MAX).then(|| origin + e as usize);
                    });
                let hint = |h: u64| (h != u64::MAX).then(|| origin + h as usize);
                match outcome {
                    crate::rxjit::Outcome::Match { end, skip_hint } => {
                        self.matcher.skip_hint = hint(skip_hint);
                        return Some(origin + end);
                    }
                    crate::rxjit::Outcome::NoMatch { skip_hint } => {
                        self.matcher.skip_hint = hint(skip_hint);
                        return None;
                    }
                    // Native gave up (backtrack buffer cap); rerun this
                    // attempt in the interpreter.
                    crate::rxjit::Outcome::Bail => {}
                }
            }
        }
        self.matcher.try_at_pos(inp, 0, pos)
    }

    fn successful_match(&mut self, start: Input::Position, end: Input::Position) -> Match {
        let ngroups = self.matcher.re.groups as usize;
        // No group slots to reserve, charge or reset. In particular, a
        // capture-free match succeeds even with zero result storage left.
        #[cfg(feature = "bounded-backtracking")]
        if ngroups == 0 {
            return Match {
                range: self.input.pos_to_offset(start)..self.input.pos_to_offset(end),
                captures: Vec::new(),
                group_names: None,
            };
        }
        // We want to simultaneously map our groups to offsets, and clear the groups.
        // A for loop is the easiest way to do this while satisfying the borrow checker.
        // TODO: avoid allocating so much.
        #[cfg(feature = "bounded-backtracking")]
        let Some(captures) = self
            .matcher
            .budget
            .try_capture_vec_with_capacity(ngroups)
        else {
            return Match {
                range: 0..0,
                captures: Vec::new(),
                group_names: Default::default(),
            };
        };
        #[cfg(not(feature = "bounded-backtracking"))]
        let mut captures = Vec::new();
        #[cfg(not(feature = "bounded-backtracking"))]
        captures.reserve_exact(ngroups);
        // The result is built first and filled where it is returned: a
        // captures vector filled in a local and then moved into the result
        // was copied with 16-byte loads over the pushes' 8-byte stores, which
        // cannot forward (4% of a sticky Unicode scan's cycles).
        let mut m = Match {
            range: 0..0,
            captures,
            group_names: self.matcher.re.group_names.clone(),
        };
        if self.matcher.s.groups.is_empty() && ngroups > 0 {
            if self.matcher.budget.consume(ngroups) {
                m.captures.resize(ngroups, None);
            }
        } else {
            for gd in self.matcher.s.groups.iter_mut() {
                if !self.matcher.budget.consume(1) {
                    break;
                }
                m.captures.push(match gd.as_range() {
                    Some(r) => Some(Range {
                        start: self.input.pos_to_offset(r.start),
                        end: self.input.pos_to_offset(r.end),
                    }),
                    None => None,
                });
                gd.start = None;
                gd.end = None;
            }
        }
        m.range = self.input.pos_to_offset(start)..self.input.pos_to_offset(end);
        m
    }

    /// \return the next match for an anchored regex that only matches at the start.
    /// This avoids any string searching and only tries matching at the given position.
    fn next_match_anchored(
        &mut self,
        pos: Input::Position,
        next_start: &mut Option<Input::Position>,
    ) -> Option<Match> {
        let inp = self.input;
        // For anchored regexes, only try matching at the current position
        rxstat!(ATTEMPTS);
        if let Some(end) = self.attempt_at(pos) {
            // If we matched the empty string, we have to increment.
            if end != pos {
                *next_start = Some(end)
            } else {
                *next_start = inp.next_right_pos(end);
            }
            let matched = self.successful_match(pos, end);
            if self.matcher.budget.exhausted() {
                *next_start = None;
                None
            } else {
                Some(matched)
            }
        } else {
            // Anchored regex failed to match at this position, no more matches
            if self.matcher.budget.exhausted() {
                *next_start = None;
            }
            None
        }
    }

    /// PATCH (FORK.md B9): ONE attempt at code-unit/byte offset `offset` — the
    /// ECMAScript sticky (`y`) match. No prefix search, no advance: a failure
    /// costs the attempt alone, where `find_from(..).next()` filtered for a
    /// start at `offset` ran an attempt at every later position first.
    pub(crate) fn match_at(&mut self, offset: usize) -> Option<Match> {
        #[cfg(not(feature = "bounded-backtracking"))]
        if Input::ASCII_ELEMENTS {
            if let Some(af) = &self.matcher.re.ascii_fast {
                if let Some(bytes) = self.input.start_bytes() {
                    return af.find_first(bytes, offset, true).map(|range| Match {
                        range,
                        captures: Vec::new(),
                        group_names: None,
                    });
                }
            }
        }
        let pos = self.input.try_move_right(self.input.left_end(), offset)?;
        self.matcher.skip_hint = None;
        let mut next_start = None;
        self.next_match_anchored(pos, &mut next_start)
    }

    /// \return the next match, searching the remaining bytes using the given
    /// prefix searcher to quickly find the first potential match location.
    fn search_with_prefix<PrefixSearch: bytesearch::ByteSearcher>(
        &mut self,
        mut pos: Input::Position,
        next_start: &mut Option<Input::Position>,
        prefix_search: &PrefixSearch,
    ) -> Option<(Input::Position, Input::Position)> {
        let inp = self.input;
        let mut suffix_active = Input::ASCII_ELEMENTS && self.matcher.re.suffix_start.is_some();
        // PATCH (see rxjit.rs): when this regex has native code and the input
        // is byte-addressed, run the whole advance loop inside one scan
        // session — the per-attempt TLS borrow and context build hoist out.
        // The loop body below is move-for-move the legacy loop's, with
        // `attempt_at` unrolled onto `Session::attempt`.
        #[cfg(all(
            feature = "rx-jit",
            target_arch = "x86_64",
            not(feature = "bounded-backtracking")
        ))]
        if crate::rxjit::session_enabled() {
            if let Some(bytes) = inp.rxjit_bytes() {
                let re: &CompiledRegex = self.matcher.re;
                // The entry probe is read-only: a scan that attempts zero
                // positions must not advance the compile threshold. The
                // counter still ticks per real attempt via the legacy loop's
                // `attempt_at` until the code exists.
                let code = if crate::rxjit::acqgate_enabled() {
                    re.rxjit.acquire_if_compiled()
                } else {
                    re.rxjit.acquire(re)
                };
                if let Some(code) = code {
                    return crate::rxjit::with_session(code, bytes, |sess| {
                        let origin = inp.left_end();
                        let ngroups = re.groups as usize;
                        // Fused native scan loop: advances across failed candidates inside
                        // machine code (SSE2 ByteSet1/2/3, ByteBracket table, or Arbitrary)
                        // with ONE Win64 ABI crossing for the entire search.
                        if !suffix_active
                            && code.has_scan_entry()
                            && !rxstats::enabled()
                        {
                            loop {
                                let groups = &mut self.matcher.s.groups;
                                match sess.scan_first(inp.pos_to_offset(pos), |g, s, e| {
                                    if groups.is_empty() {
                                        groups.resize(ngroups, GroupData::new());
                                    }
                                    let gd = groups.mat(g);
                                    gd.start = (s != u64::MAX).then(|| origin + s as usize);
                                    gd.end = (e != u64::MAX).then(|| origin + e as usize);
                                }) {
                                    crate::rxjit::ScanOutcome::Match { start, end } => {
                                        let mpos = origin + start;
                                        let mend = origin + end;
                                        if mend != mpos {
                                            *next_start = Some(mend);
                                        } else {
                                            *next_start = inp.next_right_pos(mend);
                                        }
                                        return Some((mpos, mend));
                                    }
                                    crate::rxjit::ScanOutcome::NoMatch => return None,
                                    crate::rxjit::ScanOutcome::BailAt(cand) => {
                                        pos = origin + cand;
                                        self.matcher.skip_hint = None;
                                        if let Some(end) = self.matcher.try_at_pos(inp, 0, pos) {
                                            if end != pos {
                                                *next_start = Some(end);
                                            } else {
                                                *next_start = inp.next_right_pos(end);
                                            }
                                            return Some((pos, end));
                                        }
                                        let hint = self.matcher.skip_hint.take();
                                        pos = inp.next_right_pos(pos)?;
                                        if let Some(h) = hint {
                                            if h > pos {
                                                pos = h;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        loop {
                            let (candidate, suffix_fail_resume) =
                                self.find_attempt_start(pos, prefix_search, &mut suffix_active)?;
                            pos = candidate;
                            // PATCH (see possessify.rs): a fresh attempt must
                            // not observe a hint recorded by an earlier one.
                            self.matcher.skip_hint = None;
                            rxstat!(ATTEMPTS);
                            let groups = &mut self.matcher.s.groups;
                            let outcome = sess.attempt(inp.pos_to_offset(pos), |g, s, e| {
                                if groups.is_empty() {
                                    groups.resize(ngroups, GroupData::new());
                                }
                                let gd = groups.mat(g);
                                gd.start = (s != u64::MAX).then(|| origin + s as usize);
                                gd.end = (e != u64::MAX).then(|| origin + e as usize);
                            });
                            let hint = |h: u64| (h != u64::MAX).then(|| origin + h as usize);
                            let end = match outcome {
                                crate::rxjit::Outcome::Match { end, skip_hint } => {
                                    self.matcher.skip_hint = hint(skip_hint);
                                    Some(origin + end)
                                }
                                crate::rxjit::Outcome::NoMatch { skip_hint } => {
                                    self.matcher.skip_hint = hint(skip_hint);
                                    None
                                }
                                // Native gave up (backtrack buffer cap);
                                // rerun this attempt in the interpreter.
                                crate::rxjit::Outcome::Bail => self.matcher.try_at_pos(inp, 0, pos),
                            };
                            if let Some(end) = end {
                                // If we matched the empty string, we have to increment.
                                if end != pos {
                                    *next_start = Some(end)
                                } else {
                                    *next_start = inp.next_right_pos(end);
                                }
                                return Some((pos, end));
                            }
                            // Didn't find it at this position, try the next one.
                            // PATCH (see possessify.rs): if the failed attempt proved a whole
                            // run matchless, resume after the run instead.
                            let hint = self.matcher.skip_hint.take();
                            pos = if let Some(resume) = suffix_fail_resume {
                                resume
                            } else {
                                inp.next_right_pos(pos)?
                            };
                            if let Some(h) = hint {
                                if h > pos {
                                    rxstat!(SKIPS);
                                    pos = h;
                                }
                            }
                        }
                    });
                }
            }
        }
        loop {
            let (candidate, suffix_fail_resume) =
                self.find_attempt_start(pos, prefix_search, &mut suffix_active)?;
            pos = candidate;
            // PATCH (see possessify.rs): a fresh attempt must not observe a
            // hint recorded by an earlier one.
            self.matcher.skip_hint = None;
            rxstat!(ATTEMPTS);
            if let Some(end) = self.attempt_at(pos) {
                // If we matched the empty string, we have to increment.
                if end != pos {
                    *next_start = Some(end)
                } else {
                    *next_start = inp.next_right_pos(end);
                }
                return Some((pos, end));
            }
            if self.matcher.budget.exhausted() {
                *next_start = None;
                return None;
            }
            // Didn't find it at this position, try the next one.
            // PATCH (see possessify.rs): if the failed attempt proved a whole
            // run matchless, resume after the run instead.
            let hint = self.matcher.skip_hint.take();
            pos = if let Some(resume) = suffix_fail_resume {
                resume
            } else {
                inp.next_right_pos(pos)?
            };
            if let Some(h) = hint {
                if h > pos {
                    rxstat!(SKIPS);
                    pos = h;
                }
            }
        }
    }

    /// PATCH (see VENDORED.md): the range-copy half of `successful_match` —
    /// map the winning attempt's group data into caller-owned offset ranges,
    /// resetting each `GroupData` exactly as `successful_match` does, without
    /// building a `Match` (no per-match captures Vec, no group-name clone).
    fn take_group_ranges(&mut self, out: &mut Vec<Option<Range<usize>>>) -> bool {
        let ngroups = self.matcher.re.groups as usize;
        if !self.matcher.budget.consume(ngroups) {
            return false;
        }
        out.clear();
        if self.matcher.s.groups.is_empty() && ngroups > 0 {
            out.resize(ngroups, None);
            return true;
        }
        for gd in self.matcher.s.groups.iter_mut() {
            out.push(gd.as_range().map(|r| Range {
                start: self.input.pos_to_offset(r.start),
                end: self.input.pos_to_offset(r.end),
            }));
            gd.start = None;
            gd.end = None;
        }
        true
    }

    /// PATCH (see VENDORED.md): drained multi-match scan (`Regex::scan_ascii`'s
    /// engine). Semantically `cap` iterations of `exec::Matches::next` over
    /// this executor — the identical attempt sequence and the identical
    /// advance (next position = the match end, or one past it for an empty
    /// match) — except each hit is handed to `sink` as raw offset ranges
    /// instead of an allocated `Match`. \return true when the subject is
    /// exhausted (no match exists past the last emitted one), false when the
    /// scan stopped at `cap` hits.
    pub(crate) fn scan_drain(&mut self, start: usize, cap: usize, sink: &mut ScanSink<'_>) -> bool {
        #[cfg(feature = "bounded-backtracking")]
        if cap == 0 {
            return false;
        }
        #[cfg(feature = "bounded-backtracking")]
        if self
            .input
            .try_move_right(self.input.left_end(), start)
            .is_none()
        {
            return true;
        }
        #[cfg(feature = "bounded-backtracking")]
        let Some(mut caps_buf) = self
            .matcher
            .budget
            .try_vec_with_capacity(self.matcher.re.groups as usize)
        else {
            return true;
        };
        #[cfg(not(feature = "bounded-backtracking"))]
        let mut caps_buf: Vec<Option<Range<usize>>> =
            Vec::with_capacity(self.matcher.re.groups as usize);
        #[cfg(feature = "bounded-backtracking")]
        let caps_bytes = caps_buf
            .capacity()
            .saturating_mul(core::mem::size_of::<Option<Range<usize>>>());

        let re: &CompiledRegex = self.matcher.re;
        #[cfg(not(feature = "bounded-backtracking"))]
        if Input::ASCII_ELEMENTS {
            if let Some(af) = &re.ascii_fast {
                if let Some(bytes) = self.input.start_bytes() {
                    let mut cur = start;
                    let mut emitted = 0usize;
                    while emitted < cap {
                        let Some(r) = af.find_first(bytes, cur, false) else {
                            return true;
                        };
                        let is_empty = r.start == r.end;
                        let end = r.end;
                        sink(r, &[]);
                        emitted += 1;
                        if !is_empty {
                            cur = end;
                        } else if end < bytes.len() {
                            cur = end + 1;
                        } else {
                            return true;
                        }
                    }
                    return false;
                }
            }
        }
        let exhausted = match &re.start_pred {
            StartPredicate::StartAnchored => {
                self.scan_drain_anchored(start, cap, sink, &mut caps_buf)
            }
            #[cfg(not(feature = "compact-utf16"))]
            StartPredicate::StartAnchoredMultiLit(dfa) => {
                if let Some(bytes) = self.input.start_bytes() {
                    if start != 0 || !dfa.matches_at(bytes, 0) {
                        true
                    } else {
                        self.scan_drain_anchored(start, cap, sink, &mut caps_buf)
                    }
                } else {
                    self.scan_drain_anchored(start, cap, sink, &mut caps_buf)
                }
            }
            search => self.scan_drain_with_prefix_search(start, cap, sink, search, &mut caps_buf),
        };
        #[cfg(feature = "bounded-backtracking")]
        {
            drop(caps_buf);
            self.matcher.budget.release_scratch_capacity(caps_bytes);
        }
        exhausted
    }

    /// The drained form of `next_match_anchored`: per hit the attempt and the
    /// advance are move-for-move that loop's, `sink` replaces
    /// `successful_match`.
    fn scan_drain_anchored(
        &mut self,
        start: usize,
        cap: usize,
        sink: &mut ScanSink<'_>,
        caps_buf: &mut Vec<Option<Range<usize>>>,
    ) -> bool {
        let inp = self.input;
        let Some(mut pos) = inp.try_move_right(inp.left_end(), start) else {
            return true;
        };
        let mut emitted = 0usize;
        while emitted < cap {
            rxstat!(ATTEMPTS);
            let Some(end) = self.attempt_at(pos) else {
                return true;
            };
            if !self.take_group_ranges(caps_buf) {
                return true;
            }
            sink(inp.pos_to_offset(pos)..inp.pos_to_offset(end), caps_buf);
            emitted += 1;
            // If we matched the empty string, we have to increment.
            pos = if end != pos {
                end
            } else {
                match inp.next_right_pos(end) {
                    Some(p) => p,
                    None => return true,
                }
            };
        }
        false
    }

    /// The drained form of `next_match_with_prefix_search`: up to `cap` hits
    /// from ONE executor, with the whole multi-match advance loop inside one
    /// scan session when the regex has native code — the per-attempt TLS
    /// borrow and context build hoist out across MATCHES too, not just across
    /// the positions of one. Per position the attempt sequence, group writes,
    /// skip-hint handling and interpreter Bail fallback are move-for-move the
    /// one-match loop's.
    fn scan_drain_with_prefix_search<PrefixSearch: bytesearch::ByteSearcher>(
        &mut self,
        start: usize,
        cap: usize,
        sink: &mut ScanSink<'_>,
        prefix_search: &PrefixSearch,
        caps_buf: &mut Vec<Option<Range<usize>>>,
    ) -> bool {
        let inp = self.input;
        let Some(mut pos) = inp.try_move_right(inp.left_end(), start) else {
            return true;
        };
        let mut suffix_active = Input::ASCII_ELEMENTS && self.matcher.re.suffix_start.is_some();
        let mut emitted = 0usize;
        #[cfg(all(
            feature = "rx-jit",
            target_arch = "x86_64",
            not(feature = "bounded-backtracking")
        ))]
        if crate::rxjit::session_enabled() {
            if let Some(bytes) = inp.rxjit_bytes() {
                let re: &CompiledRegex = self.matcher.re;
                // The entry probe is read-only: a scan that attempts zero
                // positions must not advance the compile threshold. The
                // counter still ticks per real attempt via the legacy loop's
                // `attempt_at` until the code exists.
                let code = if crate::rxjit::acqgate_enabled() {
                    re.rxjit.acquire_if_compiled()
                } else {
                    re.rxjit.acquire(re)
                };
                if let Some(code) = code {
                    return crate::rxjit::with_session(code, bytes, |sess| {
                        let origin = inp.left_end();
                        let ngroups = re.groups as usize;
                        if !suffix_active
                            && code.has_scan_entry()
                            && !rxstats::enabled()
                        {
                            while emitted < cap {
                                let groups = &mut self.matcher.s.groups;
                                match sess.scan_first(inp.pos_to_offset(pos), |g, s, e| {
                                    if groups.is_empty() {
                                        groups.resize(ngroups, GroupData::new());
                                    }
                                    let gd = groups.mat(g);
                                    gd.start = (s != u64::MAX).then(|| origin + s as usize);
                                    gd.end = (e != u64::MAX).then(|| origin + e as usize);
                                }) {
                                    crate::rxjit::ScanOutcome::Match { start, end } => {
                                        if !self.take_group_ranges(caps_buf) {
                                            return true;
                                        }
                                        sink(start..end, caps_buf);
                                        emitted += 1;
                                        let mpos = origin + start;
                                        let mend = origin + end;
                                        pos = if mend != mpos {
                                            mend
                                        } else {
                                            match inp.next_right_pos(mend) {
                                                Some(p) => p,
                                                None => return true,
                                            }
                                        };
                                    }
                                    crate::rxjit::ScanOutcome::NoMatch => return true,
                                    crate::rxjit::ScanOutcome::BailAt(cand) => {
                                        pos = origin + cand;
                                        self.matcher.skip_hint = None;
                                        if let Some(end) = self.matcher.try_at_pos(inp, 0, pos) {
                                            if !self.take_group_ranges(caps_buf) {
                                                return true;
                                            }
                                            sink(
                                                inp.pos_to_offset(pos)..inp.pos_to_offset(end),
                                                caps_buf,
                                            );
                                            emitted += 1;
                                            pos = if end != pos {
                                                end
                                            } else {
                                                match inp.next_right_pos(end) {
                                                    Some(p) => p,
                                                    None => return true,
                                                }
                                            };
                                        } else {
                                            let hint = self.matcher.skip_hint.take();
                                            pos = match inp.next_right_pos(pos) {
                                                Some(p) => p,
                                                None => return true,
                                            };
                                            if let Some(h) = hint {
                                                if h > pos {
                                                    pos = h;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            return false;
                        }
                        'hits: while emitted < cap {
                            loop {
                                let (candidate, suffix_fail_resume) = match self.find_attempt_start(
                                    pos,
                                    prefix_search,
                                    &mut suffix_active,
                                ) {
                                    Some(found) => found,
                                    None => return true,
                                };
                                pos = candidate;
                                // PATCH (see possessify.rs): a fresh attempt must
                                // not observe a hint recorded by an earlier one.
                                self.matcher.skip_hint = None;
                                rxstat!(ATTEMPTS);
                                let groups = &mut self.matcher.s.groups;
                                let outcome = sess.attempt(inp.pos_to_offset(pos), |g, s, e| {
                                    if groups.is_empty() {
                                        groups.resize(ngroups, GroupData::new());
                                    }
                                    let gd = groups.mat(g);
                                    gd.start = (s != u64::MAX).then(|| origin + s as usize);
                                    gd.end = (e != u64::MAX).then(|| origin + e as usize);
                                });
                                let hint = |h: u64| (h != u64::MAX).then(|| origin + h as usize);
                                let end = match outcome {
                                    crate::rxjit::Outcome::Match { end, skip_hint } => {
                                        self.matcher.skip_hint = hint(skip_hint);
                                        Some(origin + end)
                                    }
                                    crate::rxjit::Outcome::NoMatch { skip_hint } => {
                                        self.matcher.skip_hint = hint(skip_hint);
                                        None
                                    }
                                    // Native gave up (backtrack buffer cap);
                                    // rerun this attempt in the interpreter.
                                    crate::rxjit::Outcome::Bail => {
                                        self.matcher.try_at_pos(inp, 0, pos)
                                    }
                                };
                                if let Some(end) = end {
                                    if !self.take_group_ranges(caps_buf) {
                                        return true;
                                    }
                                    sink(inp.pos_to_offset(pos)..inp.pos_to_offset(end), caps_buf);
                                    emitted += 1;
                                    // If we matched the empty string, we have to increment.
                                    pos = if end != pos {
                                        end
                                    } else {
                                        match inp.next_right_pos(end) {
                                            Some(p) => p,
                                            None => return true,
                                        }
                                    };
                                    continue 'hits;
                                }
                                // Didn't find it at this position, try the next one.
                                // PATCH (see possessify.rs): if the failed attempt
                                // proved a whole run matchless, resume after the
                                // run instead.
                                let hint = self.matcher.skip_hint.take();
                                pos = if let Some(resume) = suffix_fail_resume {
                                    resume
                                } else {
                                    match inp.next_right_pos(pos) {
                                        Some(p) => p,
                                        None => return true,
                                    }
                                };
                                if let Some(h) = hint {
                                    if h > pos {
                                        rxstat!(SKIPS);
                                        pos = h;
                                    }
                                }
                            }
                        }
                        false
                    });
                }
            }
        }
        'hits: while emitted < cap {
            loop {
                let (candidate, suffix_fail_resume) =
                    match self.find_attempt_start(pos, prefix_search, &mut suffix_active) {
                        Some(found) => found,
                        None => return true,
                    };
                pos = candidate;
                // PATCH (see possessify.rs): a fresh attempt must not observe a
                // hint recorded by an earlier one.
                self.matcher.skip_hint = None;
                rxstat!(ATTEMPTS);
                if let Some(end) = self.attempt_at(pos) {
                    if !self.take_group_ranges(caps_buf) {
                        return true;
                    }
                    sink(inp.pos_to_offset(pos)..inp.pos_to_offset(end), caps_buf);
                    emitted += 1;
                    // If we matched the empty string, we have to increment.
                    pos = if end != pos {
                        end
                    } else {
                        match inp.next_right_pos(end) {
                            Some(p) => p,
                            None => return true,
                        }
                    };
                    continue 'hits;
                }
                if self.matcher.budget.exhausted() {
                    return true;
                }
                // Didn't find it at this position, try the next one.
                // PATCH (see possessify.rs): if the failed attempt proved a whole
                // run matchless, resume after the run instead.
                let hint = self.matcher.skip_hint.take();
                pos = if let Some(resume) = suffix_fail_resume {
                    resume
                } else {
                    match inp.next_right_pos(pos) {
                        Some(p) => p,
                        None => return true,
                    }
                };
                if let Some(h) = hint {
                    if h > pos {
                        rxstat!(SKIPS);
                        pos = h;
                    }
                }
            }
        }
        false
    }
}

/// PATCH (see VENDORED.md): one drained ASCII scan — `Regex::scan_ascii`'s
/// entry into this module. One executor (and, with rx-jit, one scan session)
/// serves up to `cap` matches; per hit `sink` receives the raw offset ranges
/// and no `Match` is built. \return whether the subject was exhausted.
pub(crate) fn scan_ascii_drain(
    re: &CompiledRegex,
    text: &str,
    start: usize,
    cap: usize,
    sink: &mut ScanSink<'_>,
) -> bool {
    let input = AsciiInput::new(text, re.flags.unicode_mode());
    #[cfg(feature = "bounded-backtracking")]
    let matcher = MatchAttempter::new_with_limits(re, input.left_end(), MatchLimits::UNLIMITED);
    #[cfg(not(feature = "bounded-backtracking"))]
    let matcher = MatchAttempter::new(re, input.left_end());
    let mut ex = BacktrackExecutor { input, matcher };
    ex.scan_drain(start, cap, sink)
}

#[cfg(feature = "bounded-backtracking")]
pub(crate) fn scan_ascii_drain_with_limits(
    re: &CompiledRegex,
    text: &str,
    start: usize,
    cap: usize,
    limits: MatchLimits,
    sink: &mut ScanSink<'_>,
) -> LimitedScanResult {
    let input = AsciiInput::new(text, re.flags.unicode_mode());
    let mut ex = BacktrackExecutor {
        input,
        matcher: MatchAttempter::new_with_limits(re, input.left_end(), limits),
    };
    let exhausted = ex.scan_drain(start, cap, sink);
    let usage = ex.matcher.match_usage();
    LimitedScanResult {
        completion: match usage.exhaustion {
            Some(error) => Err(error),
            None => Ok(exhausted),
        },
        steps: usage.steps,
    }
}

/// The search step of each input type, compiled in this crate.
///
/// A caller's `Matches::next` is generic code the caller compiles, and above
/// opt-level 1 rustc does not share a generic instance between crates. When
/// the search step was that generic code, a caller that both iterated and
/// made sticky attempts (`Regex::match_at_*`, compiled here) built the whole
/// matcher twice per input type: `try_at_pos`, the loop and lookaround bodies
/// and everything under them. Each impl below is generic over lifetimes only,
/// so its body, and the matcher it instantiates, is compiled once, here.
///
/// With the native regex JIT (`rx-jit`, the CLI) the step stays generic, as
/// it was: there the shared matcher ran the sticky tokenizer of
/// bench/regex 1.13 to 1.16 times slower, and the bytes it saves are what
/// the WebAssembly modules are measured by, not the CLI.
pub trait SearchStep: InputIndexer {
    /// [`exec::MatchProducer::next_match`] for this input type.
    fn search_step(
        ex: &mut BacktrackExecutor<'_, Self>,
        pos: Self::Position,
        next_start: &mut Option<Self::Position>,
    ) -> Option<Match>;
}

#[cfg(not(feature = "rx-jit"))]
macro_rules! search_step {
    ($($input:ty),*) => {$(
        impl SearchStep for $input {
            fn search_step(
                ex: &mut BacktrackExecutor<'_, Self>,
                pos: Self::Position,
                next_start: &mut Option<Self::Position>,
            ) -> Option<Match> {
                ex.next_match_impl(pos, next_start)
            }
        }
    )*};
}
#[cfg(not(feature = "rx-jit"))]
search_step!(AsciiInput<'_>, Utf8Input<'_>);
#[cfg(all(feature = "utf16", not(feature = "rx-jit")))]
search_step!(indexing::Utf16Input<'_>);
#[cfg(all(
    feature = "utf16",
    not(feature = "compact-utf16"),
    not(feature = "rx-jit")
))]
search_step!(indexing::Ucs2Input<'_>);

#[cfg(feature = "rx-jit")]
impl<Input: InputIndexer> SearchStep for Input {
    #[inline]
    fn search_step(
        ex: &mut BacktrackExecutor<'_, Self>,
        pos: Self::Position,
        next_start: &mut Option<Self::Position>,
    ) -> Option<Match> {
        ex.next_match_impl(pos, next_start)
    }
}

impl<Input: SearchStep> exec::MatchProducer for BacktrackExecutor<'_, Input> {
    type Position = Input::Position;

    fn initial_position(&self, offset: usize) -> Option<Self::Position> {
        self.input.try_move_right(self.input.left_end(), offset)
    }

    #[inline]
    fn next_match(
        &mut self,
        pos: Input::Position,
        next_start: &mut Option<Input::Position>,
    ) -> Option<Match> {
        Input::search_step(self, pos, next_start)
    }

    #[inline]
    fn match_usage(&self) -> MatchUsage {
        self.matcher.match_usage()
    }
}

impl<Input: InputIndexer> BacktrackExecutor<'_, Input> {
    /// One bounded search has no continuation, so the initial and next
    /// position can stay local to the executor for both sticky and ordinary
    /// searches.
    #[cfg(feature = "bounded-backtracking")]
    pub(crate) fn first_with_usage(
        mut self,
        start: usize,
        sticky: bool,
    ) -> (Option<Match>, MatchUsage) {
        let found = if sticky {
            self.match_at(start)
        } else {
            self.input
                .try_move_right(self.input.left_end(), start)
                .and_then(|pos| self.next_match_impl(pos, &mut None))
        };
        (found, self.matcher.match_usage())
    }

    // Out of line: at opt-level z (Lite) the inliner otherwise folds it and
    // the prefix search into each input type's step (476 bytes more of Lite
    // after Brotli, measured).
    #[cfg_attr(not(feature = "rx-jit"), inline(never))]
    fn next_match_impl(
        &mut self,
        pos: Input::Position,
        next_start: &mut Option<Input::Position>,
    ) -> Option<Match> {
        // PATCH (perf, see VENDORED.md): dispatch on the start predicate for
        // ALL input types, not only when the `utf16` feature is off. The byte
        // searchers only engage for byte-element inputs (the
        // `Input::CODE_UNITS_ARE_BYTES` check inside
        // `search_with_prefix` skips them for UTF-16/UCS-2 input),
        // and `StartAnchored` is encoding-independent, so enabling the
        // dispatch under `utf16` is purely an optimization: without it every
        // `find_from`/`find_from_ascii` degraded to a try-at-every-position
        // scan whenever the feature was compiled in.
        let re: &CompiledRegex = self.matcher.re;
        #[cfg(not(feature = "bounded-backtracking"))]
        if Input::ASCII_ELEMENTS {
            if let Some(af) = &re.ascii_fast {
                if let Some(bytes) = self.input.start_bytes() {
                    let start_off = self.input.pos_to_offset(pos);
                    let r = af.find_first(bytes, start_off, false)?;
                    let origin = self.input.left_end();
                    let mpos = origin + r.start;
                    let mend = origin + r.end;
                    *next_start = if mend != mpos {
                        Some(mend)
                    } else {
                        self.input.next_right_pos(mend)
                    };
                    return Some(Match {
                        range: r,
                        captures: Vec::new(),
                        group_names: None,
                    });
                }
            }
        }
        match &re.start_pred {
            StartPredicate::StartAnchored => self.next_match_anchored(pos, next_start),
            #[cfg(not(feature = "compact-utf16"))]
            StartPredicate::StartAnchoredMultiLit(dfa) => {
                if let Some(bytes) = self.input.start_bytes() {
                    if pos != self.input.left_end() || !dfa.matches_at(bytes, 0) {
                        return None;
                    }
                }
                self.next_match_anchored(pos, next_start)
            }
            search => {
                let (begin, end) = self.search_with_prefix(pos, next_start, search)?;
                let matched = self.successful_match(begin, end);
                if self.matcher.budget.exhausted() {
                    *next_start = None;
                    return None;
                }
                Some(matched)
            }
        }
    }
}

impl<'r, 't> exec::Executor<'r, 't> for BacktrackExecutor<'r, Utf8Input<'t>> {
    type AsAscii = BacktrackExecutor<'r, AsciiInput<'t>>;

    // PATCH: inlined, as MatchAttempter's constructors are (see there).
    #[inline(always)]
    fn new(re: &'r CompiledRegex, text: &'t str) -> Self {
        let input = Utf8Input::new(text, re.flags.unicode_mode());
        Self {
            input,
            matcher: MatchAttempter::new(re, input.left_end()),
        }
    }
}

#[cfg(feature = "bounded-backtracking")]
impl<'r, 't> BacktrackExecutor<'r, Utf8Input<'t>> {
    #[inline(always)]
    pub(crate) fn with_limits(re: &'r CompiledRegex, text: &'t str, limits: MatchLimits) -> Self {
        let input = Utf8Input::new(text, re.flags.unicode_mode());
        Self {
            input,
            matcher: MatchAttempter::new_with_limits(re, input.left_end(), limits),
        }
    }
}

impl<'r, 't> exec::Executor<'r, 't> for BacktrackExecutor<'r, AsciiInput<'t>> {
    type AsAscii = BacktrackExecutor<'r, AsciiInput<'t>>;

    // PATCH: inlined, as MatchAttempter's constructors are (see there).
    #[inline(always)]
    fn new(re: &'r CompiledRegex, text: &'t str) -> Self {
        let input = AsciiInput::new(text, re.flags.unicode_mode());
        Self {
            input,
            matcher: MatchAttempter::new(re, input.left_end()),
        }
    }
}

#[cfg(feature = "bounded-backtracking")]
impl<'r, 't> BacktrackExecutor<'r, AsciiInput<'t>> {
    #[inline(always)]
    pub(crate) fn with_limits(re: &'r CompiledRegex, text: &'t str, limits: MatchLimits) -> Self {
        let input = AsciiInput::new(text, re.flags.unicode_mode());
        Self {
            input,
            matcher: MatchAttempter::new_with_limits(re, input.left_end(), limits),
        }
    }
}

#[cfg(all(test, feature = "bounded-backtracking", feature = "compact-utf16"))]
mod scm_budget_tests {
    use super::*;
    use crate::cursor::{Backward, Forward};
    use crate::indexing::AsciiInput;

    // Deliberately retain the scalar specification here: pay before each
    // attempted character, including a mismatch, with separate min/max phases.
    fn scalar<'t, Dir: Direction>(
        input: &AsciiInput<'t>,
        mut pos: <AsciiInput<'t> as InputIndexer>::Position,
        min: usize,
        max: usize,
        dir: Dir,
        budget: &mut MatchBudget,
    ) -> Option<(
        <AsciiInput<'t> as InputIndexer>::Position,
        <AsciiInput<'t> as InputIndexer>::Position,
    )> {
        let matcher = scm::Char { c: b'a' };
        for _ in 0..min {
            if !budget.consume(1) || !matcher.matches(input, dir, &mut pos) {
                return None;
            }
        }
        let min_pos = pos;
        for _ in 0..max - min {
            if !budget.consume(1) {
                return None;
            }
            let saved = pos;
            if !matcher.matches(input, dir, &mut pos) {
                pos = saved;
                break;
            }
        }
        Some((min_pos, pos))
    }

    fn compare<Dir: Direction>(dir: Dir) {
        for text in ["", "a", "aaaa", "aaab", "baaa", "abba"] {
            let input = AsciiInput::new(text, false);
            let pos = if Dir::FORWARD {
                input.left_end()
            } else {
                input.right_end()
            };
            for remaining in [0u64, 1, 2, 3, 5, 8, 12, u64::MAX] {
                for exhaustion in [
                    None,
                    Some(MatchLimitError::Steps),
                    Some(MatchLimitError::BacktrackMemory),
                ] {
                    for preconsumed in [0u64, 2] {
                        for (min, max) in [
                            (0, 0),
                            (0, 1),
                            (0, usize::MAX),
                            (1, 1),
                            (2, 5),
                            (4, 7),
                            (7, 7),
                            (usize::MAX, usize::MAX),
                        ] {
                            let make_budget = || {
                                let mut b = MatchBudget::new(MatchLimits {
                                    max_steps: remaining.saturating_add(preconsumed),
                                    max_backtrack_bytes: usize::MAX,
                                    max_memory_bytes: usize::MAX,
                                });
                                assert!(b.consume((b.initial_steps - remaining) as usize));
                                b.exhaustion = exhaustion;
                                b
                            };
                            let mut reference = make_budget();
                            let mut actual = make_budget();
                            let expected = scalar(&input, pos, min, max, dir, &mut reference);
                            let got = MatchAttempter::<AsciiInput<'_>>::run_scm_loop_impl(
                                &input,
                                pos,
                                min,
                                max,
                                dir,
                                scm::Char { c: b'a' },
                                &mut actual,
                            );
                            assert_eq!(got, expected);
                            assert_eq!(actual.remaining, reference.remaining);
                            assert_eq!(actual.usage(), reference.usage());
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn derived_usage_reaches_u64_max_without_wrapping() {
        let mut b = MatchBudget::new(MatchLimits {
            max_steps: u64::MAX,
            max_backtrack_bytes: usize::MAX,
            max_memory_bytes: usize::MAX,
        });
        assert!(b.consume(usize::MAX - 1));
        assert_eq!(b.usage().steps, u64::MAX - 1);
        assert!(!b.consume(2));
        assert_eq!(b.usage().steps, u64::MAX - 1);
        assert_eq!(b.remaining, 1);
        b.exhaustion = None;
        assert!(b.consume(1));
        assert_eq!(b.usage().steps, u64::MAX);
        assert!(b.consume(0));
        assert!(!b.consume(1));
        assert_eq!(b.usage().steps, u64::MAX);
    }

    #[test]
    fn batched_loops_preserve_scalar_budget_boundaries_in_both_directions() {
        compare(Forward);
        compare(Backward);
    }
}
