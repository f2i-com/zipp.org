//! Support for quickly finding potential match locations.
use crate::bytesearch::ByteBitmap;
use crate::codepointset;
use crate::insn::StartPredicate;
use crate::ir;
use crate::ir::Node;
use crate::unicode;
use crate::util::{add_utf8_first_bytes_to_bitmap, utf8_first_byte};
#[cfg(all(not(feature = "std"), not(feature = "compact-utf16")))]
use alloc::sync::Arc;
#[cfg(not(feature = "std"))]
use alloc::{boxed::Box, vec::Vec};
use memchr::memmem;
#[cfg(all(feature = "std", not(feature = "compact-utf16")))]
use std::sync::Arc;

/// Check if a node is anchored to the start of the line/string.
/// Returns true if the node begins with a StartOfLine anchor.
fn is_start_anchored(n: &Node) -> bool {
    match n {
        Node::Anchor {
            anchor_type: ir::AnchorType::StartOfLine,
            multiline,
        } => !multiline,
        Node::Cat(nodes) => {
            // Skip leading Empty nodes and check if the first substantive node is start-anchored.
            nodes
                .iter()
                .find(|node| !matches!(node, Node::Empty))
                .is_some_and(is_start_anchored)
        }
        Node::CaptureGroup { contents, .. } => is_start_anchored(contents),
        Node::Alt(left, right) => is_start_anchored(left) && is_start_anchored(right),
        // Other nodes are not anchored
        _ => false,
    }
}

/// Convert the code point set to a first-byte bitmap.
/// That is, make a list of all of the possible first bytes of every contained
/// code point, and store that in a bitmap.
fn cps_to_first_byte_bitmap(input: &codepointset::CodePointSet) -> Box<ByteBitmap> {
    let mut bitmap = Box::<ByteBitmap>::default();
    for iv in input.intervals() {
        add_utf8_first_bytes_to_bitmap(*iv, &mut bitmap);
    }
    bitmap
}

/// The "IR" for a start predicate.
enum AbstractStartPredicate {
    /// No predicate.
    Arbitrary,

    /// Sequence of non-empty bytes.
    Sequence(Vec<u8>),

    /// Set of bytes.
    Set(Box<ByteBitmap>),
}

impl AbstractStartPredicate {
    /// \return the disjunction of two predicates.
    /// That is, a predicate that matches x OR y.
    fn disjunction(x: Self, y: Self) -> Self {
        match (x, y) {
            (Self::Arbitrary, _) => Self::Arbitrary,
            (_, Self::Arbitrary) => Self::Arbitrary,

            (Self::Sequence(s1), Self::Sequence(s2)) => {
                // Compute the length of the shared prefix.
                let shared_len = s1.iter().zip(s2.iter()).take_while(|(a, b)| a == b).count();
                debug_assert!(s1[..shared_len] == s2[..shared_len]);
                if shared_len > 0 {
                    // Use the shared prefix.
                    Self::Sequence(s1[..shared_len].to_vec())
                } else {
                    // Use a set of their first byte.
                    Self::Set(Box::new(ByteBitmap::new(&[s1[0], s2[0]])))
                }
            }

            (Self::Set(mut s1), Self::Set(s2)) => {
                s1.bitor(s2.as_ref());
                Self::Set(s1)
            }

            (Self::Set(mut s1), Self::Sequence(s2)) => {
                // Add first byte to set.
                s1.set(s2[0]);
                Self::Set(s1)
            }

            (Self::Sequence(s1), Self::Set(mut s2)) => {
                s2.set(s1[0]);
                Self::Set(s2)
            }
        }
    }

    /// Resolve ourselves to a concrete start predicate.
    fn resolve_to_insn(self) -> StartPredicate {
        match self {
            Self::Arbitrary => StartPredicate::Arbitrary,
            Self::Sequence(vals) => match vals.len() {
                0 => StartPredicate::Arbitrary,
                1 => StartPredicate::ByteSet1([vals[0]]),
                _ => StartPredicate::ByteSeq(Box::new(memmem::Finder::new(&vals).into_owned())),
            },
            Self::Set(bm) => match bm.count_bits() {
                0 => StartPredicate::Arbitrary,
                1 => StartPredicate::ByteSet1(bm.as_array()),
                2 => StartPredicate::ByteSet2(bm.as_array()),
                3 => StartPredicate::ByteSet3(bm.as_array()),
                _ => StartPredicate::ByteBracket(*bm),
            },
        }
    }
}

