//! Regex compiler back-end: transforms IR into a CompiledRegex

#[cfg(not(feature = "bounded-backtracking"))]
use crate::bytesearch::{ByteBitmap, ByteSet, charset_contains};
use crate::bytesearch::{AsciiBitmap, ByteArraySet};
#[cfg(not(feature = "bounded-backtracking"))]
use crate::insn::AsciiFast;
use crate::insn::{
    ByteSeq, CompiledRegex, Insn, LoopFields, MAX_BYTE_SEQ_LENGTH, MAX_CHAR_SET_LENGTH,
};
use crate::ir;
use crate::ir::Node;
#[cfg(not(feature = "bounded-backtracking"))]
use crate::matchers::{ASCIICharProperties, CharProperties};
use crate::startpredicate;
use crate::types::{BracketContents, CaptureGroupID, LoopID};
use crate::unicode;
#[cfg(not(feature = "std"))]
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::convert::TryInto;
#[cfg(feature = "std")]
use std::sync::Arc;

/// \return an anchor instruction for a given IR anchor.
fn make_anchor(anchor_type: ir::AnchorType, multiline: bool) -> Insn {
    match anchor_type {
        ir::AnchorType::StartOfLine => Insn::StartOfLine { multiline },
        ir::AnchorType::EndOfLine => Insn::EndOfLine { multiline },
    }
}

/// Weirdly placed optimization.
/// If the given bracket can be represented as ASCII contents, return the
/// bitmap. Otherwise nothing.
fn bracket_as_ascii(bc: &BracketContents) -> Option<AsciiBitmap> {
    let mut result = AsciiBitmap::default();
    // We just assume that inverted brackets contain non-ASCII characters.
    if bc.invert || bc.cps.intervals().last().is_some_and(|r| r.last >= 128) {
        return None;
    }
    for r in bc.cps.intervals() {
        debug_assert!(r.first <= r.last && r.last < 128);
        for bit in r.first..=r.last {
            result.set(bit as u8)
        }
    }
    Some(result)
}

/// Why emission stopped before the program was complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmitError {
    /// The program grew past the byte limit it was emitted under.
    ProgramTooLarge,
    /// The program has more loops than a 16-bit loop id can number.
    TooManyLoops,
}

/// Type which wraps up the context needed to emit a CompiledRegex.
struct Emitter {
    result: CompiledRegex,

    // Number of loops seen so far.
    next_loop_id: LoopID,

    // List of group names, in order, with empties for unnamed groups.
    group_names: Vec<Box<str>>,

    // Whether the current node is within a lookbehind.
    in_lookbehind: bool,

    // Bytes emitted so far, counted the way `CompiledRegex::resident_bytes`
    // counts them but by length rather than capacity, so never more than it
    // will report: stopping at `max_bytes` cannot refuse a program the
    // caller's own check of the finished program would accept.
    bytes: usize,
    max_bytes: usize,
}

impl Emitter {
    /// Emit a ByteSet instruction.
    /// We awkwardly optimize it like so.
    fn emit_byte_set_insn(&mut self, bytes: &[u8]) {
        let insn = match bytes.len() {
            0 => Insn::JustFail,
            1 => Insn::ByteSeq(ByteSeq::new(bytes)),
            2 => Insn::ByteSet2(ByteArraySet(bytes.try_into().unwrap())),
            3 => Insn::ByteSet3(ByteArraySet(bytes.try_into().unwrap())),
            4 => Insn::ByteSet4(ByteArraySet(bytes.try_into().unwrap())),
            _ => panic!("Byte set is too long"),
        };
        self.emit_insn(insn);
    }

    // Emit a nonempty byte sequence instruction. The sequence must be at most MAX_BYTE_SEQ_LENGTH bytes.
    fn emit_byte_sequence_insn(&mut self, seq: &[u8]) {
        self.emit_insn(Insn::ByteSeq(ByteSeq::new(seq)));
    }

    /// Emit an instruction. Inside a lookbehind, an instruction whose effect
    /// depends on the direction is wrapped to run right to left.
    fn emit_insn(&mut self, insn: Insn) {
        let insn = if self.in_lookbehind && insn.runs_backward_wrapped() {
            self.bytes = self.bytes.saturating_add(core::mem::size_of::<Insn>());
            Insn::Back(Box::new(insn))
        } else {
            insn
        };
        self.bytes = self.bytes.saturating_add(core::mem::size_of::<Insn>());
        self.result.insns.push(insn);
    }

