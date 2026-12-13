//! Fail-closed ASCII start prefilters derived from a required literal which is
//! more selective than the ordinary first-byte predicate.
//!
//! Planning happens on the parser IR before loop unrolling.  The owned plan is
//! attached only by `Regex::from_unicode_byteopt`, so UTF-8/UTF-16/UCS-2
//! programs cannot accidentally use byte-element reasoning.

use crate::bytesearch::ByteBitmap;
use crate::ir::{Node, Quantifier, Regex};
use memchr::memmem;

#[cfg(not(feature = "std"))]
use alloc::{boxed::Box, vec::Vec};

/// Maximum literal size admitted by this narrow planner.  Larger literals
/// already have a strong ordinary start predicate and do not justify another
/// owned finder.
const MAX_LITERAL_LEN: usize = 64;

/// Maximum number of class bytes the executor will inspect behind a delimiter.
/// If an unbounded (or wider) run reaches this cap while another class byte is
/// still available, execution abandons the prefilter *without advancing* and
/// resumes the incumbent search from the original start.
pub(crate) const MAX_BACKSCAN: usize = 64;

#[derive(Debug, Clone)]
pub(crate) struct Literal {
    finder: Box<memmem::Finder<'static>>,
}

impl Literal {
    fn new(bytes: Vec<u8>) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > MAX_LITERAL_LEN || !bytes.is_ascii() {
            return None;
        }
        let finder = Box::new(memmem::Finder::new(&bytes).into_owned());
        Some(Self { finder })
    }

    #[inline(always)]
    pub(crate) fn finder(&self) -> &memmem::Finder<'static> {
        self.finder.as_ref()
    }

    pub(crate) fn resident_bytes(&self) -> usize {
        core::mem::size_of::<memmem::Finder<'static>>().saturating_add(self.finder.needle().len())
    }

    #[cfg(test)]
    fn bytes(&self) -> &[u8] {
        self.finder.needle()
    }
}

/// Outcome of searching `bytes[start..]` with a `suffix_start::Plan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ByteSuffixSearch {
    /// Try matching at `candidate`; if that attempt fails, resume the plan at
    /// `fail_resume`.
    Found {
        candidate: usize,
        fail_resume: usize,
    },
    /// No further match can exist in `bytes[start..]`.
    Exhausted,
    /// Backscan hit `MAX_BACKSCAN` on an unbounded run; abandon the prefilter
    /// for this call and resume the incumbent prefix search from `start`.
    Fallback,
}

/// An ASCII-byte-only start plan.
#[derive(Debug, Clone)]
pub(crate) enum Plan {
    /// A literal which every match begins with.  This is derived from a
    /// required literal P immediately followed by a one-char loop with min>=1;
    /// the finder searches for P+the loop character.
    RequiredPrefix { literal: Literal },

    /// A leading capture consisting solely of one ASCII class run, immediately
    /// followed by a nonempty literal whose first byte is outside the class.
    /// The literal starts at `d`; possible match starts are bounded behind `d`
    /// by `min..=max` class bytes.
    RunLiteral {
        literal: Literal,
        class: ByteBitmap,
        min: usize,
        max: Option<usize>,
    },

    /// A leading ASCII class run `C{min,max}` (allowing `min == 0`, e.g.
    /// `/\s*[,;]\s*/`) immediately followed by a 1..=3-byte ASCII delimiter set
    /// disjoint from `C`.
    RunSet {
        set: [u8; 3],
        set_len: u8,
        class: ByteBitmap,
        min: usize,
        max: Option<usize>,
    },

    /// `\b C{min,} lit ...` where `C ⊆ [A-Za-z0-9_]`, `min >= 1`, `max == None`,
    /// and `lit` is a nonempty ASCII literal (`>= 2` bytes, lowercase when `icase`).
    /// Because `\b` requires the byte before the match start to be non-word while
    /// every byte in `C` is a word char, each `lit` hit at `d` has at most ONE
    /// valid match start: the beginning of the maximal `C` run ending at `d`.
    WordBoundedRunLiteral {
        lit_bytes: Box<[u8]>,
        finder: Option<Literal>,
        class: ByteBitmap,
        min: usize,
        icase: bool,
    },

