#![cfg_attr(feature = "compact-utf16", allow(dead_code))]

use crate::bytesearch::{ByteArraySet, ByteSet, SmallArraySet, charset_contains};
use crate::cursor;
use crate::cursor::Direction;
use crate::indexing::{ElementType, InputIndexer};
use crate::insn::{CompiledRegex, Insn, MAX_CHAR_SET_LENGTH};
use crate::matchers::CharProperties;
use crate::types::BracketContents;

/// A trait for things that match a single Element.
pub trait SingleCharMatcher<Input: InputIndexer, Dir: Direction> {
    /// \return whether we match the character at the given position, advancing
    /// the position if so. On a false return, the position is unspecified.
    fn matches(&self, input: &Input, dir: Dir, pos: &mut Input::Position) -> bool;

    /// Stop before a mismatch, including a failed read at end of input.
    /// The caller caps the run by its allowance and charges any final miss.
    #[cfg(feature = "compact-utf16")]
    #[inline(always)]
    fn scan(
        &self,
        input: &Input,
        dir: Dir,
        pos: Input::Position,
        limit: usize,
    ) -> (Input::Position, usize) {
        scan_matches(self, input, dir, pos, limit)
    }
}

#[cfg(feature = "compact-utf16")]
#[inline(always)]
fn scan_matches<Input: InputIndexer, Dir: Direction>(
    matcher: &(impl SingleCharMatcher<Input, Dir> + ?Sized),
    input: &Input,
    dir: Dir,
    mut pos: Input::Position,
    limit: usize,
) -> (Input::Position, usize) {
    for matched in 0..limit {
        let saved = pos;
        if !matcher.matches(input, dir, &mut pos) {
            return (saved, matched);
        }
    }
    (pos, limit)
}

/// Insn::Char
pub struct Char<Input: InputIndexer> {
    pub c: Input::Element,
}
impl<Input: InputIndexer, Dir: Direction> SingleCharMatcher<Input, Dir> for Char<Input> {
    #[inline(always)]
    fn matches(&self, input: &Input, dir: Dir, pos: &mut Input::Position) -> bool {
        match cursor::next(input, dir, pos) {
            Some(c2) => c2 == self.c,
            _ => false,
        }
    }
}

/// Insn::CharICase
pub struct CharICase<Input: InputIndexer> {
    pub c: Input::Element,
}
impl<Input: InputIndexer, Dir: Direction> SingleCharMatcher<Input, Dir> for CharICase<Input> {
    #[inline(always)]
    fn matches(&self, input: &Input, dir: Dir, pos: &mut Input::Position) -> bool {
        match cursor::next(input, dir, pos) {
            Some(c2) => c2 == self.c || input.fold(c2) == self.c,
            _ => false,
        }
    }
}

/// Insn::CharSet
pub struct CharSet<'a> {
    pub chars: &'a [u32; MAX_CHAR_SET_LENGTH],
}

impl<Input: InputIndexer, Dir: Direction> SingleCharMatcher<Input, Dir> for CharSet<'_> {
    #[inline(always)]
    fn matches(&self, input: &Input, dir: Dir, pos: &mut Input::Position) -> bool {
        match cursor::next(input, dir, pos) {
            Some(c) => charset_contains(self.chars, c.as_u32()),
            None => false,
        }
    }
}

// Folding a short class can leave more singletons than fit in a
// CharSet instruction. Flatten them once for a run without increasing
// the size of every Insn. Duplicate padding does not change membership.
#[cfg(feature = "compact-utf16")]
struct SmallSet([[u32; MAX_CHAR_SET_LENGTH]; 2]);

#[cfg(feature = "compact-utf16")]
impl SmallSet {
    #[inline(always)]
    fn contains(&self, cp: u32) -> bool {
        // Values are sorted and padded with the last member. Only one
        // half can contain the queried value.
        let second = cp > self.0[0][MAX_CHAR_SET_LENGTH - 1];
        charset_contains(&self.0[usize::from(second)], cp)
    }
}

#[cfg(feature = "compact-utf16")]
impl<Input: InputIndexer, Dir: Direction> SingleCharMatcher<Input, Dir> for SmallSet {
    #[inline(always)]
    fn matches(&self, input: &Input, dir: Dir, pos: &mut Input::Position) -> bool {
        cursor::next(input, dir, pos).is_some_and(|c| self.contains(c.as_u32()))
    }
}

/// Insn::Bracket
pub struct Bracket<'a> {
    pub bc: &'a BracketContents,
}

