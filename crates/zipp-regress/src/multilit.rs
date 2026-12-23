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

/// A candidate filter over the first two or three bytes of every stored
/// prefix, sixteen or thirty-two positions at a time.
///
/// The automaton below answers exactly, but it reads one byte per step and
/// every step waits for the last one's table load: about a nanosecond a byte
/// whatever the text holds. This asks a cheaper question of a whole block at
/// once: at which positions do the next `n` bytes open SOME stored prefix?
/// Each prefix belongs to one of eight buckets, and for byte `j` of a prefix
/// the bucket's bit is set in `lo[j]` at that byte's low nibble and in `hi[j]`
/// at its high nibble. A position survives when one bucket's bit survives
/// all `n` bytes. That is a superset of the true starts (two prefixes of a
/// bucket can lend each other nibbles), never a subset: every caller checks
/// its candidates.
#[cfg(all(feature = "std", any(target_arch = "x86_64", target_arch = "aarch64"), not(feature = "prohibit-unsafe")))]
#[derive(Debug, Clone)]
struct Fingerprint {
    /// Offset of the third byte read: 2, or 1 when the shortest prefix has
    /// two bytes (table 2 then repeats table 1).
    d2: u8,
    lo: [[u8; 16]; 3],
    hi: [[u8; 16]; 3],
}

#[cfg(all(feature = "std", any(target_arch = "x86_64", target_arch = "aarch64"), not(feature = "prohibit-unsafe")))]
impl Fingerprint {
    /// `minimal` is sorted, every prefix ASCII and at least two bytes long,
    /// lowercase when `icase`.
    fn build(minimal: &[Vec<u8>], icase: bool) -> Self {
        let n = minimal.iter().map(|l| l.len()).min().unwrap_or(2).min(3);
        let mut lo = [[0u8; 16]; 3];
        let mut hi = [[0u8; 16]; 3];
        let count = minimal.len();
        for (rank, lit) in minimal.iter().enumerate() {
            // Sorted order keeps the prefixes of a bucket alike, which is
            // what keeps the nibbles they lend each other few.
            let bit = 1u8 << (rank * 8 / count);
            for j in 0..n {
                let b = lit[j];
                let mut set = |v: u8| {
                    lo[j][(v & 0x0F) as usize] |= bit;
                    hi[j][(v >> 4) as usize] |= bit;
                };
                set(b);
                if icase && b.is_ascii_lowercase() {
                    set(b.to_ascii_uppercase());
                }
            }
        }
        if n == 2 {
            lo[2] = lo[1];
            hi[2] = hi[1];
        }
        Fingerprint {
            d2: (n - 1) as u8,
            lo,
            hi,
        }
    }

    /// The first candidate in `bytes`, or `Err(off)`: none starts before
    /// `off`, and the bytes from `off` on are too few to fill a block.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "ssse3")]
    unsafe fn scan_ssse3(&self, bytes: &[u8]) -> Result<usize, usize> {
        use core::arch::x86_64::*;
        unsafe {
            let d2 = self.d2 as usize;
            let len = bytes.len();
            let ptr = bytes.as_ptr();
            let mask_0f = _mm_set1_epi8(0x0F);
            let zero = _mm_setzero_si128();
            let lo0 = _mm_loadu_si128(self.lo[0].as_ptr() as *const __m128i);
            let hi0 = _mm_loadu_si128(self.hi[0].as_ptr() as *const __m128i);
            let lo1 = _mm_loadu_si128(self.lo[1].as_ptr() as *const __m128i);
            let hi1 = _mm_loadu_si128(self.hi[1].as_ptr() as *const __m128i);
            let lo2 = _mm_loadu_si128(self.lo[2].as_ptr() as *const __m128i);
            let hi2 = _mm_loadu_si128(self.hi[2].as_ptr() as *const __m128i);
            let mut off = 0usize;
            while off + 16 + d2 <= len {
                let v0 = _mm_loadu_si128(ptr.add(off) as *const __m128i);
                let v1 = _mm_loadu_si128(ptr.add(off + 1) as *const __m128i);
                let v2 = _mm_loadu_si128(ptr.add(off + d2) as *const __m128i);
                let c0 = _mm_and_si128(
                    _mm_shuffle_epi8(lo0, _mm_and_si128(v0, mask_0f)),
                    _mm_shuffle_epi8(hi0, _mm_and_si128(_mm_srli_epi16(v0, 4), mask_0f)),
                );
                let c1 = _mm_and_si128(
                    _mm_shuffle_epi8(lo1, _mm_and_si128(v1, mask_0f)),
                    _mm_shuffle_epi8(hi1, _mm_and_si128(_mm_srli_epi16(v1, 4), mask_0f)),
                );
                let c2 = _mm_and_si128(
                    _mm_shuffle_epi8(lo2, _mm_and_si128(v2, mask_0f)),
                    _mm_shuffle_epi8(hi2, _mm_and_si128(_mm_srli_epi16(v2, 4), mask_0f)),
                );
                let c = _mm_and_si128(_mm_and_si128(c0, c1), c2);
                let m = (!(_mm_movemask_epi8(_mm_cmpeq_epi8(c, zero)) as u32)) & 0xFFFF;
                if m != 0 {
                    return Ok(off + m.trailing_zeros() as usize);
                }
                off += 16;
            }
            Err(off)
        }
    }