    /// The pattern opens with a positive lookbehind for an ASCII literal
    /// (`/(?<=\$)\d+/`): a match begins only where that literal has just
    /// ended, so its occurrences name the candidates. The first-byte
    /// predicate of such a pattern is whatever follows the assertion (every
    /// digit, above), which is seldom as rare as the literal.
    LookbehindLiteral { literal: Literal },
}

#[inline(always)]
fn is_ascii_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn find_icase_ascii_lit(hay: &[u8], needle_lower: &[u8]) -> Option<usize> {
    let nlen = needle_lower.len();
    if nlen == 0 || hay.len() < nlen {
        return None;
    }
    let f0 = needle_lower[0];
    let f0_upper = f0.to_ascii_uppercase();
    let limit = hay.len() - nlen + 1;
    let mut pos = 0usize;
    while pos < limit {
        let rel = if f0 != f0_upper {
            memchr::memchr2(f0, f0_upper, &hay[pos..limit])?
        } else {
            memchr::memchr(f0, &hay[pos..limit])?
        };
        let cand = pos + rel;
        let mut ok = true;
        for k in 1..nlen {
            if hay[cand + k].to_ascii_lowercase() != needle_lower[k] {
                ok = false;
                break;
            }
        }
        if ok {
            return Some(cand);
        }
        pos = cand + 1;
    }
    None
}