/// Result of start-predicate analysis for a node.
enum Pred {
    /// Consumes nothing (zero-width assertion or empty node).
    Empty,
    /// May consume a byte matching the predicate, or consume nothing.
    Optional(AbstractStartPredicate),
    /// Always consumes a byte matching the predicate.
    Always(AbstractStartPredicate),
}

/// Append case-sensitive literal bytes from `node` into `out`.
/// Returns `true` iff the ENTIRE `node` was consumed (so following siblings
/// in a `Cat` are immediately contiguous with `out`); returns `false` if we
/// hit a non-literal node (partial prefix may still have been appended).
fn coalesce_literal_bytes(node: &Node, out: &mut Vec<u8>) -> bool {
    match node {
        Node::Empty | Node::Anchor { .. } | Node::WordBoundary { .. } => true,
        Node::LookaroundAssertion {
            negate, backwards, ..
        } => *backwards || *negate,
        Node::ByteSequence(bv) => {
            out.extend_from_slice(bv);
            true
        }
        &Node::Char { c, icase: false } => {
            if let Some(ch) = char::from_u32(c) {
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                true
            } else {
                false
            }
        }
        Node::CaptureGroup { contents, .. } => coalesce_literal_bytes(contents, out),
        Node::Cat(children) => {
            for ch in children {
                if !coalesce_literal_bytes(ch, out) {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

/// Compute any start-predicate for a node.
fn compute_start_predicate(n: &Node, unicode_mode: bool) -> Pred {
    let arbitrary = Pred::Always(AbstractStartPredicate::Arbitrary);
    match n {
        Node::ByteSequence(bytevec) => {
            if bytevec.is_empty() {
                Pred::Empty
            } else {
                Pred::Always(AbstractStartPredicate::Sequence(bytevec.clone()))
            }
        }
        Node::ByteSet(bytes) => Pred::Always(AbstractStartPredicate::Set(Box::new(
            ByteBitmap::new(bytes),
        ))),

        Node::Empty | Node::Anchor { .. } | Node::WordBoundary { .. } => Pred::Empty,
        Node::Goal => arbitrary,
        Node::BackRef { .. } | Node::NamedBackRef { .. } => arbitrary,

        Node::CharSet(chars) => {
            // Pick the first bytes out.
            let bytes = chars
                .iter()
                .map(|&c| utf8_first_byte(c))
                .collect::<Vec<_>>();
            Pred::Always(AbstractStartPredicate::Set(Box::new(ByteBitmap::new(
                &bytes,
            ))))
        }

        // Case-sensitive literal characters (kept as Node::Char when utf16 is enabled).
        &Node::Char { c, icase: false } => {
            if let Some(ch) = char::from_u32(c) {
                let mut buf = [0u8; 4];
                let bytes = ch.encode_utf8(&mut buf).as_bytes().to_vec();
                Pred::Always(AbstractStartPredicate::Sequence(bytes))
            } else {
                arbitrary
            }
        }
        &Node::Char { c, icase: true } => {
            let unfolded = if unicode_mode {
                unicode::unfold_char(c)
            } else {
                unicode::unfold_uppercase_char(c)
            };
            if unfolded.is_empty() {
                arbitrary
            } else {
                let bytes = unfolded
                    .iter()
                    .map(|&u| utf8_first_byte(u))
                    .collect::<Vec<_>>();
                Pred::Always(AbstractStartPredicate::Set(Box::new(ByteBitmap::new(
                    &bytes,
                ))))
            }
        }

        // Walk Cat skipping zero-width nodes, merging optional prefixes with what follows,
        // and coalescing adjacent literal Char / ByteSequence / pure-literal CaptureGroup
        // nodes into a longer sequence.
        Node::Cat(nodes) => {
            let mut acc: Option<AbstractStartPredicate> = None;
            let mut idx = 0usize;
            while idx < nodes.len() {
                // Fast path: when no optional prefix precedes us, coalesce adjacent
                // case-sensitive literal chars / byte sequences (looking through
                // capture groups and zero-width assertions) into one memmem needle.
                if acc.is_none() {
                    let mut seq = Vec::new();
                    let mut j = idx;
                    while j < nodes.len() {
                        // Don't skip a leading positive lookahead before any bytes
                        // have been collected so compute_start_predicate can inspect it.
                        if seq.is_empty()
                            && matches!(
                                &nodes[j],
                                Node::LookaroundAssertion {
                                    negate: false,
                                    backwards: false,
                                    ..
                                }
                            )
                        {
                            break;
                        }
                        if !coalesce_literal_bytes(&nodes[j], &mut seq) {
                            break;
                        }
                        j += 1;
                    }
                    if !seq.is_empty() {
                        return Pred::Always(AbstractStartPredicate::Sequence(seq));
                    }
                }
                match compute_start_predicate(&nodes[idx], unicode_mode) {
                    Pred::Empty => {}
                    Pred::Optional(p) => {
                        acc = Some(match acc {
                            Some(a) => AbstractStartPredicate::disjunction(a, p),
                            None => p,
                        });
                    }
                    Pred::Always(p) => {
                        return Pred::Always(match acc {
                            Some(a) => AbstractStartPredicate::disjunction(a, p),
                            None => p,
                        });
                    }
                }
                idx += 1;
            }
            match acc {
                Some(a) => Pred::Optional(a),
                None => Pred::Empty,
            }
        }

        // MatchAny (aka .) is too common to do a fast prefix search for.
        Node::MatchAny | Node::MatchAnyExceptLineTerminator => arbitrary,

        // Capture groups delegate to their contents.
        Node::CaptureGroup { contents, .. } => compute_start_predicate(contents, unicode_mode),

        // Positive lookaheads constrain the bytes at the current position; other
        // lookarounds impose no byte predicate here.
        Node::LookaroundAssertion {
            negate: false,
            backwards: false,
            contents,
            ..
        } => match compute_start_predicate(contents, unicode_mode) {
            Pred::Always(p) => Pred::Always(p),
            _ => Pred::Empty,
        },
        Node::LookaroundAssertion { .. } => Pred::Empty,

        Node::Loop { loopee, quant, .. } | Node::Loop1CharBody { loopee, quant } => {
            if quant.max == Some(0) {
                return Pred::Empty;
            }
            match compute_start_predicate(loopee, unicode_mode) {
                Pred::Empty => Pred::Empty,
                Pred::Always(p) if quant.min == 0 => Pred::Optional(p),
                Pred::Optional(p) => Pred::Optional(p),
                Pred::Always(p) => Pred::Always(p),
            }
        }

        // Disjunction of our two arms, preserving whether either arm can match empty.
        Node::Alt(left, right) => match (
            compute_start_predicate(left, unicode_mode),
            compute_start_predicate(right, unicode_mode),
        ) {
            (Pred::Empty, Pred::Empty) => Pred::Empty,
            (Pred::Empty, Pred::Always(p) | Pred::Optional(p))
            | (Pred::Always(p) | Pred::Optional(p), Pred::Empty) => Pred::Optional(p),
            (Pred::Always(x), Pred::Always(y)) => {
                Pred::Always(AbstractStartPredicate::disjunction(x, y))
            }
            (Pred::Always(x) | Pred::Optional(x), Pred::Always(y) | Pred::Optional(y)) => {
                Pred::Optional(AbstractStartPredicate::disjunction(x, y))
            }
        },

        // Brackets get a bitmap.
        Node::Bracket(bc) => {
            // If our bracket is inverted, construct the set of code points not contained.
            let storage;
            let cps = if bc.invert {
                storage = bc.cps.inverted();
                &storage
            } else {
                &bc.cps
            };
            let bitmap = cps_to_first_byte_bitmap(cps);
            Pred::Always(AbstractStartPredicate::Set(bitmap))
        }
    }
}

/// PATCH (perf, see VENDORED.md): the start search for UTF-16 and UCS-2
/// input. The byte predicates above only serve byte-element inputs, so a
/// non-ASCII subject ran a full match attempt at every position: `/\d+/g`
/// over 70 units of accented text made 70 attempts to find two digits. This
/// filter answers "can a match start with this code unit": a bit per unit
/// below 256, and above that a bit per high byte (a whole 256-unit page),
/// which is exact for the ASCII and Latin-1 punctuation that separates
/// words and still rules out whole scripts. A code point above the BMP
/// starts with its high surrogate, so it marks that surrogate's page. The
/// filter is a necessary condition only; every candidate still gets a full
/// attempt.
#[cfg(feature = "utf16")]
#[derive(Debug, Clone)]
pub struct UnitFilter {
    lo: [u64; 4],
    hi: [u64; 4],
    /// Exact start `u16` code units when the filter admits `1..=4` distinct
    /// units (e.g. `{'h','H'}` or `{'Σ','σ','ς'}`), enabling 8-unit SSE2 scans.
    /// `exact_len == 0` disables the exact-unit fast path.
    exact: [u16; 4],
    exact_len: u8,
    /// Whether any UTF-16 low surrogate (`0xDC00..=0xDFFF`) is accepted.
    has_low_surrogate: bool,
}

#[cfg(feature = "utf16")]
impl UnitFilter {
    #[inline(always)]
    pub fn contains(&self, u: u16) -> bool {
        let (map, b) = if u < 256 {
            (&self.lo, u as usize)
        } else {
            (&self.hi, (u >> 8) as usize)
        };
        (map[b >> 6] >> (b & 63)) & 1 != 0
    }

    #[inline(always)]
    pub fn has_low_surrogate(&self) -> bool {
        self.has_low_surrogate
    }

    /// Find the first `u16` unit in `units` accepted by this filter.
    #[inline]
    pub fn find_in_u16(&self, units: &[u16]) -> Option<usize> {
        match self.exact_len {
            1 => find_u16_1(self.exact[0], units),
            2 => find_u16_2(self.exact[0], self.exact[1], units),
            3 => find_u16_3(self.exact[0], self.exact[1], self.exact[2], units),
            4 => find_u16_4(self.exact, units),
            _ => units.iter().position(|&u| self.contains(u)),
        }
    }

    /// Units `a..=b` (both at most 0xFFFF).
    fn add_units(&mut self, a: u32, b: u32) {
        if a <= 0xDFFF && b >= 0xDC00 {
            self.has_low_surrogate = true;
        }
        let mut u = a;
        while u <= b && u < 256 {
            self.lo[(u >> 6) as usize] |= 1 << (u & 63);
            u += 1;
        }
        if b >= 256 {
            for page in (a.max(256) >> 8)..=(b >> 8) {
                self.hi[(page >> 6) as usize] |= 1 << (page & 63);
            }
        }
    }

    fn from_cps(cps: &codepointset::CodePointSet) -> Self {
        let mut f = UnitFilter {
            lo: [0; 4],
            hi: [0; 4],
            exact: [0; 4],
            exact_len: 0,
            has_low_surrogate: false,
        };
        let mut exact_ok = true;
        let push_exact = |u: u16, f: &mut UnitFilter, ok: &mut bool| {
            if !*ok {
                return;
            }
            let len = f.exact_len as usize;
            if f.exact[..len].contains(&u) {
                return;
            }
            if len < 4 {
                f.exact[len] = u;
                f.exact_len = (len + 1) as u8;
            } else {
                *ok = false;
                f.exact_len = 0;
            }
        };
        for iv in cps.intervals() {
            let (a, b) = (iv.first, iv.last);
            if a <= 0xFFFF {
                let hi_bmp = b.min(0xFFFF);
                f.add_units(a, hi_bmp);
                if exact_ok {
                    if hi_bmp - a >= 4 {
                        exact_ok = false;
                        f.exact_len = 0;
                    } else {
                        for u in a..=hi_bmp {
                            push_exact(u as u16, &mut f, &mut exact_ok);
                        }
                    }
                }
            }
            if b >= 0x1_0000 {
                let a_sup = a.max(0x1_0000);
                let hs_lo = 0xD800 + ((a_sup - 0x1_0000) >> 10);
                let hs_hi = 0xD800 + ((b - 0x1_0000) >> 10);
                f.add_units(hs_lo, hs_hi);
                if exact_ok {
                    if hs_hi - hs_lo >= 4 {
                        exact_ok = false;
                        f.exact_len = 0;
                    } else {
                        for u in hs_lo..=hs_hi {
                            push_exact(u as u16, &mut f, &mut exact_ok);
                        }
                    }
                }
            }
        }
        f
    }
}

/// The first unit equal to one of `ns`, eight at a time.
#[cfg(all(feature = "utf16", target_arch = "aarch64", not(feature = "prohibit-unsafe")))]
#[inline(always)]
fn find_u16_neon<const N: usize>(ns: [u16; N], units: &[u16]) -> Option<usize> {
    use core::arch::aarch64::*;
    let mut off = 0usize;
    // SAFETY: NEON is part of ARM64; every load is of eight units in `units`.
    unsafe {
        let n = ns.map(|u| vdupq_n_u16(u));
        while off + 8 <= units.len() {
            let v = vld1q_u16(units.as_ptr().add(off));
            let hit = n.iter().fold(vdupq_n_u16(0), |m, &n| vorrq_u16(m, vceqq_u16(v, n)));
            let mask = vget_lane_u64::<0>(vreinterpret_u64_u8(vmovn_u16(hit)));
            if mask != 0 {
                return Some(off + (mask.trailing_zeros() / 8) as usize);
            }
            off += 8;
        }
    }
    units[off..].iter().position(|u| ns.contains(u)).map(|at| off + at)
}

#[cfg(feature = "utf16")]
#[inline]
fn find_u16_1(n0: u16, units: &[u16]) -> Option<usize> {
    #[cfg(all(target_arch = "aarch64", not(feature = "prohibit-unsafe")))]
    if units.len() >= 8 {
        return find_u16_neon([n0], units);
    }
    #[cfg(all(target_arch = "x86_64", not(feature = "prohibit-unsafe")))]
    {
        if units.len() >= 8 {
            use core::arch::x86_64::*;
            unsafe {
                let v0 = _mm_set1_epi16(n0 as i16);
                let ptr = units.as_ptr();
                let len = units.len();
                let mut off = 0usize;
                while off + 8 <= len {
                    let v = _mm_loadu_si128(ptr.add(off) as *const __m128i);
                    let mask = _mm_movemask_epi8(_mm_cmpeq_epi16(v, v0)) as u32;
                    if mask != 0 {
                        return Some(off + (mask.trailing_zeros() as usize >> 1));
                    }
                    off += 8;
                }
                while off < len {
                    if *ptr.add(off) == n0 {
                        return Some(off);
                    }
                    off += 1;
                }
                return None;
            }
        }
    }
    units.iter().position(|&u| u == n0)
}

#[cfg(feature = "utf16")]
#[inline]
fn find_u16_2(n0: u16, n1: u16, units: &[u16]) -> Option<usize> {
    #[cfg(all(target_arch = "aarch64", not(feature = "prohibit-unsafe")))]
    if units.len() >= 8 {
        return find_u16_neon([n0, n1], units);
    }
    #[cfg(all(target_arch = "x86_64", not(feature = "prohibit-unsafe")))]
    {
        if units.len() >= 8 {
            use core::arch::x86_64::*;
            unsafe {
                let v0 = _mm_set1_epi16(n0 as i16);
                let v1 = _mm_set1_epi16(n1 as i16);
                let ptr = units.as_ptr();
                let len = units.len();
                let mut off = 0usize;
                while off + 8 <= len {
                    let v = _mm_loadu_si128(ptr.add(off) as *const __m128i);
                    let hit = _mm_or_si128(_mm_cmpeq_epi16(v, v0), _mm_cmpeq_epi16(v, v1));
                    let mask = _mm_movemask_epi8(hit) as u32;
                    if mask != 0 {
                        return Some(off + (mask.trailing_zeros() as usize >> 1));
                    }
                    off += 8;
                }
                while off < len {
                    let u = *ptr.add(off);
                    if u == n0 || u == n1 {
                        return Some(off);
                    }
                    off += 1;
                }
                return None;
            }
        }
    }
    units.iter().position(|&u| u == n0 || u == n1)
}

#[cfg(feature = "utf16")]
#[inline]
fn find_u16_3(n0: u16, n1: u16, n2: u16, units: &[u16]) -> Option<usize> {
    #[cfg(all(target_arch = "aarch64", not(feature = "prohibit-unsafe")))]
    if units.len() >= 8 {
        return find_u16_neon([n0, n1, n2], units);
    }
    #[cfg(all(target_arch = "x86_64", not(feature = "prohibit-unsafe")))]
    {
        if units.len() >= 8 {
            use core::arch::x86_64::*;
            unsafe {
                let v0 = _mm_set1_epi16(n0 as i16);
                let v1 = _mm_set1_epi16(n1 as i16);
                let v2 = _mm_set1_epi16(n2 as i16);
                let ptr = units.as_ptr();
                let len = units.len();
                let mut off = 0usize;
                while off + 8 <= len {
                    let v = _mm_loadu_si128(ptr.add(off) as *const __m128i);
                    let hit = _mm_or_si128(
                        _mm_or_si128(_mm_cmpeq_epi16(v, v0), _mm_cmpeq_epi16(v, v1)),
                        _mm_cmpeq_epi16(v, v2),
                    );
                    let mask = _mm_movemask_epi8(hit) as u32;
                    if mask != 0 {
                        return Some(off + (mask.trailing_zeros() as usize >> 1));
                    }
                    off += 8;
                }
                while off < len {
                    let u = *ptr.add(off);
                    if u == n0 || u == n1 || u == n2 {
                        return Some(off);
                    }
                    off += 1;
                }
                return None;
            }
        }
    }
    units.iter().position(|&u| u == n0 || u == n1 || u == n2)
}

#[cfg(feature = "utf16")]
#[inline]
fn find_u16_4(ns: [u16; 4], units: &[u16]) -> Option<usize> {
    #[cfg(all(target_arch = "aarch64", not(feature = "prohibit-unsafe")))]
    if units.len() >= 8 {
        return find_u16_neon(ns, units);
    }
    #[cfg(all(target_arch = "x86_64", not(feature = "prohibit-unsafe")))]
    {
        if units.len() >= 8 {
            use core::arch::x86_64::*;
            unsafe {
                let v0 = _mm_set1_epi16(ns[0] as i16);
                let v1 = _mm_set1_epi16(ns[1] as i16);
                let v2 = _mm_set1_epi16(ns[2] as i16);
                let v3 = _mm_set1_epi16(ns[3] as i16);
                let ptr = units.as_ptr();
                let len = units.len();
                let mut off = 0usize;
                while off + 8 <= len {
                    let v = _mm_loadu_si128(ptr.add(off) as *const __m128i);
                    let hit = _mm_or_si128(
                        _mm_or_si128(_mm_cmpeq_epi16(v, v0), _mm_cmpeq_epi16(v, v1)),
                        _mm_or_si128(_mm_cmpeq_epi16(v, v2), _mm_cmpeq_epi16(v, v3)),
                    );
                    let mask = _mm_movemask_epi8(hit) as u32;
                    if mask != 0 {
                        return Some(off + (mask.trailing_zeros() as usize >> 1));
                    }
                    off += 8;
                }
                while off < len {
                    let u = *ptr.add(off);
                    if u == ns[0] || u == ns[1] || u == ns[2] || u == ns[3] {
                        return Some(off);
                    }
                    off += 1;
                }
                return None;
            }
        }
    }
    units
        .iter()
        .position(|&u| u == ns[0] || u == ns[1] || u == ns[2] || u == ns[3])
}

/// What a node says about the first element of a match it takes part in.
#[cfg(feature = "utf16")]
enum First {
    /// Consumes nothing (an assertion, the empty string).
    Zero,
    /// No constraint.
    Any,
    /// Consumes an element from the set, or nothing at all.
    Opt(codepointset::CodePointSet),
    /// Consumes an element, always one from the set.
    Set(codepointset::CodePointSet),
}

#[cfg(feature = "utf16")]
fn first_elements(n: &Node, unicode_mode: bool) -> First {
    use codepointset::{CodePointSet, Interval};
    let one = |c: u32| {
        let mut s = CodePointSet::new();
        s.add(Interval::new(c, c));
        s
    };
    match n {
        Node::Empty | Node::Anchor { .. } | Node::WordBoundary { .. } => First::Zero,
        Node::Goal | Node::BackRef { .. } | Node::NamedBackRef { .. } => First::Any,
        &Node::Char { c, icase: true } => {
            let unfolded = if unicode_mode {
                unicode::unfold_char(c)
            } else {
                unicode::unfold_uppercase_char(c)
            };
            if unfolded.is_empty() {
                First::Any
            } else {
                let mut s = CodePointSet::new();
                for u in unfolded {
                    s.add(Interval::new(u, u));
                }
                First::Set(s)
            }
        }
        &Node::Char { c, icase: false } => First::Set(one(c)),
        Node::CharSet(chars) => {
            let mut s = CodePointSet::new();
            for &c in chars {
                s.add(Interval::new(c, c));
            }
            First::Set(s)
        }
        // Byte nodes belong to byte programs; only an ASCII byte names its
        // character.
        Node::ByteSequence(bytes) => match bytes.first() {
            Some(&b) if b < 0x80 => First::Set(one(u32::from(b))),
            _ => First::Any,
        },
        Node::ByteSet(bytes) if bytes.iter().all(|&b| b < 0x80) => {
            let mut s = CodePointSet::new();
            for &b in bytes {
                s.add(Interval::new(u32::from(b), u32::from(b)));
            }
            First::Set(s)
        }
        Node::ByteSet(_) => First::Any,
        Node::MatchAny | Node::MatchAnyExceptLineTerminator => First::Any,
        Node::Bracket(bc) => First::Set(if bc.invert {
            bc.cps.inverted()
        } else {
            bc.cps.clone()
        }),
        Node::Cat(nodes) => {
            let mut acc: Option<CodePointSet> = None;
            for node in nodes {
                match first_elements(node, unicode_mode) {
                    First::Zero => {}
                    First::Any => return First::Any,
                    First::Opt(s) => match &mut acc {
                        Some(a) => a.add_set(s),
                        None => acc = Some(s),
                    },
                    First::Set(s) => {
                        return First::Set(match acc {
                            Some(mut a) => {
                                a.add_set(s);
                                a
                            }
                            None => s,
                        });
                    }
                }
            }
            match acc {
                Some(a) => First::Opt(a),
                None => First::Zero,
            }
        }
        Node::Alt(left, right) => match (
            first_elements(left, unicode_mode),
            first_elements(right, unicode_mode),
        ) {
            (First::Any, _) | (_, First::Any) => First::Any,
            (First::Zero, First::Zero) => First::Zero,
            (First::Zero, First::Set(s) | First::Opt(s))
            | (First::Set(s) | First::Opt(s), First::Zero) => First::Opt(s),
            (First::Set(mut a), First::Set(b)) => {
                a.add_set(b);
                First::Set(a)
            }
            (First::Set(mut a) | First::Opt(mut a), First::Set(b) | First::Opt(b)) => {
                a.add_set(b);
                First::Opt(a)
            }
        },
        Node::CaptureGroup { contents, .. } => first_elements(contents, unicode_mode),
        // A positive lookahead's first element is the one at this position;
        // a lookbehind or a negated assertion says nothing about it.
        Node::LookaroundAssertion {
            negate: false,
            backwards: false,
            contents,
            ..
        } => match first_elements(contents, unicode_mode) {
            First::Set(s) => First::Set(s),
            _ => First::Zero,
        },
        Node::LookaroundAssertion { .. } => First::Zero,
        Node::Loop { loopee, quant, .. } | Node::Loop1CharBody { loopee, quant } => {
            match first_elements(loopee, unicode_mode) {
                First::Set(s) if quant.min == 0 => First::Opt(s),
                other => other,
            }
        }
    }
}

/// The UTF-16 / UCS-2 start filter for a regex, when every match must begin
/// with an element the filter can rule on (see [`UnitFilter`]).
#[cfg(feature = "utf16")]
pub fn unit_filter_for_re(re: &ir::Regex) -> Option<Box<UnitFilter>> {
    match first_elements(&re.node, re.flags.unicode_mode()) {
        First::Set(s) => {
            let f = UnitFilter::from_cps(&s);
            // Every unit passes: the filter would only cost its lookups.
            let all = f.lo.iter().all(|&w| w == u64::MAX)
                && f.hi.iter().enumerate().all(|(i, &w)| w | u64::from(i == 0) == u64::MAX);
            (!all).then(|| Box::new(f))
        }
        _ => None,
    }
}

/// The ASCII characters a match of a start-anchored regex can begin with,
/// one bit each, when every match begins with a character of a known set
/// (`/^([a-z_]+)=(.*)$/`: a letter or `_`; `/^-?[0-9]+$/`: `-` or a digit).
///
/// A start-anchored pattern has no search to speed up, so it carries no
/// first-byte predicate: every call ran the program to learn what the
/// subject's first byte already said. `None` when the pattern is not
/// anchored to the start of input, when a match may be empty or begin with
/// anything, and when every ASCII character can begin one.
#[cfg(all(feature = "utf16", not(feature = "bounded-backtracking")))]
pub fn anchored_first_ascii(re: &ir::Regex) -> Option<[u64; 2]> {
    if !is_start_anchored(&re.node) || re.flags.multiline {
        return None;
    }
    let First::Set(set) = first_elements(&re.node, re.flags.unicode_mode()) else {
        return None;
    };
    let mut bits = [0u64; 2];
    for iv in set.intervals() {
        let mut c = iv.first;
        while c <= iv.last && c < 128 {
            bits[(c >> 6) as usize] |= 1 << (c & 63);
            c += 1;
        }
    }
    (bits != [u64::MAX; 2]).then_some(bits)
}

/// \return the start predicate for a Regex.
pub fn predicate_for_re(re: &ir::Regex) -> StartPredicate {
    let unicode_mode = re.flags.unicode_mode();
    // Check if the regex is anchored to the start - if so, we can optimize
    // by avoiding string searching entirely. However, only do this when
    // multiline mode is disabled, since in multiline mode ^ can match
    // at the beginning of any line, not just the string start.
    if is_start_anchored(&re.node) && !re.flags.multiline {
        #[cfg(not(feature = "compact-utf16"))]
        if let Some(dfa) = crate::multilit::extract_multi_lit_dfa(&re.node, unicode_mode) {
            return StartPredicate::StartAnchoredMultiLit(Arc::new(dfa));
        }
        return StartPredicate::StartAnchored;
    }

    match compute_start_predicate(&re.node, unicode_mode) {
        Pred::Always(AbstractStartPredicate::Sequence(seq)) if seq.len() >= 2 => {
            AbstractStartPredicate::Sequence(seq).resolve_to_insn()
        }
        Pred::Always(p) => {
            #[cfg(not(feature = "compact-utf16"))]
            if let Some(dfa) = crate::multilit::extract_multi_lit_dfa(&re.node, unicode_mode) {
                return StartPredicate::MultiLiteral(Arc::new(dfa));
            }
            p.resolve_to_insn()
        }
        Pred::Empty | Pred::Optional(_) => StartPredicate::Arbitrary,
    }
}

#[cfg(all(test, feature = "utf16"))]
mod unit_search_tests {
    use super::{find_u16_1, find_u16_2, find_u16_3, find_u16_4};

    /// The block searches against a unit at a time: every length to 40, few
    /// enough distinct units that hits fall everywhere, and units that share
    /// a byte with the ones looked for.
    #[test]
    fn unit_searches_find_what_a_unit_loop_finds() {
        let units = [0u16, 0x41, 0x4100, 0x4141, 0xD83D, 0xDE00, 0xFFFF, 0x2028];
        let mut x = 0x2545_F491u32;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            units[(x >> 9) as usize % units.len()]
        };
        for round in 0..600 {
            let ns = [next(), next(), next(), next()];
            for len in 0..=40 {
                let mut hay: [u16; 40] = core::array::from_fn(|_| next());
                if round % 2 == 0 {
                    hay.fill(0x5A5A);
                    hay[(round / 2 + len) % 40] = ns[round % 4];
                }
                let hay = &hay[..len];
                let want = |k: usize| hay.iter().position(|u| ns[..k].contains(u));
                assert_eq!(find_u16_1(ns[0], hay), want(1), "{ns:x?} {hay:x?}");
                assert_eq!(find_u16_2(ns[0], ns[1], hay), want(2), "{ns:x?} {hay:x?}");
                assert_eq!(find_u16_3(ns[0], ns[1], ns[2], hay), want(3), "{ns:x?} {hay:x?}");
                assert_eq!(find_u16_4(ns, hay), want(4), "{ns:x?} {hay:x?}");
            }
        }
    }
}
