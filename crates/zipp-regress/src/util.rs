use crate::bytesearch::ByteBitmap;
use crate::codepointset::CODE_POINT_MAX;
use crate::codepointset::Interval;
#[cfg(not(feature = "std"))]
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::ops::{Index, IndexMut};
use core::slice::SliceIndex;

// A macro which expresses either checked or unchecked reachability, depending on prohibit-unsafe.
macro_rules! rs_unreachable {
    () => {{
        #[cfg(feature = "prohibit-unsafe")]
        unreachable!();
        #[cfg(not(feature = "prohibit-unsafe"))]
        unsafe {
            core::hint::unreachable_unchecked()
        }
    }};
    ($msg:expr) => {{
        #[cfg(feature = "prohibit-unsafe")]
        unreachable!($msg);
        #[cfg(not(feature = "prohibit-unsafe"))]
        unsafe {
            core::hint::unreachable_unchecked()
        }
    }};
}

/// A trait which performs bounds checking only in debug mode.
pub trait DebugCheckIndex<Idx>: Index<Idx> + IndexMut<Idx> {
    fn iat(&self, index: Idx) -> &Self::Output;
    fn mat(&mut self, index: Idx) -> &mut Self::Output;
}

impl<Idx, T> DebugCheckIndex<Idx> for Vec<T>
where
    Idx: SliceIndex<[T]> + Clone,
{
    #[inline(always)]
    fn iat(&self, idx: Idx) -> &Self::Output {
        debug_assert!(self.get(idx.clone()).is_some(), "Index out of bounds");
        #[cfg(feature = "prohibit-unsafe")]
        return self.index(idx);
        #[cfg(not(feature = "prohibit-unsafe"))]
        return unsafe { self.get_unchecked(idx) };
    }

    #[inline(always)]
    fn mat(&mut self, idx: Idx) -> &mut Self::Output {
        debug_assert!(self.get(idx.clone()).is_some(), "Index out of bounds");
        #[cfg(feature = "prohibit-unsafe")]
        return self.index_mut(idx);
        #[cfg(not(feature = "prohibit-unsafe"))]
        return unsafe { self.get_unchecked_mut(idx) };
    }
}

impl<Idx, T> DebugCheckIndex<Idx> for [T]
where
    Idx: SliceIndex<[T]> + Clone,
{
    #[inline(always)]
    fn iat(&self, idx: Idx) -> &Self::Output {
        debug_assert!(self.get(idx.clone()).is_some(), "Index out of bounds");
        #[cfg(feature = "prohibit-unsafe")]
        return self.index(idx);
        #[cfg(not(feature = "prohibit-unsafe"))]
        return unsafe { self.get_unchecked(idx) };
    }

    #[inline(always)]
    fn mat(&mut self, idx: Idx) -> &mut Self::Output {
        debug_assert!(self.get(idx.clone()).is_some(), "Index out of bounds");
        #[cfg(feature = "prohibit-unsafe")]
        return self.index_mut(idx);
        #[cfg(not(feature = "prohibit-unsafe"))]
        return unsafe { self.get_unchecked_mut(idx) };
    }
}

// Helper function for matching u32s against chars.
// It would be pleasant if you could pattern-match u32s against chars, but Rust does not allow this.
// Convert a u32 to a char, except if the conversion fails, return the largest char.
// Be careful to not use the result of this conversion except to pattern match against literals.
pub fn to_char_sat(c: u32) -> char {
    char::from_u32(c).unwrap_or(core::char::MAX)
}

/// \return the first byte of a UTF-8 encoded code point.
/// We do not use char because we don't want to deal with failing on surrogates.
#[inline(always)]
pub fn utf8_first_byte(cp: u32) -> u8 {
    debug_assert!(cp <= CODE_POINT_MAX);
    if cp < 0x80 {
        // One byte encoding.
        cp as u8
    } else if cp < 0x800 {
        // Two byte encoding.
        ((cp >> 6) & 0x1F) as u8 | 0b1100_0000
    } else if cp < 0x10000 {
        // Three byte encoding.
        ((cp >> 12) & 0x0F) as u8 | 0b1110_0000
    } else {
        // Four byte encoding.
        ((cp >> 18) & 0x07) as u8 | 0b1111_0000
    }
}