impl<Input: InputIndexer, Dir: Direction> SingleCharMatcher<Input, Dir> for Bracket<'_> {
    #[inline(always)]
    fn matches(&self, input: &Input, dir: Dir, pos: &mut Input::Position) -> bool {
        match cursor::next(input, dir, pos) {
            Some(c) => Input::CharProps::bracket(self.bc, c),
            _ => false,
        }
    }
}

/// Insn::MatchAny
pub struct MatchAny {}
impl MatchAny {
    pub fn new() -> Self {
        Self {}
    }
}
impl<Input: InputIndexer, Dir: Direction> SingleCharMatcher<Input, Dir> for MatchAny {
    #[inline(always)]
    fn matches(&self, input: &Input, dir: Dir, pos: &mut Input::Position) -> bool {
        // If there is a character, it counts as a match.
        cursor::next(input, dir, pos).is_some()
    }
}

/// Insn::MatchAnyExceptLineTerminator
pub struct MatchAnyExceptLineTerminator {}
impl MatchAnyExceptLineTerminator {
    pub fn new() -> Self {
        Self {}
    }
}
impl<Input: InputIndexer, Dir: Direction> SingleCharMatcher<Input, Dir>
    for MatchAnyExceptLineTerminator
{
    #[inline(always)]
    fn matches(&self, input: &Input, dir: Dir, pos: &mut Input::Position) -> bool {
        match cursor::next(input, dir, pos) {
            Some(c2) => !Input::CharProps::is_line_terminator(c2),
            _ => false,
        }
    }
}

/// Any ByteSet may match a single char.
pub struct MatchByteSet<'a, Bytes: ByteSet> {
    pub bytes: &'a Bytes,
}

impl<Input: InputIndexer, Dir: Direction, Bytes: ByteSet> SingleCharMatcher<Input, Dir>
    for MatchByteSet<'_, Bytes>
{
    #[inline(always)]
    fn matches(&self, input: &Input, dir: Dir, pos: &mut Input::Position) -> bool {
        if Input::CODE_UNITS_ARE_BYTES {
            // Code units are bytes so we can skip decoding the full element.
            cursor::next_byte(input, dir, pos).is_some_and(|b| self.bytes.contains(b))
        } else {
            // Must decode the full element.
            cursor::next(input, dir, pos)
                .and_then(|c| c.as_u32().try_into().ok())
                .is_some_and(|c| self.bytes.contains(c))
        }
    }
}

/// Provide a variant for ByteArraySet where we hold it directly.
/// The arrays are small and so we don't want to indirect through a pointer.
pub struct MatchByteArraySet<ArraySet: SmallArraySet>(pub ByteArraySet<ArraySet>);

impl<Input: InputIndexer, Dir: Direction, ArraySet: SmallArraySet> SingleCharMatcher<Input, Dir>
    for MatchByteArraySet<ArraySet>
{
    #[inline(always)]
    fn matches(&self, input: &Input, dir: Dir, pos: &mut Input::Position) -> bool {
        if let Some(b) = cursor::next_byte(input, dir, pos) {
            self.0.contains(b)
        } else {
            false
        }
    }
}

/// A byte sequence instruction may be the body of a one-character loop: the
/// UTF-8 encoding of one character (at most four bytes).
pub struct MatchByteSeq<'a>(pub &'a [u8]);

impl<Input: InputIndexer, Dir: Direction> SingleCharMatcher<Input, Dir> for MatchByteSeq<'_> {
    #[inline(always)]
    fn matches(&self, input: &Input, dir: Dir, pos: &mut Input::Position) -> bool {
        debug_assert!(
            self.0.len() <= 4,
            "This looks like it could match more than one char"
        );
        input.match_bytes(dir, pos, self.0)
    }
}

/// Whichever one-character instruction `insn` is, decided per character: the
/// body of a one-character loop that runs right to left (in a lookbehind).
/// One matcher for every body keeps the loop machinery from being built
/// again, for that direction, for each matcher type above.
#[derive(Clone, Copy)]
pub struct Dyn<'a> {
    pub re: &'a CompiledRegex,
    pub insn: &'a Insn,
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn dyn_matches_cp(re: &CompiledRegex, insn: &Insn, c: u32) -> bool {
    match insn {
        &Insn::Bracket(idx) => {
            let bc = &re.brackets[idx];
            if bc.cps.contains(c) {
                !bc.invert
            } else {
                bc.invert
            }
        }
        Insn::AsciiBracket(bytes) => c < 128 && bytes.contains(c as u8),
        Insn::MatchAny => true,
        Insn::MatchAnyExceptLineTerminator => !matches!(c, 0x000A | 0x000D | 0x2028 | 0x2029),
        Insn::CharSet(chars) => charset_contains(chars, c),
        _ => unreachable!("Missing SCM"),
    }
}

