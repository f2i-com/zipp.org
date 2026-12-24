//! `**` on two Numbers, in a file of its own: the torch package
//! (`crates/zipp-wasm/torch`) includes it by path, so that its tensors hold
//! what the engine computes.

/// JS `**` on two Numbers (Number::exponentiate). A square and a square root
/// are correctly rounded, which the C library's `pow` is not everywhere
/// (UCRT's differs from `a * a` once in 1500), and compiled code computes
/// them itself: every tier has to agree. A power of two is its exponent.
#[inline]
pub(crate) fn js_pow(a: f64, b: f64) -> f64 {
    if b == 2.0 {
        a * a
    } else if b == 0.5 {
        // Of -0 it is +0 and of -Infinity +Infinity.
        if a == f64::NEG_INFINITY { f64::INFINITY } else { (a + 0.0).sqrt() }
    } else if a == 2.0 && b == b.trunc() && (-1022.0..=1023.0).contains(&b) {
        f64::from_bits(((b as i64 + 1023) as u64) << 52)
    } else if (a == 1.0 || a == -1.0) && !b.is_finite() {
        // C and Rust answer 1.
        f64::NAN
    } else {
        a.powf(b)
    }
}
