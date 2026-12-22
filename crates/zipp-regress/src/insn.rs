//! Bytecode instructions for a compiled regex

#[cfg(not(feature = "std"))]
use alloc::{boxed::Box, sync::Arc, vec::Vec};
#[cfg(feature = "std")]
use std::sync::Arc;

use crate::api;
use crate::bytesearch::{AsciiBitmap, ByteArraySet, ByteBitmap, ByteSearcher};
use crate::types::{BracketContents, CaptureGroupID, LoopID};
extern crate memchr;
use memchr::memmem;

type JumpTarget = u32;

/// The maximum size of a byte sequence instruction.
pub const MAX_BYTE_SEQ_LENGTH: usize = 16;

/// The maximum size of an array-type-byteset instruction.
pub const MAX_BYTE_SET_LENGTH: usize = 4;

/// The maximum size of an array-type-charset instruction.
/// This also happens to be the maximum number of characters in case-insensitive
/// equivalence classes.
pub const MAX_CHAR_SET_LENGTH: usize = 4;

#[derive(Debug, Clone)]
pub struct LoopFields {
    pub loop_id: LoopID,
    pub min_iters: usize,
    pub max_iters: usize,
    pub greedy: bool,
    pub exit: JumpTarget,
}

/// The bytes of a literal byte sequence instruction: one to
/// MAX_BYTE_SEQ_LENGTH of them, held inline.
#[derive(Debug, Clone, Copy)]
pub struct ByteSeq {
    len: u8,
    bytes: [u8; MAX_BYTE_SEQ_LENGTH],
}

impl ByteSeq {
    /// \return the sequence of `bytes`, which must hold one to
    /// MAX_BYTE_SEQ_LENGTH bytes.
    pub fn new(bytes: &[u8]) -> Self {
        assert!(!bytes.is_empty() && bytes.len() <= MAX_BYTE_SEQ_LENGTH);
        let mut seq = ByteSeq {
            len: bytes.len() as u8,
            bytes: [0; MAX_BYTE_SEQ_LENGTH],
        };
        seq.bytes[..bytes.len()].copy_from_slice(bytes);
        seq
    }

    #[inline(always)]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

#[derive(Debug, Clone)]
/// The list of bytecode instructions.
pub enum Insn {
    /// The match was successful.
    Goal,

    /// Match a single char.
    Char(u32),

    /// Match a single char, case-insensitive.
    CharICase(u32),

    /// Match the start of a line (if multiline); emitted by '^'
    StartOfLine {
        multiline: bool,
    },

    /// Match the end of a line; emitted by '$'
    EndOfLine {
        multiline: bool,
    },

    /// Match any character except a line terminator; emitted by '.' only when
    /// the dot_all flag is set to true.
    MatchAny,

    /// Match any character except a line terminator; emitted by '.'
    MatchAnyExceptLineTerminator,

    /// Enter a loop from "outside".
    EnterLoop(LoopFields),

    /// Re-enter a loop.
    LoopAgain {
        begin: JumpTarget,
    },

    /// The next instruction is a "1Char" instruction which always matches one
    /// character. Attempt to match it [min, max] times.
    Loop1CharBody {
        min_iters: usize,
        max_iters: usize,
        greedy: bool,
        /// PATCH (see VENDORED.md and possessify.rs): true when the loop's
        /// character class is provably disjoint from the continuation's
        /// first-set (or the continuation is Goal), so backtracking into the
        /// loop can never help and the executor may skip pushing the
        /// GreedyLoop1Char backtrack entry.
        possessive: bool,
    },

    /// Set the IP to a new value.
    Jump {
        target: JumpTarget,
    },

    /// The next instruction is the primary branch.
    /// If it fails to match, jump to secondary.
    Alt {
        secondary: JumpTarget,
    },

    /// Enter a capture group.
    BeginCaptureGroup(CaptureGroupID),

    /// Exit a capture group.
    EndCaptureGroup(CaptureGroupID),

    /// Clear a capture group.
    ResetCaptureGroup(CaptureGroupID),

    /// Perform a backreference match.
    /// `icase` is the effective ignore-case flag where the backreference
    /// appeared (modifier groups may scope it away from the global flag).
    BackRef {
        group: u32,
        icase: bool,
    },

