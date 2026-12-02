//! Compact Aho-Corasick DFA start predicate for multi-literal alternations.
//!
//! When a regex is a disjunction of literal-prefixed arms (e.g. 10–600 arms
//! such as `a|b|c|...` or `^(foo|bar|...)$`), collapsing their first bytes into
//! a `ByteBitmap` produces a near-universal bitmap that triggers a backtracking
//! attempt at almost every byte of the subject.
//!
//! This module extracts a mandatory ASCII literal prefix from every arm of a
//! top-level alternation and compiles those prefixes into a flat, multiply-free
//! Aho-Corasick DFA:
//! - States are renumbered so all accepting states occupy offsets
//!   `>= accept_offset`, removing the `match_len` lookup from the hot scan loop.
//! - Transitions store pre-multiplied `state_idx * num_classes` `u16` offsets,
//!   so each scanned byte is two table loads and one comparison.
//! - `find_in` scans for the exact leftmost start position where any prefix
//!   begins, guaranteeing 100% soundness as a necessary `StartPredicate`.
//! - `matches_at` checks in O(prefix length) whether any prefix starts exactly
//!   at a given offset (used by `StartAnchoredMultiLit` and sticky matches).

#[cfg(not(feature = "std"))]
use alloc::{boxed::Box, collections::VecDeque, vec, vec::Vec};
#[cfg(feature = "std")]
use std::collections::VecDeque;

use crate::bytesearch::{ByteBitmap, ByteSearcher};
use crate::ir::Node;
use crate::unicode;

/// SIMD-accelerated first-byte prefilter used by `MultiLitDfa::find_first_start`
/// whenever the DFA is at root state `0` and the number of distinct first bytes
/// is at most 3 (`memchr` / `memchr2` / `memchr3`). Larger start sets occur so
/// frequently in prose that the flat 2-load Aho-Corasick loop outperforms
/// per-gap SIMD setup.
#[derive(Debug, Clone)]
enum StartFilter {
    None,
    One(u8),
    Two(u8, u8),
    Three(u8, u8, u8),
}

impl StartFilter {
    fn from_literals(minimal: &[Vec<u8>], icase: bool) -> Self {
        let mut bm = ByteBitmap::default();
        for lit in minimal {
            if let Some(&b) = lit.first() {
                bm.set(b);
                if icase && b.is_ascii_lowercase() {
                    bm.set(b.to_ascii_uppercase());
                }
            }
        }
        match bm.count_bits() {
            1 => {
                let [a] = bm.as_array::<1>();
                StartFilter::One(a)
            }
            2 => {
                let [a, b] = bm.as_array::<2>();
                StartFilter::Two(a, b)
            }
            3 => {
                let [a, b, c] = bm.as_array::<3>();
                StartFilter::Three(a, b, c)
            }
            _ => StartFilter::None,
        }
    }
}

/// Maximum alternation arms inspected before bailing out (keeps pathological
/// 20,000-arm keyword lists from spending compile time building a DFA).
const MAX_ARMS: usize = 1024;

/// Maximum transition table entries (`num_states * num_classes <= u16::MAX`).
const MAX_TABLE_ENTRIES: usize = 65_535;

/// Maximum DFA states.
const MAX_STATES: usize = 2048;

#[derive(Debug, Clone)]
pub struct MultiLitDfa {
    /// Maps each byte `0..=255` to a compressed equivalence class in `0..num_classes`.
    /// Class `0` is always the dead class (bytes not present in any literal).
    byte_to_class: [u8; 256],
    /// Flattened transition table of length `num_states * num_classes`.
    /// Each entry stores `next_state_idx * num_classes` (fits in `u16`).
    next: Box<[u16]>,
    /// Pre-multiplied offset of the first accepting state. Any state offset
    /// `>= accept_offset` is accepting; state `0` is never accepting.
    accept_offset: u16,
    /// Max literal length ending at each accepting state, indexed by
    /// `(state_offset - accept_offset) / num_classes`.
    match_len: Box<[u16]>,
    /// Trie depth of each state (`0..num_states`), used by `matches_at`.
    state_depth: Box<[u8]>,
    /// Number of compressed byte equivalence classes (`>= 2`).
    num_classes: u16,
    /// Maximum length among all stored minimal prefixes.
    max_lit_len: u16,
    /// Optional SIMD first-byte prefilter when in root state `0`.
    start_filter: StartFilter,
}