/// A literal or a range within one 1024-code-point block fixes the high
/// surrogate. Check the two units directly, counting one attempt per pair.
#[cfg(feature = "compact-utf16")]
fn pair_run(text: &[u16], limit: usize, first: u32, last: u32, forward: bool) -> usize {
    debug_assert!(first >= 0x10000 && first >> 10 == last >> 10);
    let high = 0xd800 + ((first - 0x10000) >> 10) as u16;
    let low = 0xdc00 + (first & 0x3ff) as u16;
    let width = (last - first) as u16;
    if forward {
        text.chunks_exact(2)
            .take(limit)
            .take_while(|p| p[0] == high && p[1].wrapping_sub(low) <= width)
            .count()
    } else {
        // An odd number of preceding units must not change pair alignment.
        text.rchunks_exact(2)
            .take(limit)
            .take_while(|p| p[1].wrapping_sub(low) <= width && p[0] == high)
            .count()
    }
}

/// Return the units and iterations consumed by a forward dot repeat.
/// In code-unit mode every match is one unit, even for a surrogate pair.
#[cfg(feature = "compact-utf16")]
fn dot_run(text: &[u16], combine: bool, all: bool, limit: usize) -> (usize, usize) {
    let line = |c| matches!(c, 10 | 13 | 0x2028 | 0x2029);
    if !combine {
        let text = &text[..text.len().min(limit)];
        let n = if all {
            text.len()
        } else {
            text.iter().position(|&c| line(c)).unwrap_or(text.len())
        };
        return (n, n);
    }
    // A run of pairs contains no line terminators. Scan it with a fixed
    // stride, then resume at the first BMP character or lone surrogate.
    let mut count = text.chunks_exact(2)
        .take(limit)
        .take_while(|p| p[0] & 0xfc00 == 0xd800 && p[1] & 0xfc00 == 0xdc00)
        .count();
    let mut units = count * 2;
    while count < limit && let Some(&c) = text.get(units) {
        if c & 0xfc00 == 0xd800 && text.get(units + 1).is_some_and(|v| v & 0xfc00 == 0xdc00) {
            // Both units form a single non-line-terminator.
            units += 2;
        } else {
            if !all && line(c) {
                break;
            }
            units += 1;
        }
        count += 1;
    }
    (units, count)
}