/// Add all of the first bytes of a code point interval to a byte bitmap.
pub fn add_utf8_first_bytes_to_bitmap(interval: Interval, bitmap: &mut ByteBitmap) {
    // Note this is an inclusive interval. It is cut where the encoded length
    // changes (most intervals lie within one length) and each piece's first
    // bytes are one run, set a word at a time: a class such as `\p{Letter}`
    // has hundreds of intervals, and the per-byte loop this replaces went
    // through `RangeInclusive::next`, which the size-first (Lite) build
    // inlines or not by whole-program accident (17% of a Unicode RegExp's
    // compile when it did not).
    let Interval { mut first, last } = interval;
    if first > last {
        return;
    }
    loop {
        let length_last = if first < 0x80 {
            0x7F
        } else if first < 0x800 {
            0x7FF
        } else if first < 0x10000 {
            0xFFFF
        } else {
            CODE_POINT_MAX
        };
        let piece_last = last.min(length_last);
        bitmap.set_range(utf8_first_byte(first), utf8_first_byte(piece_last));
        if piece_last == last {
            return;
        }
        first = piece_last + 1;
    }
}

pub trait SliceHelp {
    type Item;

    /// Given that self is sorted according to f, returns the range of indexes
    /// where f indicates equal elements.
    fn equal_range_by<'a, F>(&'a self, f: F) -> core::ops::Range<usize>
    where
        F: FnMut(&'a Self::Item) -> Ordering;
}

impl<T> SliceHelp for [T] {
    type Item = T;
    fn equal_range_by<'a, F>(&'a self, mut f: F) -> core::ops::Range<usize>
    where
        F: FnMut(&'a Self::Item) -> Ordering,
    {
        let left = self
            .binary_search_by(|v| f(v).then(Ordering::Greater))
            .unwrap_err();
        let right = self[left..]
            .binary_search_by(|v| f(v).then(Ordering::Less))
            .unwrap_err()
            + left;
        left..right
    }
}

#[inline(never)]
fn sift_down(mut root: usize, end: usize, op: &mut dyn FnMut(usize, usize, bool) -> bool) {
    loop {
        let mut child = root * 2 + 1;
        if child >= end {
            break;
        }
        if child + 1 < end && op(child, child + 1, false) {
            child += 1;
        }
        if !op(root, child, false) {
            break;
        }
        op(root, child, true);
        root = child;
    }
}

/// Zero-allocation, worst-case `O(n log n)` iterative heapsort driven through
/// one `dyn` callback (`do_swap == false` tests `a < b`; `do_swap == true`
/// swaps `a` and `b`). Replaces stdlib `ipnsort` (~4–9 KB per monomorphization)
/// on cold sort sites while keeping anti-DoS `O(n log n)` bounds and OOM safety.
#[inline(never)]
fn heapsort_by_op(n: usize, op: &mut dyn FnMut(usize, usize, bool) -> bool) {
    if n < 2 {
        return;
    }
    let mut start = n / 2;
    while start > 0 {
        start -= 1;
        sift_down(start, n, op);
    }
    let mut end = n;
    while end > 1 {
        end -= 1;
        op(0, end, true);
        sift_down(0, end, op);
    }
}

/// In-place unstable `O(n log n)` sort with zero heap allocations for cold
/// call sites (including OOM-sensitive sandbox paths).
#[doc(hidden)]
pub fn cold_sort_unstable_by<T>(s: &mut [T], mut cmp: impl FnMut(&T, &T) -> Ordering) {
    heapsort_by_op(s.len(), &mut |a, b, do_swap| {
        if do_swap {
            s.swap(a, b);
            false
        } else {
            cmp(&s[a], &s[b]) == Ordering::Less
        }
    });
}