impl MultiLitDfa {
    /// Approximate heap bytes retained by this DFA.
    pub(crate) fn resident_bytes(&self) -> usize {
        core::mem::size_of::<Self>()
            .saturating_add(self.next.len().saturating_mul(core::mem::size_of::<u16>()))
            .saturating_add(
                self.match_len
                    .len()
                    .saturating_mul(core::mem::size_of::<u16>()),
            )
            .saturating_add(self.state_depth.len())
    }

    /// Build a `MultiLitDfa` from extracted ASCII prefixes.
    ///
    /// Returns `None` if fewer than 2 minimal prefixes remain (unless `icase`
    /// with a single length >= 2 prefix, which still beats a 2-byte first-char
    /// search), if any prefix has length < 2, or if the table would exceed our
    /// compact L2-friendly cap.
    pub(crate) fn build(raw_lits: &[Vec<u8>], icase: bool) -> Option<Self> {
        if raw_lits.is_empty() || raw_lits.len() > MAX_ARMS {
            return None;
        }
        // Every arm must have a mandatory ASCII prefix of at least 2 bytes.
        if raw_lits
            .iter()
            .any(|l| l.len() < 2 || l.iter().any(|&b| b >= 0x80))
        {
            return None;
        }

        // Start with a generous cap for small alternations and tighter caps for
        // very large alternations; if the resulting DFA exceeds MAX_TABLE_ENTRIES,
        // retry with shorter (still 100% sound) prefixes.
        let initial_cap = if raw_lits.len() > 128 {
            10
        } else if raw_lits.len() > 32 {
            16
        } else {
            24
        };
        for cap in [initial_cap, 8, 6, 4] {
            if cap > initial_cap {
                continue;
            }
            if let Some(dfa) = Self::build_with_cap(raw_lits, icase, cap) {
                return Some(dfa);
            }
        }
        None
    }