impl Plan {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::RequiredPrefix { .. } => "required-prefix",
            Self::RunLiteral { .. } => "run-literal",
            Self::RunSet { .. } => "run-set",
            Self::WordBoundedRunLiteral { .. } => "wb-run-literal",
            Self::LookbehindLiteral { .. } => "lookbehind-literal",
        }
    }

    pub(crate) fn resident_bytes(&self) -> usize {
        match self {
            Self::RequiredPrefix { literal }
            | Self::RunLiteral { literal, .. }
            | Self::LookbehindLiteral { literal } => {
                literal.resident_bytes()
            }
            Self::RunSet { .. } => 0,
            Self::WordBoundedRunLiteral {
                lit_bytes, finder, ..
            } => lit_bytes.len() + finder.as_ref().map_or(0, Literal::resident_bytes),
        }
    }

    /// Resolve the next candidate match start in `bytes` at or after `start`.
    #[inline]
    pub(crate) fn next_candidate(&self, bytes: &[u8], start: usize) -> ByteSuffixSearch {
        if start > bytes.len() {
            return ByteSuffixSearch::Exhausted;
        }
        match self {
            Self::LookbehindLiteral { literal } => {
                // The literal may end at `start` itself, having begun before
                // it: the assertion looks behind the search's start. A failed
                // attempt resumes one byte on, where the search steps back by
                // the literal's length again and so takes up just past the
                // occurrence it found here.
                let len = literal.finder().needle().len();
                let from = start.saturating_sub(len);
                let Some(rel) = literal.finder().find(&bytes[from..]) else {
                    return ByteSuffixSearch::Exhausted;
                };
                let candidate = from + rel + len;
                ByteSuffixSearch::Found {
                    candidate,
                    fail_resume: candidate + 1,
                }
            }
            Self::RequiredPrefix { literal } => {
                let Some(rel) = literal.finder().find(&bytes[start..]) else {
                    return ByteSuffixSearch::Exhausted;
                };
                let candidate = start + rel;
                let Some(fail_resume) = candidate.checked_add(1).filter(|&p| p <= bytes.len())
                else {
                    return ByteSuffixSearch::Exhausted;
                };
                ByteSuffixSearch::Found {
                    candidate,
                    fail_resume,
                }
            }
            Self::RunLiteral {
                literal,
                class,
                min,
                max,
            } => {
                let Some(mut literal_resume) = start.checked_add(*min).filter(|&p| p <= bytes.len())
                else {
                    return ByteSuffixSearch::Exhausted;
                };
                let proof_limit = max.unwrap_or(usize::MAX);
                let scan_limit = proof_limit.min(MAX_BACKSCAN);
                loop {
                    let Some(rel) = literal.finder().find(&bytes[literal_resume..]) else {
                        return ByteSuffixSearch::Exhausted;
                    };
                    let delimiter = literal_resume + rel;
                    let fail_resume = delimiter + 1;
                    let mut candidate = delimiter;
                    let mut run_len = 0usize;
                    while candidate > start && run_len < scan_limit {
                        let b = bytes[candidate - 1];
                        if !class.contains(b) {
                            break;
                        }
                        candidate -= 1;
                        run_len += 1;
                    }
                    if scan_limit == MAX_BACKSCAN
                        && proof_limit > scan_limit
                        && candidate > start
                        && class.contains(bytes[candidate - 1])
                    {
                        return ByteSuffixSearch::Fallback;
                    }
                    if run_len >= *min {
                        return ByteSuffixSearch::Found {
                            candidate,
                            fail_resume,
                        };
                    }
                    literal_resume = fail_resume;
                }
            }
            Self::RunSet {
                set,
                set_len,
                class,
                min,
                max,
            } => {
                let Some(mut literal_resume) = start.checked_add(*min).filter(|&p| p <= bytes.len())
                else {
                    return ByteSuffixSearch::Exhausted;
                };
                let proof_limit = max.unwrap_or(usize::MAX);
                let scan_limit = proof_limit.min(MAX_BACKSCAN);
                loop {
                    let tail = &bytes[literal_resume..];
                    let rel = match *set_len {
                        1 => memchr::memchr(set[0], tail),
                        2 => memchr::memchr2(set[0], set[1], tail),
                        3 => crate::bytesearch::find_three(set[0], set[1], set[2], tail),
                        _ => None,
                    };
                    let Some(rel) = rel else {
                        return ByteSuffixSearch::Exhausted;
                    };
                    let delimiter = literal_resume + rel;
                    let fail_resume = delimiter + 1;
                    let mut candidate = delimiter;
                    let mut run_len = 0usize;
                    while candidate > start && run_len < scan_limit {
                        let b = bytes[candidate - 1];
                        if !class.contains(b) {
                            break;
                        }
                        candidate -= 1;
                        run_len += 1;
                    }
                    if scan_limit == MAX_BACKSCAN
                        && proof_limit > scan_limit
                        && candidate > start
                        && class.contains(bytes[candidate - 1])
                    {
                        return ByteSuffixSearch::Fallback;
                    }
                    if run_len >= *min {
                        return ByteSuffixSearch::Found {
                            candidate,
                            fail_resume,
                        };
                    }
                    literal_resume = fail_resume;
                }
            }
            Self::WordBoundedRunLiteral {
                lit_bytes,
                finder,
                class,
                min,
                icase,
            } => {
                let Some(mut literal_resume) = start.checked_add(*min).filter(|&p| p <= bytes.len())
                else {
                    return ByteSuffixSearch::Exhausted;
                };
                loop {
                    let rel = if *icase {
                        find_icase_ascii_lit(&bytes[literal_resume..], lit_bytes)
                    } else if let Some(f) = finder {
                        f.finder().find(&bytes[literal_resume..])
                    } else {
                        None
                    };
                    let Some(rel) = rel else {
                        return ByteSuffixSearch::Exhausted;
                    };
                    let delimiter = literal_resume + rel;
                    let fail_resume = delimiter + 1;
                    let mut candidate = delimiter;
                    while candidate > 0 && class.contains(bytes[candidate - 1]) {
                        candidate -= 1;
                    }
                    if candidate >= start
                        && delimiter - candidate >= *min
                        && (candidate == 0 || !is_ascii_word(bytes[candidate - 1]))
                    {
                        return ByteSuffixSearch::Found {
                            candidate,
                            fail_resume,
                        };
                    }
                    literal_resume = fail_resume;
                }
            }
        }
    }
}

#[cfg(feature = "std")]
#[inline]
fn suffix_start_disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("ZIPP_NO_RX_SUFFIX_START").is_some())
}

#[cfg(feature = "std")]
#[inline]
fn suffix_required_prefix_disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("ZIPP_NO_RX_SUFFIX_REQUIRED_PREFIX").is_some())
}

#[cfg(feature = "std")]
#[inline]
fn suffix_runliteral_disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("ZIPP_NO_RX_SUFFIX_RUNLITERAL").is_some())
}