/// Sort `order`, a permutation of positions, by `cmp`, ties by position.
///
/// Each `sort_by` with its own closure, and each `sort()` on its own element
/// type, is a whole copy of the standard library's sort: about 4.4 KB of
/// WebAssembly for an unstable sort and 8 KB for a stable one. The sorts
/// that run once per pattern or table, here and in the ZIPP engine
/// (`zipp_vm::cold_sort`), all come through this one instantiation instead.
#[doc(hidden)]
#[inline(never)]
pub fn sort_positions(order: &mut [usize], cmp: &mut dyn FnMut(usize, usize) -> Ordering) {
    heapsort_by_op(order.len(), &mut |a, b, do_swap| {
        if do_swap {
            order.swap(a, b);
            false
        } else {
            let (oa, ob) = (order[a], order[b]);
            cmp(oa, ob).then(oa.cmp(&ob)) == Ordering::Less
        }
    });
}

#[inline(never)]
fn sorted_order(n: usize, cmp: &mut dyn FnMut(usize, usize) -> Ordering) -> Vec<usize> {
    let mut order: Vec<usize> = (0..n).collect();
    sort_positions(&mut order, cmp);
    order
}

#[inline(never)]
fn apply_permutation(mut order: Vec<usize>, swap: &mut dyn FnMut(usize, usize)) {
    for i in 0..order.len() {
        let mut cur = i;
        while order[cur] != i {
            let next = order[cur];
            swap(cur, next);
            order[cur] = cur;
            cur = next;
        }
        order[cur] = cur;
    }
}

#[inline(never)]
fn apply_permutation_slice<T>(v: &mut [T], order: Vec<usize>) {
    apply_permutation(order, &mut |a, b| v.swap(a, b));
}

/// `v.sort_by(cmp)`, stable, through [`sort_positions`]. For cold call
/// sites only: each comparison is an indirect call, and a sort of two or more
/// elements allocates a single position vector and permutes `v` in place.
#[doc(hidden)]
pub fn cold_sort_by<T>(v: &mut Vec<T>, mut cmp: impl FnMut(&T, &T) -> Ordering) {
    let n = v.len();
    if n < 2 {
        return;
    }
    let order = sorted_order(n, &mut |a, b| cmp(&v[a], &v[b]));
    apply_permutation_slice(v, order);
}

// Given a byte \p b, keep its low \p mask bits, and then shift left by \p shift.
const fn mask_shift(b: u8, mask: u8, shift: u8) -> u32 {
    let masked = b & ((1 << mask) - 1);
    (masked as u32) << (shift as u32)
}

// Number of significant bits in a utf8 continuation byte.
const UTF8_CONT_SIGBITS: u8 = 6;

/// \return true if \p b is a UTF8 continutation byte.
#[inline(always)]
pub fn is_utf8_continuation(b: u8) -> bool {
    (b & 0b1100_0000) == 0b1000_0000
}

// Construct a code point from a list of bytes.
#[inline(always)]
pub fn utf8_w2(b0: u8, b1: u8) -> u32 {
    debug_assert!(!is_utf8_continuation(b0) && is_utf8_continuation(b1));
    debug_assert!(b0 >> 5 == 0b110);
    mask_shift(b0, 5, UTF8_CONT_SIGBITS) | mask_shift(b1, UTF8_CONT_SIGBITS, 0)
}

#[inline(always)]
pub fn utf8_w3(b0: u8, b1: u8, b2: u8) -> u32 {
    debug_assert!(
        !is_utf8_continuation(b0) && is_utf8_continuation(b1) && is_utf8_continuation(b2)
    );
    debug_assert!(b0 >> 4 == 0b1110);
    mask_shift(b0, 4, 2 * UTF8_CONT_SIGBITS)
        | mask_shift(b1, UTF8_CONT_SIGBITS, UTF8_CONT_SIGBITS)
        | mask_shift(b2, UTF8_CONT_SIGBITS, 0)
}