    fn build_with_cap(raw_lits: &[Vec<u8>], icase: bool, max_prefix_len: usize) -> Option<Self> {
        let mut lits: Vec<Vec<u8>> = Vec::with_capacity(raw_lits.len());
        for raw in raw_lits {
            let take = raw.len().min(max_prefix_len);
            if take < 2 {
                return None;
            }
            let mut v = Vec::with_capacity(take);
            if icase {
                for &b in &raw[..take] {
                    v.push(b.to_ascii_lowercase());
                }
            } else {
                v.extend_from_slice(&raw[..take]);
            }
            lits.push(v);
        }
        lits.sort_unstable();
        // Drop duplicates and any literal subsumed by an earlier prefix:
        // if "ad" is in the set, "advert" adds zero new candidate starts.
        let mut minimal: Vec<Vec<u8>> = Vec::with_capacity(lits.len());
        for lit in lits {
            if let Some(prev) = minimal.last() {
                if lit.starts_with(prev) {
                    continue;
                }
            }
            minimal.push(lit);
        }
        if minimal.is_empty() {
            return None;
        }
        if minimal.len() == 1 && !icase {
            // Single case-sensitive literal is better served by SIMD memmem.
            return None;
        }

        // Build compressed ASCII byte equivalence classes.
        // Class 0 is reserved for all bytes that never appear in any literal.
        let mut used = [false; 128];
        for lit in &minimal {
            for &b in lit {
                used[b as usize] = true;
            }
        }
        let mut byte_to_class = [0u8; 256];
        let mut num_classes = 1usize;
        for b in 0..128u8 {
            if used[b as usize] {
                let cls = num_classes as u8;
                byte_to_class[b as usize] = cls;
                if icase && b.is_ascii_lowercase() {
                    byte_to_class[b.to_ascii_uppercase() as usize] = cls;
                }
                num_classes += 1;
            }
        }
        if num_classes < 2 || num_classes > 255 {
            return None;
        }
        // State offsets are pre-multiplied by `num_classes` and stored in `u16`.
        // The last state's offset is `(num_states - 1) * num_classes`, and we
        // index `next[state + cls]` where `cls < num_classes`, so total entries
        // `num_states * num_classes` must fit in `MAX_TABLE_ENTRIES`.
        let max_states = (MAX_TABLE_ENTRIES / num_classes).min(MAX_STATES);
        if max_states < 3 {
            return None;
        }

        // Insert all minimal prefixes into the trie.
        let mut trie: Vec<u16> = vec![0u16; num_classes];
        let mut depth: Vec<u8> = vec![0u8];
        let mut accept: Vec<u16> = vec![0u16];
        let mut num_states = 1usize;
        let mut max_lit_len = 0usize;

        for lit in &minimal {
            max_lit_len = max_lit_len.max(lit.len());
            let mut cur = 0usize;
            for (step, &b) in lit.iter().enumerate() {
                let cls = byte_to_class[b as usize] as usize;
                let edge = cur * num_classes + cls;
                let nxt = trie[edge] as usize;
                if nxt != 0 {
                    cur = nxt;
                } else {
                    if num_states >= max_states {
                        return None;
                    }
                    let new_state = num_states as u16;
                    num_states += 1;
                    trie[edge] = new_state;
                    trie.resize(num_states * num_classes, 0);
                    depth.push((step + 1) as u8);
                    accept.push(0);
                    cur = new_state as usize;
                }
            }
            let l = lit.len() as u16;
            if l > accept[cur] {
                accept[cur] = l;
            }
        }
        debug_assert!(accept[0] == 0, "root must never be accepting");

        // Aho-Corasick BFS: compute failure links and complete DFA transitions.
        let mut fail: Vec<u16> = vec![0u16; num_states];
        let mut queue: VecDeque<u16> = VecDeque::new();
        for c in 0..num_classes {
            let child = trie[c];
            if child != 0 {
                fail[child as usize] = 0;
                queue.push_back(child);
            }
        }
        while let Some(u_u16) = queue.pop_front() {
            let u = u_u16 as usize;
            let f = fail[u] as usize;
            if accept[f] > accept[u] {
                accept[u] = accept[f];
            }
            let u_base = u * num_classes;
            let f_base = f * num_classes;
            for c in 0..num_classes {
                let v = trie[u_base + c];
                if v != 0 {
                    fail[v as usize] = trie[f_base + c];
                    queue.push_back(v);
                } else {
                    trie[u_base + c] = trie[f_base + c];
                }
            }
        }

        // Partition states into [non-accepting..., accepting...] keeping state 0 at 0.
        let mut old_to_new: Vec<u16> = vec![0u16; num_states];
        let mut new_to_old: Vec<u16> = Vec::with_capacity(num_states);
        for (s, &acc) in accept.iter().enumerate() {
            if acc == 0 {
                old_to_new[s] = new_to_old.len() as u16;
                new_to_old.push(s as u16);
            }
        }
        let num_non_accept = new_to_old.len();
        debug_assert!(old_to_new[0] == 0);
        for (s, &acc) in accept.iter().enumerate() {
            if acc != 0 {
                old_to_new[s] = new_to_old.len() as u16;
                new_to_old.push(s as u16);
            }
        }
        let num_accept = num_states - num_non_accept;
        if num_accept == 0 {
            return None;
        }
        let accept_offset = u16::try_from(num_non_accept * num_classes).ok()?;
        let nc_u16 = num_classes as u16;

        let mut next_flat: Vec<u16> = vec![0u16; num_states * num_classes];
        let mut state_depth: Vec<u8> = vec![0u8; num_states];
        let mut match_len: Vec<u16> = Vec::with_capacity(num_accept);

        for new_s in 0..num_states {
            let old_s = new_to_old[new_s] as usize;
            state_depth[new_s] = depth[old_s];
            if new_s >= num_non_accept {
                match_len.push(accept[old_s]);
            }
            let src_base = old_s * num_classes;
            let dst_base = new_s * num_classes;
            for c in 0..num_classes {
                let target_new = old_to_new[trie[src_base + c] as usize];
                next_flat[dst_base + c] = target_new * nc_u16;
            }
        }

        let start_filter = StartFilter::from_literals(&minimal, icase);

        Some(Self {
            byte_to_class,
            next: next_flat.into_boxed_slice(),
            accept_offset,
            match_len: match_len.into_boxed_slice(),
            state_depth: state_depth.into_boxed_slice(),
            num_classes: nc_u16,
            max_lit_len: max_lit_len as u16,
            start_filter,
        })
    }

    #[inline(always)]
    fn scan_with_filter<F: Fn(&[u8]) -> Option<usize>>(
        &self,
        bytes: &[u8],
        find_start: F,
    ) -> Option<usize> {
        let len = bytes.len();
        let btc = &self.byte_to_class;
        let next = &*self.next;
        let accept_off = self.accept_offset as usize;
        let mut state = 0usize;
        let mut i = 0usize;
        while i < len {
            if state == 0 {
                let rel = find_start(&bytes[i..])?;
                i += rel;
            }
            #[cfg(not(feature = "prohibit-unsafe"))]
            let cls = unsafe { *btc.get_unchecked(*bytes.get_unchecked(i) as usize) as usize };
            #[cfg(feature = "prohibit-unsafe")]
            let cls = btc[bytes[i] as usize] as usize;

            #[cfg(not(feature = "prohibit-unsafe"))]
            {
                state = unsafe { *next.get_unchecked(state + cls) as usize };
            }
            #[cfg(feature = "prohibit-unsafe")]
            {
                state = next[state + cls] as usize;
            }

            if state >= accept_off {
                return Some(self.finish_earliest(bytes, i, state));
            }
            i += 1;
        }
        None
    }

