//! PATCH (see VENDORED.md): what a search over the ASCII stretch of a longer
//! text says about the text itself.
//!
//! The byte engines (the native program, the ASCII plans) read ASCII only, so
//! one `é` or a closing `\uFFFF` in a document used to send every search of
//! it to the interpreter over UTF-16. Most of such a text is ASCII all the
//! same, and a tokenizer's searches begin and end inside one stretch of it.
//!
//! Take a text whose units `0..p` are ASCII and whose unit at `p` is not. An
//! attempt over the stretch `0..p` alone runs exactly as one over the text
//! until it looks at `p`, where the stretch ends. An atom that matches ASCII
//! characters only fails there either way. So the two part only at an atom
//! which could match a character outside ASCII, or an assertion about the
//! end of the input or of a word: a *wide* read. [`AsciiRun::reach`] bounds
//! how far from the start of an attempt a wide read can be.

use crate::ir::{self, AnchorType, Node};

/// The rule by which an answer over an ASCII stretch holds for the text the
/// stretch was cut from. See [`AsciiRun::hit_holds`], [`AsciiRun::miss_holds`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AsciiRun {
    /// Every wide read of an attempt is less than this many units past the
    /// attempt's start; `u32::MAX` when no bound is known. The loop `tail`
    /// speaks of is not counted.
    reach: u32,
    /// The pattern ends in a loop over one wide character which may run zero
    /// times. An attempt that gets to it is a match, so only the match found
    /// has read there, up to its end and no further.
    tail: bool,
    /// The pattern looks at what comes before its position (`^`, `\b`, a
    /// lookbehind): the stretch must begin where the text does.
    back: bool,
}

impl AsciiRun {
    /// Whether the stretch has to begin at the start of the text.
    #[inline]
    pub fn looks_back(&self) -> bool {
        self.back
    }

    /// Whether an attempt at `start` of a stretch of `len` units makes no
    /// wide read at its end or beyond: failing in the stretch, it fails in
    /// the text.
    #[inline]
    pub fn miss_holds(&self, start: usize, len: usize) -> bool {
        self.reach != u32::MAX && start + self.reach as usize <= len
    }

    /// Whether the leftmost match `start..end` of the stretch is the text's.
    #[inline]
    pub fn hit_holds(&self, start: usize, end: usize, len: usize) -> bool {
        self.miss_holds(start, len) && (!self.tail || end < len)
    }

    /// Where a search of the text may begin once a search of the stretch
    /// from `start` found nothing: no attempt before it can match.
    #[inline]
    pub fn resume(&self, start: usize, len: usize) -> usize {
        if self.miss_holds(start, len) {
            (len - self.reach as usize + 1).min(len)
        } else {
            start
        }
    }
}

struct Walk {
    unicode: bool,
    reach: u32,
    back: bool,
}

/// The furthest a node can begin or end from the attempt's start, over
/// ASCII; `None` when there is no bound.
type Offset = Option<u32>;

impl Walk {
    fn wide_read(&mut self, at: Offset) {
        let end = at.map_or(u32::MAX, |o| o.saturating_add(1));
        self.reach = self.reach.max(end);
    }

    /// Whether the one-character `node` can match a character outside ASCII;
    /// `None` if it is not a one-character node.
    fn wide_char(&self, node: &Node) -> Option<bool> {
        Some(match node {
            // Case folding takes `k` to the Kelvin sign and `s` to the long
            // s, but only in unicode mode.
            Node::Char { c, icase } => *c >= 0x80 || (*icase && self.unicode),
            Node::ByteSet(bytes) => bytes.iter().any(|&b| b >= 0x80),
            Node::CharSet(chars) => chars.iter().any(|&c| c >= 0x80),
            Node::MatchAny | Node::MatchAnyExceptLineTerminator => true,
            Node::Bracket(bc) => bc.invert || bc.cps.intervals().iter().any(|iv| iv.last >= 0x80),
            _ => return None,
        })
    }

    fn node(&mut self, node: &Node, at: Offset) -> Offset {
        if let Some(wide) = self.wide_char(node) {
            if wide {
                self.wide_read(at);
            }
            return at.and_then(|o| o.checked_add(1));
        }
        match node {
            Node::Empty | Node::Goal => at,
            Node::ByteSequence(bytes) => {
                if !bytes.is_ascii() {
                    self.wide_read(None);
                }
                at.and_then(|o| o.checked_add(u32::try_from(bytes.len()).ok()?))
            }
            Node::Cat(nodes) => nodes.iter().fold(at, |at, n| self.node(n, at)),
            Node::Alt(a, b) => {
                let (a, b) = (self.node(a, at), self.node(b, at));
                a.zip(b).map(|(a, b)| a.max(b))
            }
            Node::Anchor { anchor_type, .. } => {
                match anchor_type {
                    AnchorType::StartOfLine => self.back = true,
                    AnchorType::EndOfLine => self.wide_read(at),
                }
                at
            }
            Node::WordBoundary { .. } => {
                self.back = true;
                self.wide_read(at);
                at
            }
            Node::CaptureGroup { contents, .. } => self.node(contents, at),
            // Text already matched, so ASCII, and of any length.
            Node::BackRef { icase, .. } | Node::NamedBackRef { icase, .. } => {
                if *icase && self.unicode {
                    self.wide_read(None);
                }
                None
            }
            Node::LookaroundAssertion { backwards, contents, .. } => {
                if *backwards {
                    // What it reads is before `at`, in the stretch; but an
                    // assertion within it may look ahead again.
                    self.back = true;
                    if !consumes_only(contents) {
                        self.wide_read(None);
                    }
                } else {
                    self.node(contents, at);
                }
                at
            }
            Node::Loop { loopee, quant, .. } | Node::Loop1CharBody { loopee, quant } => {
                if quant.max == Some(0) {
                    return at;
                }
                // The body is walked once: walked again for the last iteration,
                // `d` nested loops would take 2^d walks of the innermost.
                let outside = core::mem::replace(&mut self.reach, 0);
                let first = self.node(loopee, at);
                let inside = self.reach;
                self.reach = outside.max(inside);
                let step = first.zip(at).map(|(end, at)| end - at);
                if step == Some(0) || quant.max == Some(1) {
                    return first;
                }
                // How far the last iteration begins after the first. It reads
                // what the first does, that much further on.
                let shift = quant
                    .max
                    .and_then(|max| u32::try_from(max - 1).ok()?.checked_mul(step?));
                if inside != 0 {
                    let last = shift.map_or(u32::MAX, |by| inside.saturating_add(by));
                    self.reach = self.reach.max(last);
                }
                first?.checked_add(shift?)
            }
            _ => {
                self.back = true;
                self.wide_read(None);
                None
            }
        }
    }