#[cfg(not(feature = "std"))]
#[inline]
fn suffix_start_disabled() -> bool {
    false
}

#[cfg(not(feature = "std"))]
#[inline]
fn suffix_required_prefix_disabled() -> bool {
    false
}

#[cfg(not(feature = "std"))]
#[inline]
fn suffix_runliteral_disabled() -> bool {
    false
}

fn top_nodes(node: &Node) -> &[Node] {
    match node {
        Node::Cat(nodes) if nodes.len() == 2 && matches!(nodes.last(), Some(Node::Goal)) => {
            top_nodes(&nodes[0])
        }
        Node::Cat(nodes) => nodes,
        _ => core::slice::from_ref(node),
    }
}

/// Append an exact, case-sensitive ASCII literal node.  Parser IR uses `Char`;
/// optimized byte IR uses `ByteSequence`, so accepting both keeps the proof
/// local to the semantic shape rather than an optimizer ordering accident.
fn append_literal(node: &Node, out: &mut Vec<u8>) -> bool {
    match node {
        &Node::Char { c, icase: false } if c < 0x80 => {
            out.push(c as u8);
            true
        }
        Node::ByteSequence(bytes) if !bytes.is_empty() && bytes.is_ascii() => {
            out.extend_from_slice(bytes);
            true
        }
        _ => false,
    }
}

fn one_literal_byte(node: &Node) -> Option<u8> {
    let mut bytes = Vec::new();
    append_literal(node, &mut bytes).then_some(())?;
    (bytes.len() == 1).then(|| bytes[0])
}

fn loop_one_literal(node: &Node) -> Option<(u8, Quantifier)> {
    match node {
        Node::Loop {
            loopee,
            quant,
            enclosed_groups,
        } if enclosed_groups.start == enclosed_groups.end => {
            Some((one_literal_byte(loopee)?, *quant))
        }
        Node::Loop1CharBody { loopee, quant } => Some((one_literal_byte(loopee)?, *quant)),
        _ => None,
    }
}

fn required_prefix(nodes: &[Node]) -> Option<Plan> {
    let mut prefix = Vec::new();
    let mut index = 0usize;
    while let Some(node) = nodes.get(index) {
        let before = prefix.len();
        if !append_literal(node, &mut prefix) {
            break;
        }
        if prefix.len() > MAX_LITERAL_LEN - 1 {
            return None;
        }
        debug_assert!(prefix.len() > before);
        index += 1;
    }
    if prefix.is_empty() {
        return None;
    }
    let (q, quant) = loop_one_literal(nodes.get(index)?)?;
    if quant.min == 0 {
        return None;
    }
    prefix.push(q);
    Some(Plan::RequiredPrefix {
        literal: Literal::new(prefix)?,
    })
}

fn class_bitmap_opts(node: &Node, icase: bool) -> Option<ByteBitmap> {
    let mut result = ByteBitmap::default();
    let set_byte = |bm: &mut ByteBitmap, b: u8| {
        bm.set(b);
        if icase && b.is_ascii_alphabetic() {
            bm.set(b.to_ascii_lowercase());
            bm.set(b.to_ascii_uppercase());
        }
    };
    match node {
        Node::Bracket(contents) if !contents.invert && !contents.cps.is_empty() => {
            for interval in contents.cps.intervals() {
                if interval.first >= 0x80 {
                    continue;
                }
                for cp in interval.first..=interval.last.min(0x7F) {
                    set_byte(&mut result, cp as u8);
                }
            }
            if result.count_bits() == 0 {
                return None;
            }
        }
        Node::ByteSet(bytes) if !bytes.is_empty() && bytes.is_ascii() => {
            for &byte in bytes {
                set_byte(&mut result, byte);
            }
        }
        Node::CharSet(chars) if !chars.is_empty() && chars.iter().all(|&c| c < 0x80) => {
            for &c in chars {
                set_byte(&mut result, c as u8);
            }
        }
        &Node::Char { c, icase: node_ic } if c < 0x80 && (!node_ic || icase) => {
            set_byte(&mut result, c as u8);
        }
        Node::ByteSequence(bytes) if bytes.len() == 1 && bytes[0].is_ascii() => {
            set_byte(&mut result, bytes[0]);
        }
        _ => return None,
    }
    Some(result)
}