    /// Scan `bytes` and return the exact leftmost byte offset where any stored
    /// literal prefix begins, or `None` if no prefix occurs anywhere in `bytes`.
    #[inline]
    pub(crate) fn find_first_start(&self, bytes: &[u8]) -> Option<usize> {
        let len = bytes.len();
        if len == 0 {
            return None;
        }
        match &self.start_filter {
            StartFilter::One(b0) => {
                let b0 = *b0;
                return self.scan_with_filter(bytes, |s| memchr::memchr(b0, s));
            }
            StartFilter::Two(b0, b1) => {
                let (b0, b1) = (*b0, *b1);
                return self.scan_with_filter(bytes, |s| memchr::memchr2(b0, b1, s));
            }
            StartFilter::Three(b0, b1, b2) => {
                let (b0, b1, b2) = (*b0, *b1, *b2);
                return self.scan_with_filter(bytes, |s| memchr::memchr3(b0, b1, b2, s));
            }
            StartFilter::None => {}
        }
        let btc = &self.byte_to_class;
        let next = &*self.next;
        let accept_off = self.accept_offset as usize;
        let mut state = 0usize;
        let mut i = 0usize;
        while i < len {
            #[cfg(not(feature = "prohibit-unsafe"))]
            let cls = unsafe { *btc.get_unchecked(*bytes.get_unchecked(i) as usize) as usize };
            #[cfg(feature = "prohibit-unsafe")]
            let cls = btc[bytes[i] as usize] as usize;

            #[cfg(not(feature = "prohibit-unsafe"))]
            {
                state = unsafe { *next.get_unchecked(state + cls) as usize };
            }
            #[cfg(feature = "prohibit-unsafe")]
            {
                state = next[state + cls] as usize;
            }

            if state >= accept_off {
                return Some(self.finish_earliest(bytes, i, state));
            }
            i += 1;
        }
        None
    }

    /// Cold tail scan after the first accepting state at `hit_i`: checks at
    /// most `max_lit_len - 1` more bytes in case a longer literal that began
    /// strictly before `best` finishes later than the first hit.
    #[cold]
    #[inline(never)]
    fn finish_earliest(&self, bytes: &[u8], hit_i: usize, mut state: usize) -> usize {
        let nc = self.num_classes as usize;
        let accept_off = self.accept_offset as usize;
        let ml = self.match_len[(state - accept_off) / nc] as usize;
        let mut best = hit_i + 1 - ml;
        if best == 0 {
            return 0;
        }
        let max_l = self.max_lit_len as usize;
        let len = bytes.len();
        let mut limit = (best + max_l - 1).min(len);
        let btc = &self.byte_to_class;
        let next = &*self.next;
        let mut j = hit_i + 1;
        while j < limit {
            let cls = btc[bytes[j] as usize] as usize;
            state = next[state + cls] as usize;
            if state >= accept_off {
                let ml2 = self.match_len[(state - accept_off) / nc] as usize;
                let cand = j + 1 - ml2;
                if cand < best {
                    best = cand;
                    if best == 0 {
                        return 0;
                    }
                    limit = (best + max_l - 1).min(len);
                }
            }
            j += 1;
        }
        best
    }

    /// True iff some stored literal prefix begins exactly at byte offset `start`.
    #[inline]
    pub(crate) fn matches_at(&self, bytes: &[u8], start: usize) -> bool {
        let tail = match bytes.get(start..) {
            Some(t) if !t.is_empty() => t,
            _ => return false,
        };
        let nc = self.num_classes as usize;
        let accept_off = self.accept_offset as usize;
        let btc = &self.byte_to_class;
        let next = &*self.next;
        let depth = &*self.state_depth;
        let limit = tail.len().min(self.max_lit_len as usize);
        let mut state = 0usize;
        for (k, &b) in tail[..limit].iter().enumerate() {
            let cls = btc[b as usize] as usize;
            state = next[state + cls] as usize;
            let s_idx = state / nc;
            if depth[s_idx] as usize != k + 1 {
                return false;
            }
            if state >= accept_off && self.match_len[(state - accept_off) / nc] as usize == k + 1 {
                return true;
            }
        }
        false
    }
}