    /// Perform a backreference match for a named group with multiple
    /// (duplicate-name) instances. At most one of `groups` can have
    /// participated in the match; match against that one, or the empty
    /// string when none participated.
    BackRefMulti {
        groups: Box<[u32]>,
        icase: bool,
    },

    /// Match the next character against the bracket contents, stored at the given index in the CompiledRegex.
    Bracket(usize),

    /// A simple bitmap bracket for ASCII.
    /// It contains a bitmap of the range [0, 127].
    AsciiBracket(AsciiBitmap),

    /// Perform a lookahead assertion.
    Lookahead {
        negate: bool,
        start_group: CaptureGroupID,
        end_group: CaptureGroupID,
        continuation: JumpTarget,
    },

    /// Perform a lookbehind assertion.
    Lookbehind {
        negate: bool,
        start_group: CaptureGroupID,
        end_group: CaptureGroupID,
        continuation: JumpTarget,
    },

    /// \w or \W word boundaries.
    WordBoundary {
        invert: bool,
    },

    /// \w or \W word boundaries in Unicode case-insensitive mode.
    /// This considers characters that fold to ASCII word chars as word chars,
    /// per ES9 21.2.2.6.1.
    WordBoundaryUnicodeICase {
        invert: bool,
    },

    /// Match any of the contained chars
    /// There is no length field; characters are simply duplicated as necessary.
    CharSet([u32; MAX_CHAR_SET_LENGTH]),

    /// Match the next byte against some possibilities.
    ByteSet2(ByteArraySet<[u8; 2]>),
    ByteSet3(ByteArraySet<[u8; 3]>),
    ByteSet4(ByteArraySet<[u8; 4]>),

    /// Match a sequence of literal bytes.
    ByteSeq(ByteSeq),

    /// An instruction that always fails, which may be produced in weird cases
    /// like an inverted bracket which matches everything.
    JustFail,

    /// The wrapped instruction, run right to left: what a lookbehind's body
    /// is made of. Only instructions whose effect depends on the direction
    /// are wrapped (see [`Insn::runs_backward_wrapped`]); anchors, word
    /// boundaries, jumps, loops and lookarounds read the same either way. The
    /// matcher runs every other instruction forward, so it exists once per
    /// input type rather than once per input type and direction.
    Back(Box<Insn>),
}

impl Insn {
    /// Whether this instruction must be wrapped in [`Insn::Back`] inside a
    /// lookbehind: it consumes input, compares with a capture, or records
    /// where a capture starts or ends.
    pub fn runs_backward_wrapped(&self) -> bool {
        matches!(
            self,
            Insn::Char(_)
                | Insn::CharICase(_)
                | Insn::MatchAny
                | Insn::MatchAnyExceptLineTerminator
                | Insn::Loop1CharBody { .. }
                | Insn::BeginCaptureGroup(_)
                | Insn::EndCaptureGroup(_)
                | Insn::BackRef { .. }
                | Insn::BackRefMulti { .. }
                | Insn::Bracket(_)
                | Insn::AsciiBracket(_)
                | Insn::CharSet(_)
                | Insn::ByteSet2(_)
                | Insn::ByteSet3(_)
                | Insn::ByteSet4(_)
                | Insn::ByteSeq(_)
        )
    }
}

/// The peeled prefix start predicate.
/// This is a fast way of locating the first potential match.
#[derive(Debug, Clone)]
pub enum StartPredicate {
    /// May match an arbitrary sequence.
    Arbitrary,

    /// Look for the first instance of any of the given bytes.
    ByteSet1([u8; 1]),
    ByteSet2([u8; 2]),
    ByteSet3([u8; 3]),