    /// Get an instruction at a given index.
    fn get_insn(&mut self, idx: u32) -> &mut Insn {
        &mut self.result.insns[idx as usize]
    }

    /// \return the offset of the next instruction emitted.
    fn next_offset(&self) -> u32 {
        self.result.insns.len() as u32
    }

    fn emit_insn_offset(&mut self, insn: Insn) -> u32 {
        let ret = self.next_offset();
        self.emit_insn(insn);
        ret
    }

    /// Emit instructions corresponding to a given node, stopping as soon as
    /// the program outgrows `max_bytes`.
    fn emit_node(&mut self, node: &Node) -> Result<(), EmitError> {
        enum Emitter<'a> {
            Node(&'a Node),
            NodeLoopFinish {
                loop_instruction_index: u32,
            },
            NodeLookaroundAssertionFinish {
                lookaround_instruction_index: u32,
                prev_in_lookbehind: bool,
            },
            NodeAltMiddle {
                alt_instruction_index: u32,
                right_node: &'a Node,
            },
            NodeAltFinish {
                alt_instruction_index: u32,
                jump_instruction_index: u32,
                right_branch_index: u32,
            },
            EndCaptureGroup {
                group: CaptureGroupID,
            },
        }

        /// Whether capture group `group` (from 1) is still being emitted.
        fn is_open(stack: &[Emitter<'_>], group: u32) -> bool {
            stack
                .iter()
                .any(|e| matches!(e, Emitter::EndCaptureGroup { group: g } if u32::from(*g) + 1 == group))
        }

        let mut stack = vec![Emitter::Node(node)];

        while let Some(inst) = stack.pop() {
            if self.bytes > self.max_bytes {
                return Err(EmitError::ProgramTooLarge);
            }
            match inst {
                Emitter::NodeLoopFinish {
                    loop_instruction_index,
                } => {
                    self.emit_insn(Insn::LoopAgain {
                        begin: loop_instruction_index,
                    });
                    // Fix up our loop exit.
                    let exit = self.next_offset();
                    match self.get_insn(loop_instruction_index) {
                        Insn::EnterLoop(fields) => fields.exit = exit,
                        _ => panic!("Should be an EnterLoop instruction"),
                    }
                }
                Emitter::NodeLookaroundAssertionFinish {
                    lookaround_instruction_index,
                    prev_in_lookbehind,
                } => {
                    self.emit_insn(Insn::Goal);
                    // Fix up the continuation.
                    let next_insn = self.next_offset();
                    match self.get_insn(lookaround_instruction_index) {
                        Insn::Lookbehind { continuation, .. } => *continuation = next_insn,
                        Insn::Lookahead { continuation, .. } => *continuation = next_insn,
                        _ => panic!("Should be a Lookaround instruction"),
                    }
                    self.in_lookbehind = prev_in_lookbehind;
                }
                Emitter::NodeAltMiddle {
                    alt_instruction_index,
                    right_node,
                } => {
                    let jump_insn = self.emit_insn_offset(Insn::Jump { target: 0 });
                    let right_branch = self.next_offset();
                    stack.push(Emitter::NodeAltFinish {
                        alt_instruction_index,
                        jump_instruction_index: jump_insn,
                        right_branch_index: right_branch,
                    });
                    stack.push(Emitter::Node(right_node));
                }
                Emitter::NodeAltFinish {
                    alt_instruction_index,
                    jump_instruction_index,
                    right_branch_index,
                } => {
                    let exit = self.next_offset();
                    // Fix up our jump targets.
                    match self.get_insn(alt_instruction_index) {
                        Insn::Alt { secondary } => *secondary = right_branch_index,
                        _ => panic!("Should be an Alt instruction"),
                    }
                    match self.get_insn(jump_instruction_index) {
                        Insn::Jump { target } => *target = exit,
                        _ => panic!("Should be a Jump instruction"),
                    }
                }
                Emitter::EndCaptureGroup { group } => self.emit_insn(Insn::EndCaptureGroup(group)),
                Emitter::Node(node) => match node {
                    Node::Empty => {}
                    Node::Goal => self.emit_insn(Insn::Goal),
                    Node::Char { c, icase } => {
                        let c = *c;
                        if !*icase {
                            self.emit_insn(Insn::Char(c))
                        } else {
                            core::debug_assert!(
                                unicode::fold_code_point(c, self.result.flags.unicode_mode()) == c,
                                "Char {:x} should be folded",
                                c
                            );
                            self.emit_insn(Insn::CharICase(c))
                        }
                    }
                    Node::Cat(children) => {
                        for nn in children.iter().rev() {
                            stack.push(Emitter::Node(nn));
                        }
                    }
                    Node::Alt(left, right) => {
                        // Alternation is followed by the primary branch and has a jump to secondary
                        // branch. After primary branch, jump to the continuation.
                        let alt_insn = self.emit_insn_offset(Insn::Alt { secondary: 0 });
                        stack.push(Emitter::NodeAltMiddle {
                            alt_instruction_index: alt_insn,
                            right_node: right,
                        });
                        stack.push(Emitter::Node(left));
                    }
                    Node::Bracket(contents) => {
                        if let Some(ascii_contents) = bracket_as_ascii(contents) {
                            self.emit_insn(Insn::AsciiBracket(ascii_contents))
                        } else {
                            let idx = self.result.brackets.len();
                            self.result.brackets.push(contents.clone());
                            self.bytes = self
                                .bytes
                                .saturating_add(core::mem::size_of::<BracketContents>())
                                .saturating_add(self.result.brackets[idx].cps.resident_bytes());
                            self.emit_insn(Insn::Bracket(idx))
                        }
                    }
                    Node::MatchAny => self.emit_insn(Insn::MatchAny),
                    Node::MatchAnyExceptLineTerminator => {
                        self.emit_insn(Insn::MatchAnyExceptLineTerminator)
                    }
                    Node::Anchor {
                        anchor_type,
                        multiline,
                    } => self.emit_insn(make_anchor(*anchor_type, *multiline)),
                    Node::Loop {
                        loopee,
                        quant,
                        enclosed_groups,
                    } => {
                        // The optimizer keeps the loops it copies within
                        // `MAX_LOOPS`; refuse rather than reuse an id.
                        let loop_id = self.next_loop_id;
                        self.next_loop_id =
                            loop_id.checked_add(1).ok_or(EmitError::TooManyLoops)?;
                        let loop_insn = self.emit_insn_offset(Insn::EnterLoop(LoopFields {
                            loop_id,
                            min_iters: quant.min,
                            // If the loop is unbounded, just emit usize::MAX,
                            // as we cannot match more characters than that.
                            max_iters: quant.max.unwrap_or(usize::MAX),
                            greedy: quant.greedy,
                            exit: 0,
                        }));
                        self.result.loops += 1;
                        // Emit a sequence of ResetCaptureGroup for any contained groups.
                        for gid in enclosed_groups.start..enclosed_groups.end {
                            self.emit_insn(Insn::ResetCaptureGroup(gid))
                        }
                        stack.push(Emitter::NodeLoopFinish {
                            loop_instruction_index: loop_insn,
                        });
                        stack.push(Emitter::Node(loopee));
                    }
                    Node::Loop1CharBody { loopee, quant } => {
                        self.emit_insn(Insn::Loop1CharBody {
                            min_iters: quant.min,
                            max_iters: quant.max.unwrap_or(usize::MAX),
                            greedy: quant.greedy,
                            // Possibly upgraded by the possessify pass below.
                            possessive: false,
                        });
                        stack.push(Emitter::Node(loopee));
                    }
                    Node::CaptureGroup { id, contents, name } => {
                        let group = *id;
                        self.result.groups += 1;
                        // PATCH (FORK.md B10): names are keyed by group ID, the
                        // index `Match::captures` uses. Emission order is not
                        // source order: a lookbehind body is emitted reversed,
                        // and pushing here swapped the names of its groups.
                        let slot = group as usize;
                        if self.group_names.len() <= slot {
                            self.group_names.resize(slot + 1, "".into());
                        }
                        self.group_names[slot] = name.as_deref().unwrap_or("").into();
                        self.emit_insn(Insn::BeginCaptureGroup(group));
                        stack.push(Emitter::EndCaptureGroup { group });
                        stack.push(Emitter::Node(contents));
                    }
                    Node::LookaroundAssertion {
                        negate,
                        backwards,
                        start_group,
                        end_group,
                        contents,
                    } => {
                        let lookaround = if *backwards {
                            self.emit_insn_offset(Insn::Lookbehind {
                                negate: *negate,
                                start_group: *start_group,
                                end_group: *end_group,
                                continuation: 0,
                            })
                        } else {
                            self.emit_insn_offset(Insn::Lookahead {
                                negate: *negate,
                                start_group: *start_group,
                                end_group: *end_group,
                                continuation: 0,
                            })
                        };
                        let prev_in_lookbehind = self.in_lookbehind;
                        self.in_lookbehind = *backwards;
                        stack.push(Emitter::NodeLookaroundAssertionFinish {
                            lookaround_instruction_index: lookaround,
                            prev_in_lookbehind,
                        });
                        stack.push(Emitter::Node(contents));
                    }
                    &Node::WordBoundary { invert, icase } => {
                        // Note `icase` is the node's effective flag (modifier groups may
                        // scope it); the unicode flag cannot be modifier-scoped.
                        if self.result.flags.unicode_mode() && icase {
                            self.emit_insn(Insn::WordBoundaryUnicodeICase { invert })
                        } else {
                            self.emit_insn(Insn::WordBoundary { invert })
                        }
                    }
                    // PATCH: a group has no value inside itself (ES
                    // 22.2.2.9), so a reference there matches the empty
                    // string. The program cannot tell: once the group has
                    // closed and an alternative in it is retried, its slot
                    // still names the end of the failed try.
                    &Node::BackRef { group, .. } if is_open(&stack, group) => {}
                    &Node::BackRef { group, icase } => {
                        debug_assert!(group >= 1, "Group should not be zero");
                        // -1 because \1 matches the first capture group, which has index 0.
                        self.emit_insn(Insn::BackRef {
                            group: group - 1,
                            icase,
                        })
                    }
                    // The groups of one name are in alternatives of each
                    // other: with one of them open, none has a value.
                    Node::NamedBackRef { groups, .. } if groups.iter().any(|&g| is_open(&stack, g)) => {}
                    Node::NamedBackRef { groups, icase } => {
                        let ids = groups.len().saturating_mul(core::mem::size_of::<u32>());
                        self.bytes = self.bytes.saturating_add(ids);
                        self.emit_insn(Insn::BackRefMulti {
                            groups: groups
                                .iter()
                                .map(|&group| {
                                    debug_assert!(group >= 1, "Group should not be zero");
                                    group - 1
                                })
                                .collect(),
                            icase: *icase,
                        })
                    }

                    Node::ByteSet(bytes) => self.emit_byte_set_insn(bytes),

                    Node::CharSet(chars) => {
                        debug_assert!(chars.len() <= MAX_CHAR_SET_LENGTH);
                        if chars.is_empty() {
                            self.emit_insn(Insn::JustFail);
                        } else {
                            let mut arr = [chars[0]; MAX_CHAR_SET_LENGTH];
                            arr[..chars.len()].copy_from_slice(chars.as_slice());
                            self.emit_insn(Insn::CharSet(arr))
                        }
                    }

                    Node::ByteSequence(bytes) => {
                        // In a lookbehind, instruction order is reversed, but ByteSequence contents are not,
                        // to take advantage of optimized memcmp. For example, `(?<=abcd)` may be emitted
                        // as "d", "c", "b", "a" char matches (traversing input from right to left), or
                        // optimized to a single forwards ByteSequence("abcd"), which matches left-to-right.
                        // Therefore if we split a byte sequence into multiple instructions,
                        // we need to emit them in reverse order iff in a lookbehind.
                        let chunks = bytes.as_slice().chunks(MAX_BYTE_SEQ_LENGTH);
                        if self.in_lookbehind {
                            for chunk in chunks.rev() {
                                self.emit_byte_sequence_insn(chunk);
                            }
                        } else {
                            for chunk in chunks {
                                self.emit_byte_sequence_insn(chunk);
                            }
                        }
                    }
                },
            }
        }
        if self.bytes > self.max_bytes {
            return Err(EmitError::ProgramTooLarge);
        }
        Ok(())
    }
}

/// Compile the given IR to a CompiledRegex.
pub fn emit(n: &ir::Regex) -> CompiledRegex {
    emit_limited(n, usize::MAX).expect("the optimizer keeps loops within MAX_LOOPS")
}

/// Build an ASCII byte bitmap matching the exact same set of bytes as `insn`
/// under `AsciiInput` (`Element = u8`, `ASCIICharProperties`).
#[cfg(not(feature = "bounded-backtracking"))]
fn insn_to_ascii_bitmap(re: &CompiledRegex, insn: &Insn) -> Option<ByteBitmap> {
    let unicode = re.flags.unicode_mode();
    let mut bm = ByteBitmap::default();
    match insn {
        &Insn::Char(c) => {
            if let Ok(b) = u8::try_from(c) {
                bm.set(b);
            }
        }
        &Insn::CharICase(c) => {
            if let Ok(cb) = u8::try_from(c) {
                for b in 0..=255u8 {
                    if b == cb || ASCIICharProperties::fold(b, unicode) == cb {
                        bm.set(b);
                    }
                }
            }
        }
        Insn::CharSet(chars) => {
            for b in 0..=255u8 {
                if charset_contains(chars, b as u32) {
                    bm.set(b);
                }
            }
        }
        &Insn::Bracket(idx) => {
            let bc = &re.brackets[idx];
            for b in 0..=255u8 {
                if ASCIICharProperties::bracket(bc, b) {
                    bm.set(b);
                }
            }
        }
        Insn::AsciiBracket(ab) => {
            for b in 0..128u8 {
                if ab.contains(b) {
                    bm.set(b);
                }
            }
        }
        &Insn::ByteSet2(s) => {
            for b in 0..=255u8 {
                if s.contains(b) {
                    bm.set(b);
                }
            }
        }
        &Insn::ByteSet3(s) => {
            for b in 0..=255u8 {
                if s.contains(b) {
                    bm.set(b);
                }
            }
        }
        &Insn::ByteSet4(s) => {
            for b in 0..=255u8 {
                if s.contains(b) {
                    bm.set(b);
                }
            }
        }
        Insn::MatchAny => {
            for b in 0..=255u8 {
                bm.set(b);
            }
        }
        Insn::MatchAnyExceptLineTerminator => {
            for b in 0..=255u8 {
                if !ASCIICharProperties::is_line_terminator(b) {
                    bm.set(b);
                }
            }
        }
        Insn::ByteSeq(seq) if seq.bytes().len() == 1 => {
            bm.set(seq.bytes()[0]);
        }
        _ => return None,
    }
    Some(bm)
}

/// Detect trivial zero-capture, zero-general-loop patterns that can run
/// directly over ASCII byte slices without `BacktrackExecutor` or `rxjit`.
#[cfg(not(feature = "bounded-backtracking"))]
fn detect_ascii_fast(re: &CompiledRegex) -> Option<AsciiFast> {
    if re.groups != 0 || re.loops != 0 {
        return None;
    }
    let insns = &re.insns;
    match insns.as_slice() {
        // Single byte class anywhere: /\s/, /[A-Z]/, /[<>&\xA0]/, /[#.]/.
        [atom, Insn::Goal] => Some(AsciiFast::SingleByte(insn_to_ascii_bitmap(re, atom)?)),
        // Single byte class anchored at start: /^\s/, /^#/.
        [Insn::StartOfLine { multiline: false }, atom, Insn::Goal] => {
            Some(AsciiFast::AnchoredSingle(insn_to_ascii_bitmap(re, atom)?))
        }
        // ^C*$ or ^C+$ (unrolled or rolled).
        [
            Insn::StartOfLine { multiline: false },
            Insn::Loop1CharBody {
                min_iters,
                max_iters: usize::MAX,
                ..
            },
            atom,
            Insn::EndOfLine { multiline: false },
            Insn::Goal,
        ] if *min_iters <= 1 => Some(AsciiFast::AnchoredAll {
            bm: insn_to_ascii_bitmap(re, atom)?,
            non_empty: *min_iters == 1,
        }),
        [
            Insn::StartOfLine { multiline: false },
            atom1,
            Insn::Loop1CharBody {
                min_iters: 0,
                max_iters: usize::MAX,
                ..
            },
            atom2,
            Insn::EndOfLine { multiline: false },
            Insn::Goal,
        ] => {
            let bm1 = insn_to_ascii_bitmap(re, atom1)?;
            let bm2 = insn_to_ascii_bitmap(re, atom2)?;
            (bm1 == bm2).then_some(AsciiFast::AnchoredAll {
                bm: bm1,
                non_empty: true,
            })
        }
        // C+ (greedy unbounded run of one byte class): /\s+/, /\w+/, /\d+/.
        [
            Insn::Loop1CharBody {
                min_iters,
                max_iters: usize::MAX,
                greedy: true,
                ..
            },
            atom,
            Insn::Goal,
        ] if *min_iters >= 1 => Some(AsciiFast::SingleByteRun {
            bm: insn_to_ascii_bitmap(re, atom)?,
            min: *min_iters,
        }),
        _ => {
            // Unrolled C+ / C{k,}: [atom, ..., Loop1CharBody { min: 0, max: MAX, greedy: true }, atom, Goal].
            if insns.len() >= 4
                && insns.len() <= 8
                && matches!(insns.last(), Some(Insn::Goal))
                && matches!(
                    insns[insns.len() - 3],
                    Insn::Loop1CharBody {
                        min_iters: 0,
                        max_iters: usize::MAX,
                        greedy: true,
                        ..
                    }
                )
            {
                let loop_idx = insns.len() - 3;
                if let Some(bm) = insn_to_ascii_bitmap(re, &insns[loop_idx + 1]) {
                    let mut all_same = true;
                    for atom in &insns[..loop_idx] {
                        if insn_to_ascii_bitmap(re, atom) != Some(bm) {
                            all_same = false;
                            break;
                        }
                    }
                    if all_same {
                        return Some(AsciiFast::SingleByteRun { bm, min: loop_idx });
                    }
                }
            }
            // Anchored fixed-length sequence of 1..=8 byte classes: /^h[1-6]$/, /^div$/i.
            if insns.len() >= 4
                && insns.len() <= 11
                && matches!(insns[0], Insn::StartOfLine { multiline: false })
                && matches!(insns[insns.len() - 2], Insn::EndOfLine { multiline: false })
                && matches!(insns[insns.len() - 1], Insn::Goal)
            {
                let mut bms = Vec::new();
                for insn in &insns[1..insns.len() - 2] {
                    if let Insn::ByteSeq(seq) = insn {
                        for &b in seq.bytes() {
                            let mut bm = ByteBitmap::default();
                            bm.set(b);
                            bms.push(bm);
                        }
                    } else if let Some(bm) = insn_to_ascii_bitmap(re, insn) {
                        bms.push(bm);
                    } else {
                        return None;
                    }
                    if bms.len() > 8 {
                        return None;
                    }
                }
                if !bms.is_empty() {
                    return Some(AsciiFast::AnchoredSeq(bms.into_boxed_slice()));
                }
            }
            None
        }
    }
}

/// Compile the given IR to a CompiledRegex, giving up as soon as the program
/// would retain more than `max_bytes` (as `CompiledRegex::resident_bytes`
/// counts, before possessification and the lazily built tiers).
pub(crate) fn emit_limited(n: &ir::Regex, max_bytes: usize) -> Result<CompiledRegex, EmitError> {
    let mut emitter = Emitter {
        next_loop_id: 0,
        group_names: Vec::new(),
        in_lookbehind: false,
        bytes: 0,
        max_bytes,
        result: CompiledRegex {
            insns: Vec::new(),
            brackets: Vec::new(),
            loops: 0,
            groups: 0,
            group_names: None,
            flags: n.flags,
            start_pred: startpredicate::predicate_for_re(n),
            #[cfg(not(feature = "bounded-backtracking"))]
            ascii_fast: None,
            suffix_start: None,
            #[cfg(feature = "utf16")]
            unit_start: startpredicate::unit_filter_for_re(n),
            #[cfg(all(feature = "utf16", not(feature = "bounded-backtracking")))]
            anchored_first: startpredicate::anchored_first_ascii(n),
            #[cfg(all(not(feature = "utf16"), not(feature = "bounded-backtracking")))]
            anchored_first: None,
            #[cfg(all(feature = "utf16", feature = "rx-jit"))]
            ascii_run: crate::asciirun::derive(n),
            skip_hint_ip: None,
            #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
            rxjit: Default::default(),
        },
    };
    emitter.emit_node(&n.node)?;
    let mut result = emitter.result;
    // PATCH (see VENDORED.md): auto-possessify one-char greedy loops with a
    // provably disjoint follow; `ZIPP_NO_RX_POSSESS=1` disables the pass.
    if crate::possessify::enabled() {
        crate::possessify::apply(&mut result);
    }
    #[cfg(not(feature = "bounded-backtracking"))]
    {
        #[cfg(not(feature = "compact-utf16"))]
        {
            result.ascii_fast = detect_ascii_fast(&result)
                .or_else(|| crate::multilit::extract_exact_multilit(n, result.groups));
        }
        #[cfg(feature = "compact-utf16")]
        {
            result.ascii_fast = detect_ascii_fast(&result);
        }
    }
    // Populate group names, unless all are empty.
    debug_assert!(
        result.group_names.is_none(),
        "Group names should not be set"
    );
    if emitter.group_names.iter().any(|s| !s.is_empty()) {
        result.group_names = Some(Arc::from(emitter.group_names.into_boxed_slice()));
    }
    debug_assert!(
        result
            .group_names
            .as_deref()
            .is_none_or(|names| names.len() == result.groups as usize)
    );
    Ok(result)
}