impl ByteSearcher for MultiLitDfa {
    #[inline(always)]
    fn find_in(&self, rhs: &[u8]) -> Option<usize> {
        self.find_first_start(rhs)
    }
}

/// Extract a single ASCII byte (or ASCII case-folded pair) from a leaf node.
/// Returns `Some((byte, is_icase_pair))`, or `None` if the node cannot be
/// represented as a single ASCII byte / ASCII letter pair (including Unicode
/// `icase` letters with non-ASCII fold partners like `'k'`/`K` and `'s'`/`ſ`).
#[inline]
fn extract_single_ascii(node: &Node, unicode_mode: bool) -> Option<(u8, bool)> {
    match node {
        &Node::Char { c, icase: false } if c < 0x80 => Some((c as u8, false)),
        &Node::Char { c, icase: true } if c < 0x80 => {
            let unfolded = if unicode_mode {
                unicode::unfold_char(c)
            } else {
                unicode::unfold_uppercase_char(c)
            };
            if unfolded.iter().all(|&u| u < 0x80) {
                let b = (c as u8).to_ascii_lowercase();
                Some((b, unfolded.len() > 1))
            } else {
                None
            }
        }
        Node::ByteSet(bs) => match bs.as_slice() {
            &[b] if b < 0x80 => Some((b, false)),
            &[a, b] if a < 0x80 && b < 0x80 && a.to_ascii_lowercase() == b.to_ascii_lowercase() => {
                Some((a.to_ascii_lowercase(), true))
            }
            _ => None,
        },
        Node::CharSet(cs) => match cs.as_slice() {
            &[c] if c < 0x80 => Some((c as u8, false)),
            &[a, b]
                if a < 0x80
                    && b < 0x80
                    && (a as u8).to_ascii_lowercase() == (b as u8).to_ascii_lowercase() =>
            {
                Some(((a as u8).to_ascii_lowercase(), true))
            }
            _ => None,
        },
        _ => None,
    }
}

#[inline]
fn is_zero_width(node: &Node) -> bool {
    matches!(
        node,
        Node::Empty
            | Node::Anchor { .. }
            | Node::WordBoundary { .. }
            | Node::LookaroundAssertion { .. }
    )
}

/// Collect a mandatory leading ASCII literal prefix from `root` (following
/// `Cat`, `CaptureGroup`, and skipping zero-width assertions). Stops cleanly
/// at the first non-literal / variable node.
fn extract_arm_prefix(root: &Node, unicode_mode: bool, any_icase: &mut bool) -> Vec<u8> {
    let mut prefix = Vec::new();
    // Iterative LIFO stack so deeply nested Cat/CaptureGroup never overflows stack.
    let mut stack: Vec<&Node> = vec![root];
    while let Some(node) = stack.pop() {
        if prefix.len() >= 24 {
            break;
        }
        match node {
            Node::Empty
            | Node::Anchor { .. }
            | Node::WordBoundary { .. }
            | Node::LookaroundAssertion { .. } => {
                // Zero-width assertions consume 0 bytes, so bytes before and
                // after them are contiguous in any match.
            }
            Node::CaptureGroup { contents, .. } => {
                stack.push(contents);
            }
            Node::Cat(children) => {
                for child in children.iter().rev() {
                    stack.push(child);
                }
            }
            Node::ByteSequence(bv) => {
                if bv.is_ascii() {
                    let room = 24 - prefix.len();
                    let take = bv.len().min(room);
                    prefix.extend_from_slice(&bv[..take]);
                } else {
                    break;
                }
            }
            Node::Loop1CharBody { loopee, quant } | Node::Loop { loopee, quant, .. } => {
                if quant.min > 0 {
                    if let Some((b, ic)) = extract_single_ascii(loopee, unicode_mode) {
                        if ic {
                            *any_icase = true;
                        }
                        let reps = quant.min.min(24 - prefix.len());
                        for _ in 0..reps {
                            prefix.push(b);
                        }
                        if quant.max == Some(quant.min) {
                            continue;
                        }
                    }
                }
                break;
            }
            other => {
                if let Some((b, ic)) = extract_single_ascii(other, unicode_mode) {
                    if ic {
                        *any_icase = true;
                    }
                    prefix.push(b);
                } else {
                    break;
                }
            }
        }
    }
    prefix
}