#[inline(always)]
pub fn utf8_w4(b0: u8, b1: u8, b2: u8, b3: u8) -> u32 {
    debug_assert!(
        !is_utf8_continuation(b0)
            && is_utf8_continuation(b1)
            && is_utf8_continuation(b2)
            && is_utf8_continuation(b3)
    );
    debug_assert!(b0 >> 3 == 0b11110);
    mask_shift(b0, 3, 3 * UTF8_CONT_SIGBITS)
        | mask_shift(b1, UTF8_CONT_SIGBITS, 2 * UTF8_CONT_SIGBITS)
        | mask_shift(b2, UTF8_CONT_SIGBITS, UTF8_CONT_SIGBITS)
        | mask_shift(b3, UTF8_CONT_SIGBITS, 0)
}

#[cfg(test)]
mod tests {
    use super::{ByteBitmap, Interval, SliceHelp, add_utf8_first_bytes_to_bitmap, utf8_first_byte};

    #[test]
    fn ranges() {
        let vals = [0, 1, 2, 3, 4, 4, 4, 7, 8, 9, 9];
        let fast_er = |needle: usize| vals.equal_range_by(|v| v.cmp(&needle));
        let slow_er = |needle: usize| {
            let mut left = 0;
            while left < vals.len() && vals[left] < needle {
                left += 1
            }
            let mut right = left;
            while right < vals.len() && vals[right] == needle {
                right += 1
            }
            left..right
        };

        for i in 0..10 {
            assert_eq!(fast_er(i), slow_er(i))
        }
    }

    #[test]
    fn utf8() {
        for &cp in &[
            0x0,
            0x7,
            0xFF,
            0x80,
            0xABC,
            0x7FF,
            0x800,
            0x801,
            0xFFFF,
            0x10000,
            0x10001,
            0x1FFFF,
            super::CODE_POINT_MAX - 1,
            super::CODE_POINT_MAX,
        ] {
            use super::{utf8_w2, utf8_w3, utf8_w4};
            let mut buff = [0; 4];
            let s = core::char::from_u32(cp).unwrap().encode_utf8(&mut buff);
            let bytes = s.as_bytes();
            assert_eq!(bytes[0], utf8_first_byte(cp));

            match bytes.len() {
                1 => assert_eq!(bytes[0] as u32, cp),
                2 => assert_eq!(utf8_w2(bytes[0], bytes[1]), cp),
                3 => assert_eq!(utf8_w3(bytes[0], bytes[1], bytes[2]), cp),
                4 => assert_eq!(utf8_w4(bytes[0], bytes[1], bytes[2], bytes[3]), cp),
                _ => panic!("Unexpected utf8 sequence length"),
            }
        }
    }

    #[test]
    fn test_add_utf8_first_bytes_to_bitmap() {
        let locs = [
            0, 1, 2, 3, 17, 25, 34, 99, 127, 128, 150, 255, 256, 257, 511, 512, 513, 0x7FF, 0x800,
            0x905, 0xA123, 0xFF0F, 0xFFFF, 0x10000, 0x10001, 0x1FFFF, 0x20001, 0x2FFF7, 0x50001,
            0x100000, 0x10FFFE, 0x10FFFF,
        ];
        for (idx, &first) in locs.iter().enumerate() {
            let mut expected = ByteBitmap::default();
            for &last in locs[idx..].iter() {
                assert!(first <= last);
                for cp in first..=last {
                    expected.set(utf8_first_byte(cp));
                }
                let mut bitmap = ByteBitmap::default();
                add_utf8_first_bytes_to_bitmap(Interval { first, last }, &mut bitmap);
                assert_eq!(bitmap, expected);
            }
        }
    }
}