fn class_bitmap(node: &Node) -> Option<ByteBitmap> {
    class_bitmap_opts(node, false)
}

fn same_class(a: &ByteBitmap, b: &ByteBitmap) -> bool {
    a == b
}

/// Recognize one identical-class run, optionally allowing `min == 0` when
/// `allow_zero` is set.
fn class_run_opts(
    node: &Node,
    icase: bool,
    allow_zero: bool,
) -> Option<(ByteBitmap, usize, Option<usize>)> {
    if let Some(class) = class_bitmap_opts(node, icase) {
        return Some((class, 1, Some(1)));
    }
    match node {
        Node::Loop {
            loopee,
            quant,
            enclosed_groups,
        } if enclosed_groups.start == enclosed_groups.end => {
            let class = class_bitmap_opts(loopee, icase)?;
            (allow_zero || quant.min > 0).then_some((class, quant.min, quant.max))
        }
        Node::Loop1CharBody { loopee, quant } => {
            let class = class_bitmap_opts(loopee, icase)?;
            (allow_zero || quant.min > 0).then_some((class, quant.min, quant.max))
        }
        Node::Cat(parts) => {
            let mut class: Option<ByteBitmap> = None;
            let mut min = 0usize;
            let mut max = Some(0usize);
            let mut saw_loop = false;
            for part in parts {
                if let Some(atom) = class_bitmap_opts(part, icase) {
                    if saw_loop || class.as_ref().is_some_and(|c| !same_class(c, &atom)) {
                        return None;
                    }
                    class.get_or_insert(atom);
                    min = min.checked_add(1)?;
                    max = Some(max?.checked_add(1)?);
                    continue;
                }
                let (body, quant) = match part {
                    Node::Loop {
                        loopee,
                        quant,
                        enclosed_groups,
                    } if enclosed_groups.start == enclosed_groups.end => {
                        (class_bitmap_opts(loopee, icase)?, *quant)
                    }
                    Node::Loop1CharBody { loopee, quant } => {
                        (class_bitmap_opts(loopee, icase)?, *quant)
                    }
                    _ => return None,
                };
                if saw_loop || class.as_ref().is_some_and(|c| !same_class(c, &body)) {
                    return None;
                }
                class.get_or_insert(body);
                saw_loop = true;
                min = min.checked_add(quant.min)?;
                max = match (max, quant.max) {
                    (Some(a), Some(b)) => Some(a.checked_add(b)?),
                    _ => None,
                };
            }
            ((allow_zero || min > 0) && max.is_none_or(|m| m >= min))
                .then_some((class?, min, max))
        }
        _ => None,
    }
}

/// Recognize exactly one identical-class run, tolerating the optimizer's
/// normalized form (mandatory atoms followed by a min=0 one-char loop).
fn class_run(node: &Node) -> Option<(ByteBitmap, usize, Option<usize>)> {
    class_run_opts(node, false, false)
}

/// Every accepted suffix atom consumes input independently of the leading
/// capture.  In particular, backreferences, alternatives, assertions,
/// anchors, generic captures-in-loops, and arbitrary-dot atoms all fail closed.
fn suffix_is_independent(node: &Node) -> bool {
    match node {
        Node::Empty | Node::Goal => true,
        Node::Char { c, icase: false } => *c < 0x80,
        Node::ByteSequence(bytes) => !bytes.is_empty() && bytes.is_ascii(),
        Node::ByteSet(bytes) => !bytes.is_empty() && bytes.is_ascii(),
        Node::CharSet(chars) => !chars.is_empty() && chars.iter().all(|&c| c < 0x80),
        Node::Bracket(_) => class_bitmap(node).is_some(),
        Node::Cat(nodes) => nodes.iter().all(suffix_is_independent),
        Node::CaptureGroup { contents, .. } => suffix_is_independent(contents),
        Node::Loop {
            loopee,
            quant,
            enclosed_groups,
        } => {
            enclosed_groups.start == enclosed_groups.end
                && quant.max.is_none_or(|max| max >= quant.min)
                && class_bitmap(loopee).is_some()
        }
        Node::Loop1CharBody { loopee, quant } => {
            quant.max.is_none_or(|max| max >= quant.min) && class_bitmap(loopee).is_some()
        }
        Node::Alt(..)
        | Node::Char { .. }
        | Node::MatchAny
        | Node::MatchAnyExceptLineTerminator
        | Node::Anchor { .. }
        | Node::WordBoundary { .. }
        | Node::BackRef { .. }
        | Node::NamedBackRef { .. }
        | Node::LookaroundAssertion { .. } => false,
    }
}