    /// [`Self::node`] for the node a match ends with, and whether that is a
    /// loop [`AsciiRun::tail`] describes, whose reads are then not counted.
    fn last(&mut self, node: &Node, at: Offset) -> bool {
        match node {
            Node::Cat(nodes) => {
                let used = nodes
                    .iter()
                    .rposition(|n| !matches!(n, Node::Goal | Node::Empty))
                    .map_or(0, |i| i + 1);
                let Some((last, before)) = nodes[..used].split_last() else {
                    return false;
                };
                let at = before.iter().fold(at, |at, n| self.node(n, at));
                self.last(last, at)
            }
            Node::CaptureGroup { contents, .. } => self.last(contents, at),
            Node::Loop { loopee, quant, .. } | Node::Loop1CharBody { loopee, quant }
                if quant.min == 0 && self.wide_char(loopee) == Some(true) =>
            {
                true
            }
            _ => {
                self.node(node, at);
                false
            }
        }
    }
}

/// Whether `node` is made of characters alone, with no assertion in it.
fn consumes_only(node: &Node) -> bool {
    match node {
        Node::Empty
        | Node::Char { .. }
        | Node::ByteSequence(..)
        | Node::ByteSet(..)
        | Node::CharSet(..)
        | Node::MatchAny
        | Node::MatchAnyExceptLineTerminator
        | Node::Bracket(..) => true,
        Node::Cat(nodes) => nodes.iter().all(consumes_only),
        Node::Alt(a, b) => consumes_only(a) && consumes_only(b),
        Node::CaptureGroup { contents, .. } => consumes_only(contents),
        Node::Loop { loopee, .. } | Node::Loop1CharBody { loopee, .. } => consumes_only(loopee),
        _ => false,
    }
}

/// The rule for `re`, read off the tree its program is emitted from.
pub(crate) fn derive(re: &ir::Regex) -> AsciiRun {
    let mut walk = Walk { unicode: re.flags.unicode_mode(), reach: 0, back: false };
    let tail = walk.last(&re.node, Some(0));
    AsciiRun { reach: walk.reach, tail, back: walk.back }
}

#[cfg(test)]
mod tests {
    use super::AsciiRun;

    fn rule(pattern: &str, flags: &str) -> (u32, bool, bool) {
        let re = crate::Regex::from_unicode(pattern.chars().map(u32::from), flags).unwrap();
        let AsciiRun { reach, tail, back } = re.ascii_run();
        (reach, tail, back)
    }

    const FAR: u32 = u32::MAX;

    #[test]
    fn rules_follow_the_pattern() {
        for (pattern, flags, want) in [
            // Atoms that match ASCII only.
            ("[a-z]+", "", (0, false, false)),
            ("(a|bc)*x{2,}", "", (0, false, false)),
            ("k", "i", (0, false, false)),
            ("(a+)\\1", "", (0, false, false)),
            // A wide atom at a known distance.
            ("(?:(\\/)?([a-z]+)>)|[\\s\\S]", "", (1, false, false)),
            ("a.{0,2}b", "", (3, false, false)),
            ("ab[^c]", "", (3, false, false)),
            ("(?:[^a]b){3}", "", (5, false, false)),
            ("(?:a(?:b[^a]){2}){3}c", "", (15, false, false)),
            ("[^a](?:bc)*", "", (1, false, false)),
            ("\u{e9}?a", "", (1, false, false)),
            ("k", "iu", (1, false, false)),
            ("(?=[^a])[a-z]", "", (1, false, false)),
            // A closing loop over one wide character.
            ("[^&<]*", "", (0, true, false)),
            ("([^<]*)", "", (0, true, false)),
            ("[^<]+", "", (1, true, false)),
            ("a+[^b]*", "", (0, true, false)),
            ("([a-z]+)([^>]*)", "", (0, true, false)),
            // One that something follows, or at no known distance.
            ("[^<]*<", "", (FAR, false, false)),
            ("a+[^b]c", "", (FAR, false, false)),
            ("(?!.*b)a", "", (FAR, false, false)),
            ("(a+)\\1", "iu", (FAR, false, false)),
            // Assertions.
            ("^a", "", (0, false, true)),
            ("a$", "", (2, false, false)),
            ("a+$", "", (FAR, false, false)),
            ("\\ba", "", (1, false, true)),
            ("(?<=a)b", "", (0, false, true)),
            ("(?<=a$)b", "m", (FAR, false, true)),
        ] {
            assert_eq!(rule(pattern, flags), want, "/{pattern}/{flags}");
        }
    }
}