impl<Input: InputIndexer, Dir: Direction> SingleCharMatcher<Input, Dir> for Dyn<'_> {
    // Decode the common forward repeat bodies once per run. Keep the budget
    // and backtracking machinery shared in both directions.
    #[cfg(feature = "compact-utf16")]
    #[inline(always)]
    fn scan(
        &self,
        input: &Input,
        dir: Dir,
        pos: Input::Position,
        limit: usize,
    ) -> (Input::Position, usize) {
        if let &Insn::Char(cp) = self.insn
            && (0x10000..=0x10ffff).contains(&cp)
            && let Some((text, true)) = input.utf16_units()
        {
            let i = input.pos_to_offset(pos);
            let rest = if Dir::FORWARD { &text[i..] } else { &text[..i] };
            let n = pair_run(rest, limit, cp, cp, Dir::FORWARD);
            let end = if Dir::FORWARD { pos + 2 * n } else { pos - 2 * n };
            return (end, n);
        }
        if Dir::FORWARD {
            match self.insn {
                &Insn::Char(cp) => {
                    if let Some(c) = <Input::Element as ElementType>::try_from(cp) {
                        return Char { c }.scan(input, dir, pos, limit);
                    }
                    return (pos, 0);
                }
                Insn::ByteSeq(seq) if seq.bytes().len() == 1 && Input::ASCII_ELEMENTS => {
                    if let Some(subject) = input.ascii_bytes() {
                        let rest = &subject[input.pos_to_offset(pos)..];
                        let bytes = &rest[..limit.min(rest.len())];
                        let n = bytes.iter().position(|&b| b != seq.bytes()[0]).unwrap_or(bytes.len());
                        return (pos + n, n);
                    }
                }
                Insn::AsciiBracket(bytes) => {
                    if let Some(subject) = input.ascii_bytes() {
                        let rest = &subject[input.pos_to_offset(pos)..];
                        let matched = bytes.prefix_len(&rest[..limit.min(rest.len())]);
                        return (pos + matched, matched);
                    }
                    return MatchByteSet { bytes }.scan(input, dir, pos, limit);
                }
                &Insn::Bracket(idx) => {
                    let bc = &self.re.brackets[idx];
                    let ranges = bc.cps.intervals();
                    let units = || input.utf16_units().map(|(text, combine)| {
                        (&text[input.pos_to_offset(pos)..], combine)
                    });
                    if !bc.invert
                        && let [range] = ranges
                        && let Some((text, combine)) = units()
                    {
                        // In code-unit mode a surrogate is just another unit.
                        // In Unicode mode only a BMP class disjoint from the
                        // surrogates can use the one-unit scan.
                        if !combine || range.last < 0xd800
                            || (range.first > 0xdfff && range.last <= 0xffff)
                        {
                            let text = &text[..text.len().min(limit)];
                            let width = range.last - range.first;
                            let n = text.iter()
                                .position(|&u| u32::from(u).wrapping_sub(range.first) > width)
                                .unwrap_or(text.len());
                            return (pos + n, n);
                        }
                        if range.first >= 0x10000 && range.last <= 0x10ffff
                            && range.first >> 10 == range.last >> 10
                        {
                            let n = pair_run(text, limit, range.first, range.last, true);
                            return (pos + 2 * n, n);
                        }
                    }
                    if !bc.invert && limit >= 8 && (2..=2 * MAX_CHAR_SET_LENGTH).contains(&ranges.len()) {
                        let last = ranges[ranges.len() - 1].first;
                        let mut set = SmallSet([[last; MAX_CHAR_SET_LENGTH]; 2]);
                        if ranges.iter().zip(set.0.iter_mut().flatten()).all(|(r, out)| {
                            *out = r.first;
                            r.first == r.last
                        }) {
                            if let Some((text, _)) = units()
                                && ranges.iter().all(|r| r.first < 0xd800 || (0xe000..=0xffff).contains(&r.first))
                            {
                                let text = &text[..text.len().min(limit)];
                                let n = text.iter()
                                    .position(|&u| !set.contains(u32::from(u)))
                                    .unwrap_or(text.len());
                                return (pos + n, n);
                            }
                            return set.scan(input, dir, pos, limit);
                        }
                    }
                    return Bracket { bc }.scan(input, dir, pos, limit);
                }
                Insn::MatchAny | Insn::MatchAnyExceptLineTerminator => {
                    let all = matches!(self.insn, Insn::MatchAny);
                    if let Some((text, combine)) = input.utf16_units() {
                        let rest = &text[input.pos_to_offset(pos)..];
                        let (units, n) = dot_run(rest, combine, all, limit);
                        return (pos + units, n);
                    }
                    if all {
                        return MatchAny::new().scan(input, dir, pos, limit);
                    }
                    return MatchAnyExceptLineTerminator::new().scan(input, dir, pos, limit);
                }
                Insn::CharSet(chars) => return CharSet { chars }.scan(input, dir, pos, limit),
                _ => {}
            }
        }
        scan_matches(self, input, dir, pos, limit)
    }

    fn matches(&self, input: &Input, dir: Dir, pos: &mut Input::Position) -> bool {
        match self.insn {
            &Insn::Char(target) => cursor::next(input, dir, pos).is_some_and(|c| c.as_u32() == target),
            // `back_step` can also supply multi-byte literals.
            Insn::ByteSeq(seq) => input.match_bytes(dir, pos, seq.bytes()),
            Insn::ByteSet2(_) | Insn::ByteSet3(_) | Insn::ByteSet4(_) => {
                cursor::next_byte(input, dir, pos).is_some_and(|b| match self.insn {
                    Insn::ByteSet2(bytes) => bytes.contains(b),
                    Insn::ByteSet3(bytes) => bytes.contains(b),
                    Insn::ByteSet4(bytes) => bytes.contains(b),
                    _ => unreachable!(),
                })
            }
            &Insn::CharICase(c) => match <Input::Element as ElementType>::try_from(c) {
                Some(c) => CharICase::<Input> { c }.matches(input, dir, pos),
                None => false,
            },
            insn => cursor::next(input, dir, pos)
                .is_some_and(|c| dyn_matches_cp(self.re, insn, c.as_u32())),
        }
    }
}