fn run_literal(nodes: &[Node]) -> Option<Plan> {
    let first = match nodes.first()? {
        Node::CaptureGroup { contents, .. } => contents.as_ref(),
        other => other,
    };
    let (class, min, max) = class_run(first)?;
    if max.is_some_and(|m| m < min) {
        return None;
    }

    let mut literal = Vec::new();
    let mut index = 1usize;
    while let Some(node) = nodes.get(index) {
        if !append_literal(node, &mut literal) {
            break;
        }
        if literal.len() > MAX_LITERAL_LEN {
            return None;
        }
        index += 1;
    }
    if literal.is_empty() || class.contains(literal[0]) {
        return None;
    }

    // Validate the complete program, not merely the visible prefix.  This is
    // the proof that a failed attempt at the earliest start for delimiter d
    // permits resuming the delimiter search at d+1.
    if !nodes[index..].iter().all(suffix_is_independent) {
        return None;
    }

    Some(Plan::RunLiteral {
        literal: Literal::new(literal)?,
        class,
        min,
        max,
    })
}

fn append_icase_literal(node: &Node, out: &mut Vec<u8>) -> bool {
    match node {
        &Node::Char { c, icase: true } if c < 0x80 => {
            out.push((c as u8).to_ascii_lowercase());
            true
        }
        &Node::Char { c, icase: false } if c < 0x80 => {
            out.push((c as u8).to_ascii_lowercase());
            true
        }
        Node::ByteSequence(bytes) if !bytes.is_empty() && bytes.is_ascii() => {
            for &b in bytes {
                out.push(b.to_ascii_lowercase());
            }
            true
        }
        _ => false,
    }
}

fn run_set(nodes: &[Node]) -> Option<Plan> {
    let first = match nodes.first()? {
        Node::CaptureGroup { contents, .. } => contents.as_ref(),
        other => other,
    };
    let (class, min, max) = class_run_opts(first, false, true)?;
    if max.is_some_and(|m| m < min) || (min == 0 && class.count_bits() < 2) {
        return None;
    }
    let delim_node = match nodes.get(1)? {
        Node::CaptureGroup { contents, .. } => contents.as_ref(),
        other => other,
    };
    let delim_bm = class_bitmap(delim_node)?;
    let cnt = delim_bm.count_bits();
    if !(1..=3).contains(&cnt) {
        return None;
    }
    let mut set = [0u8; 3];
    let mut set_len = 0u8;
    for b in 0..128u8 {
        if delim_bm.contains(b) {
            if class.contains(b) {
                return None;
            }
            set[set_len as usize] = b;
            set_len += 1;
        }
    }
    if !nodes[2..].iter().all(suffix_is_independent) {
        return None;
    }
    Some(Plan::RunSet {
        set,
        set_len,
        class,
        min,
        max,
    })
}

fn word_bounded_run_literal(nodes: &[Node], icase: bool) -> Option<Plan> {
    if !matches!(nodes.first()?, Node::WordBoundary { invert: false, .. }) {
        return None;
    }
    let run_node = match nodes.get(1)? {
        Node::CaptureGroup { contents, .. } => contents.as_ref(),
        other => other,
    };
    let (class, min, max) = class_run_opts(run_node, icase, false)?;
    if min == 0 || max.is_some() {
        return None;
    }
    // Every byte in `class` must be an ASCII word char so `\b` cannot succeed
    // anywhere inside the maximal `class` run.
    for b in 0..=255u8 {
        if class.contains(b) && !is_ascii_word(b) {
            return None;
        }
    }
    let mut literal = Vec::new();
    let mut index = 2usize;
    while let Some(node) = nodes.get(index) {
        let ok = if icase {
            append_icase_literal(node, &mut literal)
        } else {
            append_literal(node, &mut literal)
        };
        if !ok {
            break;
        }
        if literal.len() > MAX_LITERAL_LEN {
            return None;
        }
        index += 1;
    }
    if literal.len() < 2 {
        return None;
    }
    let finder = if icase {
        None
    } else {
        Some(Literal::new(literal.clone())?)
    };
    Some(Plan::WordBoundedRunLiteral {
        lit_bytes: literal.into_boxed_slice(),
        finder,
        class,
        min,
        icase,
    })
}