    /// Look for a byte sequence.
    ByteSeq(Box<memmem::Finder<'static>>),

    /// Look for a byte which matches the bitmap.
    ByteBracket(ByteBitmap),

    /// Look for any of several mandatory ASCII literal prefixes via a compact
    /// Aho-Corasick DFA.
    #[cfg(not(feature = "compact-utf16"))]
    MultiLiteral(Arc<crate::multilit::MultiLitDfa>),

    /// The regex is anchored to the start of the string AND every match must
    /// begin at byte 0 with one of the mandatory ASCII literal prefixes in the DFA.
    #[cfg(not(feature = "compact-utf16"))]
    StartAnchoredMultiLit(Arc<crate::multilit::MultiLitDfa>),

    /// The regex is anchored to the start of the line/string.
    /// This avoids string searching entirely and only tries matching at the beginning.
    StartAnchored,
}

impl StartPredicate {
    /// Fast necessary condition for whether a match can start at byte offset `start`
    /// of a byte-addressed (`AsciiInput` / `Utf8Input`) subject.
    #[cfg_attr(not(feature = "bounded-backtracking"), inline(always))]
    pub(crate) fn matches_at(&self, bytes: &[u8], start: usize) -> bool {
        match self {
            StartPredicate::Arbitrary => true,
            StartPredicate::StartAnchored => start == 0,
            #[cfg(not(feature = "compact-utf16"))]
            StartPredicate::StartAnchoredMultiLit(dfa) => start == 0 && dfa.matches_at(bytes, 0),
            StartPredicate::ByteSet1([b]) => bytes.get(start) == Some(b),
            StartPredicate::ByteSet2([a, b]) => {
                bytes.get(start).is_some_and(|&x| x == *a || x == *b)
            }
            StartPredicate::ByteSet3([a, b, c]) => {
                bytes.get(start).is_some_and(|&x| x == *a || x == *b || x == *c)
            }
            StartPredicate::ByteSeq(finder) => bytes
                .get(start..)
                .is_some_and(|tail| tail.starts_with(finder.needle())),
            StartPredicate::ByteBracket(bitmap) => {
                bytes.get(start).is_some_and(|&x| bitmap.contains(x))
            }
            #[cfg(not(feature = "compact-utf16"))]
            StartPredicate::MultiLiteral(dfa) => dfa.matches_at(bytes, start),
        }
    }
}

/// The search for a match's first byte, whichever form it takes. A search
/// asks once per attempt, so deciding the form there costs next to nothing,
/// and the search loop exists once per input type instead of once per form.
impl ByteSearcher for StartPredicate {
    #[cfg_attr(not(feature = "bounded-backtracking"), inline(always))]
    fn find_in(&self, bytes: &[u8]) -> Option<usize> {
        match self {
            StartPredicate::Arbitrary => Some(0),
            StartPredicate::ByteSet1(set) => set.find_in(bytes),
            StartPredicate::ByteSet2(set) => set.find_in(bytes),
            StartPredicate::ByteSet3(set) => set.find_in(bytes),
            StartPredicate::ByteSeq(finder) => finder.find_in(bytes),
            StartPredicate::ByteBracket(bitmap) => bitmap.find_in(bytes),
            // A candidate is enough: an attempt follows wherever this
            // points, and decides. (Every byte of a stored prefix is ASCII,
            // so a candidate is a character boundary in UTF-8 as well.)
            #[cfg(not(feature = "compact-utf16"))]
            StartPredicate::MultiLiteral(dfa) => dfa.find_candidate(bytes),
            // An anchored search makes one attempt and never searches.
            StartPredicate::StartAnchored => Some(0),
            #[cfg(not(feature = "compact-utf16"))]
            StartPredicate::StartAnchoredMultiLit(_) => Some(0),
        }
    }
}

/// Direct ASCII-only matcher for trivial zero-capture, zero-general-loop
/// patterns (e.g. `/\s/`, `/[A-Z]/`, `/^\s*$/`, `/^h[1-6]$/`, `/\s+/g`).
///
/// Only ever dispatched for `AsciiInput` subjects (byte elements, no captures,
/// unmetered builds), avoiding `BacktrackExecutor` and `rxjit` TLS setup.
#[cfg(not(feature = "bounded-backtracking"))]
#[derive(Debug, Clone)]
pub enum AsciiFast {
    /// Matches a single byte in `bm` anywhere (`/\s/`, `/[A-Z]/`, `/[<>&\xA0]/`).
    SingleByte(ByteBitmap),
    /// Matches a single byte in `bm` anchored at offset 0 (`^\s`, `^#`).
    AnchoredSingle(ByteBitmap),
    /// Matches `^C*$` (`min == 0`) or `^C+$` (`min == 1`) over the entire string.
    AnchoredAll { bm: ByteBitmap, non_empty: bool },
    /// Matches a fixed-length sequence of byte classes anchored at both ends
    /// (`^h[1-6]$`, `^div$`i).
    AnchoredSeq(Box<[ByteBitmap]>),
    /// Matches a greedy run `C+` (`min >= 1`, unbounded) anywhere (`/\s+/`, `/\w+/`).
    SingleByteRun { bm: ByteBitmap, min: usize },
    /// Exact zero-capture ASCII literal alternation (with optional `\b` at start
    /// and/or end), verified in leftmost-first pattern order after an Aho-Corasick
    /// DFA candidate find.
    #[cfg(not(feature = "compact-utf16"))]
    MultiLit {
        dfa: Box<crate::multilit::MultiLitDfa>,
        lits: Box<[Box<[u8]>]>,
        word_start: bool,
        word_end: bool,
        icase: bool,
    },
}

/// The end of the `MultiLit` match that starts at `st`: the first literal,
/// in pattern order, found there with the word boundaries the pattern asks.
#[cfg(not(any(feature = "bounded-backtracking", feature = "compact-utf16")))]
#[inline(always)]
fn multilit_match_at(
    bytes: &[u8],
    st: usize,
    lits: &[Box<[u8]>],
    word_start: bool,
    word_end: bool,
    icase: bool,
) -> Option<usize> {
    #[inline(always)]
    fn is_word(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_'
    }
    if word_start && is_word(bytes[st]) == (st > 0 && is_word(bytes[st - 1])) {
        return None;
    }
    let tail = &bytes[st..];
    // Bytes equal up to ASCII case are equal with bit 5 set: the first byte
    // settles most literals without a call to compare the rest.
    let b0 = tail[0] | 0x20;
    for lit in lits.iter() {
        let l = lit.len();
        if l <= tail.len() && lit[0] | 0x20 == b0 {
            let matched = if icase {
                tail[..l].eq_ignore_ascii_case(lit)
            } else {
                &tail[..l] == &**lit
            };
            if matched {
                let en = st + l;
                if !word_end || (is_word(bytes[en - 1]) != (en < bytes.len() && is_word(bytes[en]))) {
                    return Some(en);
                }
            }
        }
    }
    None
}

#[cfg(not(feature = "bounded-backtracking"))]
impl AsciiFast {
    /// Every match a global search from `start` finds, in order, until
    /// `on_match` answers `false`: [`Self::find_first`] again and again,
    /// resuming at each match's end (one past it after an empty match).
    /// Returns whether the search reached the end of `bytes`.
    #[inline]
    pub(crate) fn for_each(
        &self,
        bytes: &[u8],
        start: usize,
        mut on_match: impl FnMut(core::ops::Range<usize>) -> bool,
    ) -> bool {
        #[cfg(not(feature = "compact-utf16"))]
        if let AsciiFast::MultiLit {
            dfa,
            lits,
            word_start,
            word_end,
            icase,
        } = self
        {
            // One walk over the candidates, each checked where it stands.
            return dfa.for_each_candidate(bytes, start, |st| {
                match multilit_match_at(bytes, st, lits, *word_start, *word_end, *icase) {
                    Some(en) => on_match(st..en).then_some(en),
                    None => Some(st + 1),
                }
            });
        }
        let mut pos = start;
        while pos <= bytes.len() {
            let Some(r) = self.find_first(bytes, pos, false) else {
                return true;
            };
            let next_pos = if r.end > r.start { r.end } else { r.end + 1 };
            if !on_match(r) {
                return false;
            }
            pos = next_pos;
        }
        true
    }