/// Try to extract a `MultiLitDfa` from a top-level alternation (possibly
/// wrapped in `Cat` with leading/trailing zero-width anchors and/or
/// `CaptureGroup`, such as `^(foo|bar|baz)$` or `a|b|c`).
///
/// Uses an explicit stack so even 50,000-arm alternations run in O(1) stack
/// space and bail out immediately once `MAX_ARMS` is exceeded.
pub(crate) fn extract_multi_lit_dfa(root: &Node, unicode_mode: bool) -> Option<MultiLitDfa> {
    // Unwrap outer Cat([..., Goal]) and find the top-level Alt if present.
    let mut cur = root;
    loop {
        match cur {
            Node::CaptureGroup { contents, .. } => cur = contents,
            Node::Cat(children) => {
                // Find the first substantive (non-zero-width, non-Goal) child.
                let mut first_sub: Option<&Node> = None;
                for ch in children {
                    if matches!(ch, Node::Goal) || is_zero_width(ch) {
                        continue;
                    }
                    first_sub = Some(ch);
                    break;
                }
                let sub = first_sub?;
                // Only unwrap into `sub` if it is (or wraps) an Alt, OR if this
                // Cat is simply `[body, Goal]` / `[anchor, body, anchor, Goal]`.
                // Note: even if there are trailing nodes after `Alt`, every arm
                // of `Alt` is still a mandatory prefix (if an arm is empty,
                // prefix extraction yields len 0 and we bail safely!).
                match sub {
                    Node::Alt(..) | Node::CaptureGroup { .. } | Node::Cat(..) => cur = sub,
                    _ => {
                        // Also allow a single case-insensitive ASCII literal
                        // sequence (e.g. `/foobar/i`) of length >= 2.
                        let mut any_icase = false;
                        let pref = extract_arm_prefix(root, unicode_mode, &mut any_icase);
                        if any_icase && pref.len() >= 2 {
                            return MultiLitDfa::build(&[pref], true);
                        }
                        return None;
                    }
                }
            }
            Node::Alt(..) => break,
            _ => return None,
        }
    }

    // Flatten all arms of the top-level alternation iteratively.
    let mut stack: Vec<&Node> = vec![cur];
    let mut arms: Vec<Vec<u8>> = Vec::new();
    let mut any_icase = false;

    while let Some(node) = stack.pop() {
        match node {
            Node::Alt(left, right) => {
                if arms.len() + stack.len() + 2 > MAX_ARMS {
                    return None;
                }
                stack.push(right);
                stack.push(left);
            }
            Node::CaptureGroup { contents, .. } => {
                stack.push(contents);
            }
            Node::Cat(children) => {
                // If the first substantive child of an arm is itself an Alt
                // (e.g. `(?<!x)(?:foo|bar)` or `(?:(?<![\w-])logo|logo(?![\w-]))`),
                // split it so each sub-arm extracts its own prefix.
                let first_sub = children
                    .iter()
                    .find(|ch| !matches!(ch, Node::Goal) && !is_zero_width(ch));
                match first_sub {
                    None => return None, // Empty-matching arm -> no mandatory prefix.
                    Some(sub @ (Node::Alt(..) | Node::CaptureGroup { .. }))
                        if contains_leading_alt(sub) =>
                    {
                        stack.push(sub);
                    }
                    _ => {
                        let pref = extract_arm_prefix(node, unicode_mode, &mut any_icase);
                        if pref.len() < 2 {
                            return None;
                        }
                        arms.push(pref);
                        if arms.len() > MAX_ARMS {
                            return None;
                        }
                    }
                }
            }
            other => {
                let pref = extract_arm_prefix(other, unicode_mode, &mut any_icase);
                if pref.len() < 2 {
                    return None;
                }
                arms.push(pref);
                if arms.len() > MAX_ARMS {
                    return None;
                }
            }
        }
    }

    MultiLitDfa::build(&arms, any_icase)
}