/// `(?<=lit)` at the head of the pattern, `lit` a case-sensitive ASCII
/// literal. Nothing else about the pattern matters: whatever follows, a match
/// starts where the assertion holds.
fn lookbehind_literal(nodes: &[Node]) -> Option<Plan> {
    let Node::LookaroundAssertion {
        negate: false,
        backwards: true,
        contents,
        ..
    } = nodes.first()?
    else {
        return None;
    };
    let mut literal = Vec::new();
    match contents.as_ref() {
        // The parser has turned a lookbehind's sequence around
        // (`Node::reverse_cats`); read it back to front for the text.
        Node::Cat(parts) => {
            for part in parts.iter().rev() {
                if !matches!(part, Node::Char { .. }) || !append_literal(part, &mut literal) {
                    return None;
                }
            }
        }
        node @ Node::Char { .. } => {
            if !append_literal(node, &mut literal) {
                return None;
            }
        }
        _ => return None,
    }
    Some(Plan::LookbehindLiteral {
        literal: Literal::new(literal)?,
    })
}

/// Derive a plan for the byte-optimized ASCII twin.  Callers must not attach
/// this result to the ordinary Unicode program.
pub(crate) fn derive(re: &Regex) -> Option<Plan> {
    if suffix_start_disabled() || re.flags.unicode_mode() {
        return None;
    }
    let nodes = top_nodes(&re.node);
    if re.flags.icase {
        if !suffix_runliteral_disabled() {
            return word_bounded_run_literal(nodes, true);
        }
        return None;
    }
    if let Some(plan) = lookbehind_literal(nodes) {
        return Some(plan);
    }
    if !suffix_required_prefix_disabled() {
        if let Some(plan) = required_prefix(nodes) {
            return Some(plan);
        }
    }
    if !suffix_runliteral_disabled() {
        if let Some(plan) = run_literal(nodes) {
            return Some(plan);
        }
        if let Some(plan) = run_set(nodes) {
            return Some(plan);
        }
        if let Some(plan) = word_bounded_run_literal(nodes, false) {
            return Some(plan);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Flags;

    fn plan(pattern: &str, flags: &str) -> Option<Plan> {
        let ir = crate::parse::try_parse(pattern.chars().map(u32::from), Flags::from(flags))
            .expect("valid test pattern");
        derive(&ir)
    }

    #[test]
    fn derives_required_loop_literal_before_unrolling() {
        let Plan::RequiredPrefix { literal } = plan(r"//+(\w+)", "").unwrap() else {
            panic!("wrong plan");
        };
        assert_eq!(literal.bytes(), b"//");
        assert!(plan(r"/\/+", "").is_some());
        assert!(plan(r"a*b", "").is_none());
    }

    #[test]
    fn derives_leading_class_run_and_literal() {
        let Plan::RunLiteral {
            literal,
            class,
            min,
            max,
        } = plan(r"([a-z]+)=(\d+)", "").unwrap()
        else {
            panic!("wrong plan");
        };
        assert_eq!(literal.bytes(), b"=");
        assert_eq!(min, 1);
        assert_eq!(max, None);
        assert!(class.contains(b'a'));
        assert!(class.contains(b'z'));
        assert!(!class.contains(b'A'));

        let Plan::RunLiteral { min, max, .. } = plan(r"([ab]{2,4}):x", "").unwrap() else {
            panic!("wrong plan");
        };
        assert_eq!((min, max), (2, Some(4)));
    }

    #[test]
    fn run_literal_rejects_every_uncertain_shape() {
        for pattern in [
            r"([ab]+)a",   // delimiter intersects C
            r"([ab]+)=\1", // backreference depends on the capture
            r"([ab]+)=(?:x|y)",
            r"([ab]+)=(?=x)",
            r"([ab]+)=x$",
            r"([ab]+)=.*",
            r"((?:a|b)+)=x", // the capture is not one class run
            r"()=x",         // empty leading capture
            r"([é]+)=x",     // non-ASCII class
            r"([ab]+)é",     // non-ASCII literal
        ] {
            assert!(plan(pattern, "").is_none(), "unexpected plan for {pattern}");
        }
        assert!(plan(r"([ab]+)=x", "i").is_none());
        assert!(plan(r"([ab]+)=x", "u").is_none());
    }

    #[test]
    fn derives_run_set_and_word_bounded_icase() {
        let Plan::RunSet {
            set,
            set_len,
            min,
            max,
            ..
        } = plan(r"\s*[,;]\s*", "").unwrap()
        else {
            panic!("expected RunSet");
        };
        assert_eq!(min, 0);
        assert_eq!(max, None);
        assert_eq!(set_len, 2);
        assert_eq!(&set[..2], b",;");

        let Plan::WordBoundedRunLiteral {
            lit_bytes,
            min,
            icase,
            ..
        } = plan(r"\b[a-z]+ing\b", "i").unwrap()
        else {
            panic!("expected WordBoundedRunLiteral");
        };
        assert_eq!(&*lit_bytes, b"ing");
        assert_eq!(min, 1);
        assert!(icase);
    }

    #[test]
    fn derives_a_leading_lookbehind_literal_in_source_order() {
        for (pattern, want) in [(r"(?<=\$)\d+(?:\.\d\d)?", "$"), (r"(?<=ab)c", "ab"), (r"(?<=key: )\w*", "key: ")] {
            let Plan::LookbehindLiteral { literal } = plan(pattern, "").unwrap() else {
                panic!("wrong plan for {pattern}");
            };
            assert_eq!(literal.bytes(), want.as_bytes(), "{pattern}");
        }
        for pattern in [
            r"(?<!ab)c",     // negative
            r"(?=ab)c",      // ahead
            r"(?<=a|b)c",    // not one literal
            r"(?<=a.)c",     // not a literal
            r"(?<=(a))c",    // a capture inside
            r"(?<=é)c",      // non-ASCII
            r"x(?<=ab)c",    // not at the head
            r"(?<=ab)c|d",   // one branch only
        ] {
            assert!(
                !matches!(plan(pattern, ""), Some(Plan::LookbehindLiteral { .. })),
                "unexpected plan for {pattern}"
            );
        }
        assert!(plan(r"(?<=ab)c", "i").is_none());
        assert!(plan(r"(?<=ab)c", "u").is_none());
    }

    #[test]
    fn lookbehind_candidates_follow_every_occurrence() {
        let p = plan(r"(?<=ab)c", "").unwrap();
        let hay = b"abab_abc_ab";
        // Occurrences of "ab" end at 2, 4, 7 and 11.
        let mut got = Vec::new();
        let mut cur = 0usize;
        loop {
            match p.next_candidate(hay, cur) {
                ByteSuffixSearch::Found { candidate, fail_resume } => {
                    assert!(candidate >= cur);
                    got.push(candidate);
                    cur = fail_resume;
                }
                ByteSuffixSearch::Exhausted => break,
                ByteSuffixSearch::Fallback => panic!("no fallback in this plan"),
            }
        }
        assert_eq!(got, [2, 4, 7, 11]);
        // A search that starts where an occurrence ends still sees it, and
        // one that starts inside it does not.
        assert_eq!(
            p.next_candidate(hay, 7),
            ByteSuffixSearch::Found { candidate: 7, fail_resume: 8 }
        );
        assert_eq!(
            p.next_candidate(hay, 8),
            ByteSuffixSearch::Found { candidate: 11, fail_resume: 12 }
        );
        assert_eq!(p.next_candidate(hay, 12), ByteSuffixSearch::Exhausted);
    }
}