    #[cfg(not(feature = "bounded-backtracking"))]
    #[inline]
    pub(crate) fn find_first(
        &self,
        bytes: &[u8],
        start: usize,
        sticky: bool,
    ) -> Option<core::ops::Range<usize>> {
        if start > bytes.len() {
            return None;
        }
        match self {
            AsciiFast::SingleByte(bm) => {
                if sticky {
                    bytes
                        .get(start)
                        .is_some_and(|&b| bm.contains(b))
                        .then_some(start..(start + 1))
                } else {
                    bm.find_in(&bytes[start..])
                        .map(|rel| (start + rel)..(start + rel + 1))
                }
            }
            AsciiFast::AnchoredSingle(bm) => {
                if start == 0 && bytes.first().is_some_and(|&b| bm.contains(b)) {
                    Some(0..1)
                } else {
                    None
                }
            }
            AsciiFast::AnchoredAll { bm, non_empty } => {
                if start != 0 || (*non_empty && bytes.is_empty()) {
                    return None;
                }
                if bytes.iter().all(|&b| bm.contains(b)) {
                    Some(0..bytes.len())
                } else {
                    None
                }
            }
            AsciiFast::AnchoredSeq(bms) => {
                if start != 0 || bytes.len() != bms.len() {
                    return None;
                }
                for (bm, &b) in bms.iter().zip(bytes.iter()) {
                    if !bm.contains(b) {
                        return None;
                    }
                }
                Some(0..bytes.len())
            }
            AsciiFast::SingleByteRun { bm, min } => {
                if sticky {
                    let mut end = start;
                    while end < bytes.len() && bm.contains(bytes[end]) {
                        end += 1;
                    }
                    if end - start >= *min {
                        Some(start..end)
                    } else {
                        None
                    }
                } else {
                    let mut pos = start;
                    while pos < bytes.len() {
                        let rel = bm.find_in(&bytes[pos..])?;
                        let s = pos + rel;
                        let mut end = s + 1;
                        while end < bytes.len() && bm.contains(bytes[end]) {
                            end += 1;
                        }
                        if end - s >= *min {
                            return Some(s..end);
                        }
                        pos = end;
                    }
                    None
                }
            }
            #[cfg(not(feature = "compact-utf16"))]
            AsciiFast::MultiLit {
                dfa,
                lits,
                word_start,
                word_end,
                icase,
            } => {
                let mut cur = start;
                while cur < bytes.len() {
                    let st = if sticky {
                        if !dfa.matches_at(bytes, cur) {
                            return None;
                        }
                        cur
                    } else {
                        // A candidate is enough: the literals are compared
                        // whole whatever the search says.
                        let Some(rel) = dfa.find_candidate(&bytes[cur..]) else {
                            return None;
                        };
                        cur + rel
                    };
                    if let Some(en) = multilit_match_at(bytes, st, lits, *word_start, *word_end, *icase) {
                        return Some(st..en);
                    }
                    if sticky {
                        return None;
                    }
                    cur = st + 1;
                }
                None
            }
        }
    }