/// Expand a pure finite literal / alternation / concatenation IR node into the
/// exact ordered list of ASCII byte strings it matches (leftmost-first order),
/// bailing out if any unsupported node is encountered or expansion exceeds 32
/// literals or 64 bytes per literal.
#[cfg(all(not(feature = "bounded-backtracking"), not(feature = "compact-utf16")))]
fn expand_exact_lits(
    node: &Node,
    unicode_mode: bool,
    icase: bool,
    out: &mut Vec<Vec<u8>>,
) -> Option<()> {
    const MAX_EXACT_LITS: usize = 32;
    const MAX_LIT_LEN: usize = 64;
    match node {
        Node::Empty | Node::Goal => {
            if out.len() >= MAX_EXACT_LITS {
                return None;
            }
            out.push(Vec::new());
            Some(())
        }
        Node::ByteSequence(bv) => {
            if !bv.is_ascii() || bv.len() > MAX_LIT_LEN || out.len() >= MAX_EXACT_LITS {
                return None;
            }
            out.push(bv.clone());
            Some(())
        }
        Node::Char { .. } | Node::ByteSet(_) | Node::CharSet(_) => {
            let (b, is_ic) = extract_single_ascii(node, unicode_mode)?;
            if is_ic && !icase {
                return None;
            }
            if !is_ic && icase && b.is_ascii_alphabetic() {
                // Mixed case-sensitive letter inside an icase alternation (unlikely).
                return None;
            }
            if out.len() >= MAX_EXACT_LITS {
                return None;
            }
            out.push(vec![b]);
            Some(())
        }
        Node::Alt(left, right) => {
            expand_exact_lits(left, unicode_mode, icase, out)?;
            expand_exact_lits(right, unicode_mode, icase, out)
        }
        Node::Cat(children) => {
            let mut acc: Vec<Vec<u8>> = vec![Vec::new()];
            for ch in children {
                let mut part: Vec<Vec<u8>> = Vec::new();
                expand_exact_lits(ch, unicode_mode, icase, &mut part)?;
                if acc.len().saturating_mul(part.len()) > MAX_EXACT_LITS {
                    return None;
                }
                let mut next = Vec::with_capacity(acc.len() * part.len());
                for a in &acc {
                    for p in &part {
                        if a.len() + p.len() > MAX_LIT_LEN {
                            return None;
                        }
                        let mut combined = Vec::with_capacity(a.len() + p.len());
                        combined.extend_from_slice(a);
                        combined.extend_from_slice(p);
                        next.push(combined);
                    }
                }
                acc = next;
            }
            if out.len() + acc.len() > MAX_EXACT_LITS {
                return None;
            }
            out.extend(acc);
            Some(())
        }
        _ => None,
    }
}

/// Detect a zero-capture exact ASCII literal alternation (optionally wrapped in
/// leading and/or trailing `\b`, e.g. `/\b(?:error|warning|fatal|panic|timeout)\b/g`
/// or `/(?:cache (?:hit|miss)|user (?:request|retry))/g`) and build an
/// [`crate::insn::AsciiFast::MultiLit`] that executes directly in Aho-Corasick
/// with zero `BacktrackExecutor` / `rxjit` calls.
#[cfg(all(not(feature = "bounded-backtracking"), not(feature = "compact-utf16")))]
pub(crate) fn extract_exact_multilit(
    re: &crate::ir::Regex,
    groups: u32,
) -> Option<crate::insn::AsciiFast> {
    if groups != 0 {
        return None;
    }
    let unicode_mode = re.flags.unicode_mode();
    let icase = re.flags.icase;
    if icase && unicode_mode {
        return None;
    }
    let mut word_start = false;
    let mut word_end = false;
    let core: Vec<&Node> = match &re.node {
        Node::Cat(children) => {
            let mut slice = children.as_slice();
            while matches!(slice.last(), Some(Node::Goal | Node::Empty)) {
                slice = &slice[..slice.len() - 1];
            }
            while matches!(slice.first(), Some(Node::Empty)) {
                slice = &slice[1..];
            }
            if matches!(slice.first(), Some(Node::WordBoundary { invert: false, .. })) {
                word_start = true;
                slice = &slice[1..];
            }
            if matches!(slice.last(), Some(Node::WordBoundary { invert: false, .. })) {
                word_end = true;
                slice = &slice[..slice.len() - 1];
            }
            slice.iter().collect()
        }
        other => vec![other],
    };
    if core.is_empty() {
        return None;
    }
    let mut lits: Vec<Vec<u8>> = vec![Vec::new()];
    for node in core {
        let mut part = Vec::new();
        expand_exact_lits(node, unicode_mode, icase, &mut part)?;
        if lits.len().saturating_mul(part.len()) > 32 {
            return None;
        }
        let mut next = Vec::with_capacity(lits.len() * part.len());
        for a in &lits {
            for p in &part {
                if a.len() + p.len() > 64 {
                    return None;
                }
                let mut combined = Vec::with_capacity(a.len() + p.len());
                combined.extend_from_slice(a);
                combined.extend_from_slice(p);
                next.push(combined);
            }
        }
        lits = next;
    }
    if lits.len() < 2 || lits.iter().any(|l| l.is_empty()) {
        return None;
    }
    let dfa = MultiLitDfa::build(&lits, icase)?;
    let boxed_lits: Box<[Box<[u8]>]> = lits
        .into_iter()
        .map(Vec::into_boxed_slice)
        .collect::<Vec<_>>()
        .into_boxed_slice();
    Some(crate::insn::AsciiFast::MultiLit {
        dfa: Box::new(dfa),
        lits: boxed_lits,
        word_start,
        word_end,
        icase,
    })
}