    /// [`Self::scan_ssse3`], thirty-two positions at a time.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn scan_avx2(&self, bytes: &[u8]) -> Result<usize, usize> {
        use core::arch::x86_64::*;
        unsafe {
            let d2 = self.d2 as usize;
            let len = bytes.len();
            let ptr = bytes.as_ptr();
            let mask_0f = _mm256_set1_epi8(0x0F);
            let zero = _mm256_setzero_si256();
            let tbl = |t: &[u8; 16]| _mm256_broadcastsi128_si256(_mm_loadu_si128(t.as_ptr() as *const __m128i));
            let (lo0, hi0) = (tbl(&self.lo[0]), tbl(&self.hi[0]));
            let (lo1, hi1) = (tbl(&self.lo[1]), tbl(&self.hi[1]));
            let (lo2, hi2) = (tbl(&self.lo[2]), tbl(&self.hi[2]));
            let mut off = 0usize;
            while off + 32 + d2 <= len {
                let v0 = _mm256_loadu_si256(ptr.add(off) as *const __m256i);
                let v1 = _mm256_loadu_si256(ptr.add(off + 1) as *const __m256i);
                let v2 = _mm256_loadu_si256(ptr.add(off + d2) as *const __m256i);
                let c0 = _mm256_and_si256(
                    _mm256_shuffle_epi8(lo0, _mm256_and_si256(v0, mask_0f)),
                    _mm256_shuffle_epi8(hi0, _mm256_and_si256(_mm256_srli_epi16(v0, 4), mask_0f)),
                );
                let c1 = _mm256_and_si256(
                    _mm256_shuffle_epi8(lo1, _mm256_and_si256(v1, mask_0f)),
                    _mm256_shuffle_epi8(hi1, _mm256_and_si256(_mm256_srli_epi16(v1, 4), mask_0f)),
                );
                let c2 = _mm256_and_si256(
                    _mm256_shuffle_epi8(lo2, _mm256_and_si256(v2, mask_0f)),
                    _mm256_shuffle_epi8(hi2, _mm256_and_si256(_mm256_srli_epi16(v2, 4), mask_0f)),
                );
                let c = _mm256_and_si256(_mm256_and_si256(c0, c1), c2);
                let m = !(_mm256_movemask_epi8(_mm256_cmpeq_epi8(c, zero)) as u32);
                if m != 0 {
                    return Ok(off + m.trailing_zeros() as usize);
                }
                off += 32;
            }
            Err(off)
        }
    }

    /// `check` on every candidate at or after `start`, in order, for as long
    /// as blocks last. `check(p)` answers where the walk resumes (past `p`),
    /// or `None` to end it. Returns where the blocks stopped, for the
    /// caller's tail; `None` when `check` ended the walk.
    ///
    /// One call serves a whole search: the tables are loaded once and a
    /// block's candidates are taken from one mask, where a search that asks
    /// for the next candidate from scratch each time reloads both and scans
    /// the block again.
    #[cfg(all(target_arch = "x86_64", not(feature = "bounded-backtracking")))]
    #[target_feature(enable = "ssse3")]
    unsafe fn walk_ssse3<F: FnMut(usize) -> Option<usize>>(
        &self,
        bytes: &[u8],
        start: usize,
        check: &mut F,
    ) -> Option<usize> {
        use core::arch::x86_64::*;
        unsafe {
            let d2 = self.d2 as usize;
            let len = bytes.len();
            let ptr = bytes.as_ptr();
            let mask_0f = _mm_set1_epi8(0x0F);
            let zero = _mm_setzero_si128();
            let lo0 = _mm_loadu_si128(self.lo[0].as_ptr() as *const __m128i);
            let hi0 = _mm_loadu_si128(self.hi[0].as_ptr() as *const __m128i);
            let lo1 = _mm_loadu_si128(self.lo[1].as_ptr() as *const __m128i);
            let hi1 = _mm_loadu_si128(self.hi[1].as_ptr() as *const __m128i);
            let lo2 = _mm_loadu_si128(self.lo[2].as_ptr() as *const __m128i);
            let hi2 = _mm_loadu_si128(self.hi[2].as_ptr() as *const __m128i);
            let mut off = start;
            'blocks: while off + 16 + d2 <= len {
                let v0 = _mm_loadu_si128(ptr.add(off) as *const __m128i);
                let v1 = _mm_loadu_si128(ptr.add(off + 1) as *const __m128i);
                let v2 = _mm_loadu_si128(ptr.add(off + d2) as *const __m128i);
                let c0 = _mm_and_si128(
                    _mm_shuffle_epi8(lo0, _mm_and_si128(v0, mask_0f)),
                    _mm_shuffle_epi8(hi0, _mm_and_si128(_mm_srli_epi16(v0, 4), mask_0f)),
                );
                let c1 = _mm_and_si128(
                    _mm_shuffle_epi8(lo1, _mm_and_si128(v1, mask_0f)),
                    _mm_shuffle_epi8(hi1, _mm_and_si128(_mm_srli_epi16(v1, 4), mask_0f)),
                );
                let c2 = _mm_and_si128(
                    _mm_shuffle_epi8(lo2, _mm_and_si128(v2, mask_0f)),
                    _mm_shuffle_epi8(hi2, _mm_and_si128(_mm_srli_epi16(v2, 4), mask_0f)),
                );
                let c = _mm_and_si128(_mm_and_si128(c0, c1), c2);
                let mut m = (!(_mm_movemask_epi8(_mm_cmpeq_epi8(c, zero)) as u32)) & 0xFFFF;
                while m != 0 {
                    let resume = check(off + m.trailing_zeros() as usize)?;
                    if resume >= off + 16 {
                        off = resume;
                        continue 'blocks;
                    }
                    m &= u32::MAX << (resume - off);
                }
                off += 16;
            }
            Some(off)
        }
    }

    /// [`Self::walk_ssse3`], thirty-two positions at a time.
    #[cfg(all(target_arch = "x86_64", not(feature = "bounded-backtracking")))]
    #[target_feature(enable = "avx2")]
    unsafe fn walk_avx2<F: FnMut(usize) -> Option<usize>>(
        &self,
        bytes: &[u8],
        start: usize,
        check: &mut F,
    ) -> Option<usize> {
        use core::arch::x86_64::*;
        unsafe {
            let d2 = self.d2 as usize;
            let len = bytes.len();
            let ptr = bytes.as_ptr();
            let mask_0f = _mm256_set1_epi8(0x0F);
            let zero = _mm256_setzero_si256();
            let tbl = |t: &[u8; 16]| _mm256_broadcastsi128_si256(_mm_loadu_si128(t.as_ptr() as *const __m128i));
            let (lo0, hi0) = (tbl(&self.lo[0]), tbl(&self.hi[0]));
            let (lo1, hi1) = (tbl(&self.lo[1]), tbl(&self.hi[1]));
            let (lo2, hi2) = (tbl(&self.lo[2]), tbl(&self.hi[2]));
            let mut off = start;
            'blocks: while off + 32 + d2 <= len {
                let v0 = _mm256_loadu_si256(ptr.add(off) as *const __m256i);
                let v1 = _mm256_loadu_si256(ptr.add(off + 1) as *const __m256i);
                let v2 = _mm256_loadu_si256(ptr.add(off + d2) as *const __m256i);
                let c0 = _mm256_and_si256(
                    _mm256_shuffle_epi8(lo0, _mm256_and_si256(v0, mask_0f)),
                    _mm256_shuffle_epi8(hi0, _mm256_and_si256(_mm256_srli_epi16(v0, 4), mask_0f)),
                );
                let c1 = _mm256_and_si256(
                    _mm256_shuffle_epi8(lo1, _mm256_and_si256(v1, mask_0f)),
                    _mm256_shuffle_epi8(hi1, _mm256_and_si256(_mm256_srli_epi16(v1, 4), mask_0f)),
                );
                let c2 = _mm256_and_si256(
                    _mm256_shuffle_epi8(lo2, _mm256_and_si256(v2, mask_0f)),
                    _mm256_shuffle_epi8(hi2, _mm256_and_si256(_mm256_srli_epi16(v2, 4), mask_0f)),
                );
                let c = _mm256_and_si256(_mm256_and_si256(c0, c1), c2);
                let mut m = !(_mm256_movemask_epi8(_mm256_cmpeq_epi8(c, zero)) as u32);
                while m != 0 {
                    let resume = check(off + m.trailing_zeros() as usize)?;
                    if resume >= off + 32 {
                        off = resume;
                        continue 'blocks;
                    }
                    m &= u32::MAX << (resume - off);
                }
                off += 32;
            }
            Some(off)
        }
    }

    /// [`Self::walk_ssse3`] on ARM64.
    #[cfg(target_arch = "aarch64")]
    #[inline]
    fn walk_neon<F: FnMut(usize) -> Option<usize>>(&self, bytes: &[u8], start: usize, check: &mut F) -> Option<usize> {
        use core::arch::aarch64::*;
        let d2 = self.d2 as usize;
        let len = bytes.len();
        let ptr = bytes.as_ptr();
        // SAFETY: NEON is part of ARM64; each load ends at `off + 16 + d2` or before.
        unsafe {
            let tbl = |t: &[u8; 16]| vld1q_u8(t.as_ptr());
            let lo = [tbl(&self.lo[0]), tbl(&self.lo[1]), tbl(&self.lo[2])];
            let hi = [tbl(&self.hi[0]), tbl(&self.hi[1]), tbl(&self.hi[2])];
            let class = |j: usize, v: uint8x16_t| {
                vandq_u8(vqtbl1q_u8(lo[j], vandq_u8(v, vdupq_n_u8(0x0F))), vqtbl1q_u8(hi[j], vshrq_n_u8::<4>(v)))
            };
            let mut off = start;
            'blocks: while off + 16 + d2 <= len {
                let c = vandq_u8(
                    vandq_u8(class(0, vld1q_u8(ptr.add(off))), class(1, vld1q_u8(ptr.add(off + 1)))),
                    class(2, vld1q_u8(ptr.add(off + d2))),
                );
                let hit = vreinterpretq_u16_u8(vtstq_u8(c, c));
                // Four bits a position.
                let mut m = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(hit)));
                while m != 0 {
                    let resume = check(off + (m.trailing_zeros() / 4) as usize)?;
                    if resume >= off + 16 {
                        off = resume;
                        continue 'blocks;
                    }
                    m &= u64::MAX << (4 * (resume - off));
                }
                off += 16;
            }
            Some(off)
        }
    }

    /// The first candidate in `bytes` (`Ok`), or how far the blocks reached
    /// without one (`Err`); `None` when this machine or this length has no
    /// block scan and the automaton answers alone.
    #[inline]
    fn scan(&self, bytes: &[u8]) -> Option<Result<usize, usize>> {
        let len = bytes.len();
        let d2 = self.d2 as usize;
        if len < 16 + d2 {
            return None;
        }
        #[cfg(target_arch = "aarch64")]
        {
            let mut found = 0usize;
            return Some(
                match self.walk_neon(bytes, 0, &mut |p| {
                    found = p;
                    None
                }) {
                    Some(off) => Err(off),
                    None => Ok(found),
                },
            );
        }
        #[cfg(target_arch = "x86_64")]
        match crate::bytesearch::bitmap_simd_level() {
            // SAFETY: the level says the feature is present.
            3 if len >= 32 + d2 => Some(match unsafe { self.scan_avx2(bytes) } {
                Ok(p) => Ok(p),
                // The blocks of thirty-two stopped short of a tail that
                // still fills blocks of sixteen.
                Err(off) => match unsafe { self.scan_ssse3(&bytes[off..]) } {
                    Ok(p) => Ok(off + p),
                    Err(o2) => Err(off + o2),
                },
            }),
            2 | 3 => Some(unsafe { self.scan_ssse3(bytes) }),
            _ => None,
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
    /// The block filter over the prefixes' first bytes ([`Fingerprint`]).
    #[cfg(all(feature = "std", any(target_arch = "x86_64", target_arch = "aarch64"), not(feature = "prohibit-unsafe")))]
    fingerprint: Fingerprint,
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
        crate::util::cold_sort_unstable_by(&mut lits, |a, b| a.cmp(b));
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
        #[cfg(all(feature = "std", any(target_arch = "x86_64", target_arch = "aarch64"), not(feature = "prohibit-unsafe")))]
        let fingerprint = Fingerprint::build(&minimal, icase);

        Some(Self {
            byte_to_class,
            next: next_flat.into_boxed_slice(),
            accept_offset,
            match_len: match_len.into_boxed_slice(),
            state_depth: state_depth.into_boxed_slice(),
            num_classes: nc_u16,
            max_lit_len: max_lit_len as u16,
            start_filter,
            #[cfg(all(feature = "std", any(target_arch = "x86_64", target_arch = "aarch64"), not(feature = "prohibit-unsafe")))]
            fingerprint,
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
        #[cfg(all(feature = "std", any(target_arch = "x86_64", target_arch = "aarch64"), not(feature = "prohibit-unsafe")))]
        {
            // Candidates from the block filter, each checked by the
            // automaton from that offset; the tail too short for a block is
            // the automaton's alone.
            let mut from = 0usize;
            while let Some(found) = self.fingerprint.scan(&bytes[from..]) {
                match found {
                    Ok(rel) => {
                        if self.matches_at(bytes, from + rel) {
                            return Some(from + rel);
                        }
                        from += rel + 1;
                    }
                    Err(rel) => {
                        from += rel;
                        break;
                    }
                }
            }
            return self.find_first_start_scalar(&bytes[from..]).map(|p| from + p);
        }
        #[cfg(not(all(feature = "std", any(target_arch = "x86_64", target_arch = "aarch64"), not(feature = "prohibit-unsafe"))))]
        self.find_first_start_scalar(bytes)
    }

    /// A position no later than the first start of a stored prefix in
    /// `bytes`, and itself a start or a block-filter candidate: for the
    /// caller that checks the whole literal anyway, and so needs no second
    /// opinion from the automaton. `None` means no prefix starts anywhere
    /// in `bytes`; a candidate promises nothing.
    #[inline]
    pub(crate) fn find_candidate(&self, bytes: &[u8]) -> Option<usize> {
        #[cfg(all(feature = "std", any(target_arch = "x86_64", target_arch = "aarch64"), not(feature = "prohibit-unsafe")))]
        if let Some(found) = self.fingerprint.scan(bytes) {
            return match found {
                Ok(p) => Some(p),
                Err(off) => self.find_first_start_scalar(&bytes[off..]).map(|p| off + p),
            };
        }
        self.find_first_start_scalar(bytes)
    }

    /// `check` on a superset of the positions at or after `start` where a
    /// stored prefix begins, in increasing order: [`Self::find_candidate`]
    /// again and again, as one walk. `check(p)` answers where the search
    /// resumes (past `p`), or `None` to end it. Returns whether the walk
    /// reached the end of `bytes`.
    #[cfg(not(feature = "bounded-backtracking"))]
    #[inline]
    pub(crate) fn for_each_candidate(
        &self,
        bytes: &[u8],
        start: usize,
        mut check: impl FnMut(usize) -> Option<usize>,
    ) -> bool {
        let len = bytes.len();
        let mut from = start;
        #[cfg(all(feature = "std", any(target_arch = "x86_64", target_arch = "aarch64"), not(feature = "prohibit-unsafe")))]
        if from <= len && len - from >= 16 + self.fingerprint.d2 as usize {
            #[cfg(target_arch = "aarch64")]
            let stopped = self.fingerprint.walk_neon(bytes, from, &mut check);
            // SAFETY: the level says the feature is present.
            #[cfg(target_arch = "x86_64")]
            let stopped = match crate::bytesearch::bitmap_simd_level() {
                3 => unsafe { self.fingerprint.walk_avx2(bytes, from, &mut check) },
                2 => unsafe { self.fingerprint.walk_ssse3(bytes, from, &mut check) },
                _ => Some(from),
            };
            match stopped {
                Some(off) => from = off,
                None => return false,
            }
        }
        while from < len {
            let Some(rel) = self.find_candidate(&bytes[from..]) else {
                return true;
            };
            match check(from + rel) {
                Some(resume) => from = resume,
                None => return false,
            }
        }
        true
    }

    /// [`Self::find_first_start`] by the automaton alone.
    #[inline]
    fn find_first_start_scalar(&self, bytes: &[u8]) -> Option<usize> {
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

    /// The block filter may only add candidates: with it, the first start is
    /// the one a search by hand finds, at every length around the block
    /// sizes and wherever in the block the literal falls.
    #[test]
    fn multilit_block_filter_agrees_with_a_search_by_hand() {
        let sets: &[(&[&str], bool)] = &[
            (&["error", "warning", "fatal", "panic", "timeout"], false),
            (&["cache hit", "cache miss", "user request", "user retry"], false),
            (&["ab", "abc", "bcd", "zz"], false),
            (&["hello", "world", "he"], true),
            (&["k1", "k2", "k3", "k4", "k5", "k6", "k7", "k8", "k9", "ka", "kb", "lz"], false),
            (&["xy"], true),
        ];
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for (lits, icase) in sets {
            let raw: Vec<Vec<u8>> = lits.iter().map(|l| l.as_bytes().to_vec()).collect();
            let dfa = MultiLitDfa::build(&raw, *icase).unwrap();
            let by_hand = |hay: &[u8]| -> Option<usize> {
                (0..hay.len()).find(|&i| {
                    raw.iter().any(|l| {
                        hay.len() - i >= l.len()
                            && if *icase {
                                hay[i..i + l.len()].eq_ignore_ascii_case(l)
                            } else {
                                &hay[i..i + l.len()] == &l[..]
                            }
                    })
                })
            };
            // The alphabet is the literals' own bytes and a few strangers,
            // so near misses are common.
            let mut alphabet: Vec<u8> = raw.iter().flatten().copied().collect();
            alphabet.extend_from_slice(b" .E\xc3\xa9");
            for len in (0..90).chain([127, 128, 129, 300]) {
                for round in 0..40 {
                    let mut hay: Vec<u8> =
                        (0..len).map(|_| alphabet[(rnd() % alphabet.len() as u64) as usize]).collect();
                    if round % 2 == 0 && len > 0 {
                        let lit = &raw[(rnd() % raw.len() as u64) as usize];
                        let at = (rnd() % len as u64) as usize;
                        for (k, &b) in lit.iter().enumerate() {
                            if at + k < len {
                                hay[at + k] = if *icase && round % 4 == 0 { b.to_ascii_uppercase() } else { b };
                            }
                        }
                    }
                    let want = by_hand(&hay);
                    assert_eq!(dfa.find_first_start(&hay), want, "{lits:?} over {hay:?}");
                    assert_eq!(dfa.find_first_start_scalar(&hay), want, "{lits:?} over {hay:?}");
                    match (dfa.find_candidate(&hay), want) {
                        (Some(c), Some(w)) => assert!(c <= w, "{lits:?}: candidate {c} past {w}"),
                        (None, Some(w)) => panic!("{lits:?}: no candidate, start {w} over {hay:?}"),
                        (_, None) => {}
                    }
                    // The walk: increasing, and no start left out, whether
                    // it resumes one past each candidate or skips ahead.
                    #[cfg(not(feature = "bounded-backtracking"))]
                    walk_agrees(&dfa, &lits, &hay, want, &by_hand);
                }
            }
        }
    }

    #[cfg(not(feature = "bounded-backtracking"))]
    fn walk_agrees(
        dfa: &MultiLitDfa,
        lits: &[&str],
        hay: &[u8],
        want: Option<usize>,
        by_hand: &dyn Fn(&[u8]) -> Option<usize>,
    ) {
        {
            {
                {
                    let starts: Vec<usize> = (0..hay.len())
                        .filter(|&i| by_hand(&hay[i..]) == Some(0))
                        .collect();
                    for skip in [1usize, 3, 17, 40] {
                        let mut seen: Vec<usize> = Vec::new();
                        let mut floor = 0usize;
                        let done = dfa.for_each_candidate(&hay, 0, |p| {
                            assert!(p >= floor && p < hay.len(), "{lits:?}: candidate {p} below {floor}");
                            seen.push(p);
                            floor = p + skip;
                            Some(floor)
                        });
                        assert!(done);
                        let mut floor = 0usize;
                        for &s in &starts {
                            if s >= floor {
                                // Every start at or past the resume point is
                                // either a candidate or lies under an
                                // earlier candidate's skip.
                                let covered = seen.iter().any(|&c| c == s || (c < s && s < c + skip));
                                assert!(covered, "{lits:?}: start {s} missed (skip {skip}) over {hay:?}");
                                floor = s + 1;
                            }
                        }
                    }
                    let mut first = None;
                    let done = dfa.for_each_candidate(&hay, 0, |p| {
                        if by_hand(&hay[p..]) == Some(0) {
                            first = Some(p);
                            None
                        } else {
                            Some(p + 1)
                        }
                    });
                    assert_eq!(first, want, "{lits:?} over {hay:?}");
                    assert_eq!(done, want.is_none());
                }
            }
        }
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