    pub(crate) fn resident_bytes(&self) -> usize {
        match self {
            AsciiFast::AnchoredSeq(bms) => {
                bms.len().saturating_mul(core::mem::size_of::<ByteBitmap>())
            }
            #[cfg(not(feature = "compact-utf16"))]
            AsciiFast::MultiLit { dfa, lits, .. } => {
                dfa.resident_bytes()
                    + lits
                        .iter()
                        .map(|l| l.len() + core::mem::size_of::<Box<[u8]>>())
                        .sum::<usize>()
            }
            _ => 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledRegex {
    // Sequence of instructions.
    pub insns: Vec<Insn>,

    // The bracket contents, indexed by the value of the `Bracket` instruction.
    pub brackets: Vec<BracketContents>,

    // Predicate to rapidly find the first potential match.
    pub start_pred: StartPredicate,

    // Direct ASCII-only matcher for trivial zero-capture patterns.
    #[cfg(not(feature = "bounded-backtracking"))]
    pub ascii_fast: Option<AsciiFast>,

    // PATCH (see suffix_start.rs): optional byte-element-only start search.
    // This is populated exclusively for the ASCII byteopt twin; ordinary
    // Unicode/UTF-16 programs always carry None.
    pub(crate) suffix_start: Option<crate::suffix_start::Plan>,

    // PATCH (see startpredicate.rs `UnitFilter`): the first-unit filter the
    // search uses over UTF-16 / UCS-2 input, where `start_pred` cannot run.
    #[cfg(feature = "utf16")]
    pub(crate) unit_start: Option<Box<crate::startpredicate::UnitFilter>>,

    // PATCH (see startpredicate.rs `anchored_first_ascii`): the ASCII
    // characters a match of a start-anchored pattern can begin with. Read
    // by the single-attempt entry, which the bounded profile does not have.
    #[cfg(not(feature = "bounded-backtracking"))]
    pub(crate) anchored_first: Option<[u64; 2]>,

    // PATCH (see asciirun.rs): when a match over an ASCII stretch of the
    // text is the text's own.
    #[cfg(all(feature = "utf16", feature = "rx-jit"))]
    pub(crate) ascii_run: crate::asciirun::AsciiRun,

    // Number of loops, used to populate loop data.
    pub loops: u32,

    // Number of capture groups, used to populate capture group data.
    pub groups: u32,

    // A list of capture group names. This is either:
    //   - Empty, if there were no named capture groups.
    //   - A list of names with length `groups`, corresponding to the capture
    //     group names in order. Groups without names have an empty string.
    pub group_names: Option<Arc<[Box<str>]>>,

    // Flags controlling matching.
    pub flags: api::Flags,

    // PATCH (see VENDORED.md and possessify.rs): when the pattern's first
    // consuming atom is a possessive, greedy, unbounded one-char loop, this
    // is its instruction index. A failed match attempt then proves the whole
    // maximal run matchless, and the search may resume after it.
    pub skip_hint_ip: Option<u32>,

    // PATCH (see VENDORED.md and rxjit.rs): lazily-compiled native (x86-64)
    // code for this instruction stream, plus the use counter that triggers
    // compilation. Cloning a regex starts the twin cold (fresh slot).
    #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
    pub rxjit: crate::rxjit::JitSlot,
}

impl CompiledRegex {
    /// Owned allocations retained by the immutable compiled program.
    ///
    /// The returned figure includes vector/box capacities and their nested
    /// payloads, but not `self` itself (the public `Regex` wrapper adds that).
    /// Optional lazily-created execution tiers are accounted by their wrapper.
    pub(crate) fn resident_bytes(&self) -> usize {
        let mut bytes = self
            .insns
            .capacity()
            .saturating_mul(core::mem::size_of::<Insn>())
            .saturating_add(
                self.brackets
                    .capacity()
                    .saturating_mul(core::mem::size_of::<BracketContents>()),
            )
            .saturating_add(self.group_names.as_deref().map_or(0, |names| {
                names
                    .len()
                    .saturating_mul(core::mem::size_of::<Box<str>>())
                    .saturating_add(2 * core::mem::size_of::<usize>())
            }));

        for insn in &self.insns {
            let insn = match insn {
                Insn::Back(inner) => {
                    bytes = bytes.saturating_add(core::mem::size_of::<Insn>());
                    &**inner
                }
                insn => insn,
            };
            if let Insn::BackRefMulti { groups, .. } = insn {
                bytes =
                    bytes.saturating_add(groups.len().saturating_mul(core::mem::size_of::<u32>()));
            }
        }
        for bracket in &self.brackets {
            bytes = bytes.saturating_add(bracket.cps.resident_bytes());
        }
        if let Some(group_names) = self.group_names.as_deref() {
            for name in group_names {
                bytes = bytes.saturating_add(name.len());
            }
        }
        match &self.start_pred {
            StartPredicate::ByteSeq(finder) => {
                bytes = bytes
                    .saturating_add(core::mem::size_of::<memmem::Finder<'static>>())
                    .saturating_add(finder.needle().len());
            }
            #[cfg(not(feature = "compact-utf16"))]
            StartPredicate::MultiLiteral(dfa) | StartPredicate::StartAnchoredMultiLit(dfa) => {
                bytes = bytes.saturating_add(dfa.resident_bytes());
            }
            _ => {}
        }
        #[cfg(not(feature = "bounded-backtracking"))]
        if let Some(af) = &self.ascii_fast {
            bytes = bytes.saturating_add(af.resident_bytes());
        }
        if let Some(plan) = &self.suffix_start {
            bytes = bytes.saturating_add(plan.resident_bytes());
        }
        #[cfg(feature = "utf16")]
        if self.unit_start.is_some() {
            bytes = bytes.saturating_add(core::mem::size_of::<crate::startpredicate::UnitFilter>());
        }
        #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
        {
            bytes = bytes.saturating_add(self.rxjit.resident_bytes());
        }
        bytes
    }
}