/// Iterative check for whether `node` unwraps directly to a `Node::Alt`.
fn contains_leading_alt(mut node: &Node) -> bool {
    loop {
        match node {
            Node::Alt(..) => return true,
            Node::CaptureGroup { contents, .. } => node = contents,
            Node::Cat(children) => {
                match children
                    .iter()
                    .find(|ch| !matches!(ch, Node::Goal) && !is_zero_width(ch))
                {
                    Some(sub) => node = sub,
                    None => return false,
                }
            }
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Regex;

    #[test]
    fn multilit_earliest_start_overlapping_lengths() {
        let dfa = MultiLitDfa::build(&[b"abcdef".to_vec(), b"cd".to_vec()], false).unwrap();
        assert_eq!(dfa.find_first_start(b"abcdef"), Some(0));
        assert_eq!(dfa.find_first_start(b"zzabcdef"), Some(2));
        assert_eq!(dfa.find_first_start(b"zzcd"), Some(2));
        assert_eq!(dfa.find_first_start(b"zzabce"), None);
    }

    #[test]
    fn multilit_matches_at_rejects_suffix_failure_link() {
        let dfa = MultiLitDfa::build(&[b"xbcd".to_vec(), b"bc".to_vec()], false).unwrap();
        assert!(!dfa.matches_at(b"xbcZ", 0));
        assert!(dfa.matches_at(b"xbcd", 0));
        assert!(dfa.matches_at(b"xbcZ", 1));
        assert!(!dfa.matches_at(b"abc", 0));
    }

    #[test]
    fn multilit_unicode_icase_kelvin_and_long_s_soundness() {
        // Unicode /iu must still match U+212A (Kelvin) and U+017F (long s)
        // on Utf8Input without MultiLitDfa dropping non-ASCII fold partners.
        let re = Regex::with_flags("kelvin|short", "iu").unwrap();
        assert_eq!(re.find("\u{212A}elvin").map(|m| m.range()), Some(0..8));
        assert_eq!(re.find("\u{017F}hort").map(|m| m.range()), Some(0..6));
    }

    #[test]
    fn multilit_and_disjoint_lookahead_and_ascii_fast() {
        // Anchored multi-literal (stronglyUnlikely shape).
        let re = Regex::with_flags("^(nav|navbar|breadcrumbs?|cookie-?(banner|notice))$", "i")
            .unwrap();
        assert_eq!(re.find_ascii("NAV").map(|m| m.range()), Some(0..3));
        assert_eq!(
            re.find_ascii("Cookie-Banner").map(|m| m.range()),
            Some(0..13)
        );
        assert!(re.find_ascii("paragraph").is_none());
        assert!(re.find_ascii("xnav").is_none());

        // Lookahead with DisjointLoop: (?!-?[0-9]) and (?! *$).
        let re_la = Regex::with_flags(r"^(?!-?[0-9])[a-z_-]+", "").unwrap();
        assert!(re_la.find_ascii("foo").is_some());
        assert!(re_la.find_ascii("-foo").is_some());
        assert!(re_la.find_ascii("-9foo").is_none());
        assert!(re_la.find_ascii("9foo").is_none());

        // AsciiFast patterns: SingleByte, AnchoredAll, AnchoredSeq, SingleByteRun.
        for (pat, flags, hay) in [
            (r"\s", "", "hello world\t!"),
            (r"[A-Z]", "", "abcDefGhi"),
            (r"^\s*$", "i", "   \t\n "),
            (r"^\s+$", "", "   "),
            (r"^h[1-6]$", "", "h3"),
            (r"\s+", "", "a   b\t\nc"),
            (r"[<>&]", "", "x<a>b&c"),
        ] {
            let re = Regex::with_flags(pat, flags).unwrap();
            let via_iter = re.find_from_ascii(hay, 0).next().map(|m| m.range());
            let via_utf8 = re.find(hay).map(|m| m.range());
            assert_eq!(via_iter, via_utf8, "mismatch on /{pat}/{flags} over {hay:?}");
            #[cfg(not(feature = "bounded-backtracking"))]
            {
                let via_fast = re.find_first_ascii_range(hay, 0, false);
                assert_eq!(via_fast, via_utf8, "fast range mismatch on /{pat}/{flags}");
            }
        }
    }
}
