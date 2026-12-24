#![allow(unused_imports)]
use super::*;
use crate::bytecode::{Instr, Program, UpvalSource};
use crate::heap::{
    AsyncGenState, AsyncStateData, ClassData, GenState, Handler, Heap, HeapObj, ObjMap,
    PromiseState, PropAttr, ReactionPair, Reactions,
};
use crate::value::Value;
pub(crate) use super::js_pow::js_pow;

/// `Math.min`, `Math.max` or `Math.hypot` of numbers already coerced, for the
/// interpreter and for compiled code, so the two cannot answer differently.
pub(crate) fn math_reduce(op: crate::bytecode::MathFn, nums: &[f64]) -> f64 {
    use crate::bytecode::MathFn as M;
    if matches!(op, M::Hypot) {
        return hypot_scaled(nums);
    }
    math_extreme(op, nums.iter().copied())
}

/// `Math.max`, or `Math.min` for that `op`, of ALREADY-COERCED arguments.
#[inline]
pub(crate) fn math_extreme(op: crate::bytecode::MathFn, nums: impl Iterator<Item = f64>) -> f64 {
    let min = matches!(op, crate::bytecode::MathFn::Min);
    let mut acc = if min { f64::INFINITY } else { f64::NEG_INFINITY };
    for v in nums {
        acc = if v.is_nan() || acc.is_nan() {
            f64::NAN
        } else if v == acc {
            // f64 min/max treat -0 and +0 as equal; the spec orders -0 < +0.
            if v.is_sign_negative() == min {
                v
            } else {
                acc
            }
        } else if min {
            acc.min(v)
        } else {
            acc.max(v)
        };
    }
    acc
}

/// `Math.hypot` over ALREADY-COERCED arguments, in spec order: any ±Infinity
/// gives +Infinity (even beside a NaN), then any NaN gives NaN, then all zeros
/// give +0.
///
/// The sum is taken over the arguments SCALED by the largest magnitude, as V8
/// does, with the same Kahan compensation, so the digits match node's.
/// `sqrt(Σ v²)` unscaled is not an approximation of the result but a different
/// value: the square overflows above ~1.3e154 and underflows below ~1e-162, so
/// `Math.hypot(1e300, 1e300)` returned Infinity and `Math.hypot(3e-200,
/// 4e-200)` returned 0, where both results are ordinary finite doubles. Every
/// tier funnels here (interpreter, the `MathSpread` fallback and the JIT's
/// two-argument helper) so they cannot answer differently.
pub(crate) fn hypot_scaled(nums: &[f64]) -> f64 {
    let mut max = 0.0f64;
    let mut has_nan = false;
    for &v in nums {
        if v.is_infinite() {
            return f64::INFINITY;
        }
        if v.is_nan() {
            has_nan = true;
        } else {
            max = max.max(v.abs());
        }
    }
    if has_nan {
        return f64::NAN;
    }
    if max == 0.0 {
        // Every argument is ±0, or there are none: +0.
        return 0.0;
    }
    let (mut sum, mut compensation) = (0.0f64, 0.0f64);
    for &v in nums {
        let x = v / max;
        let summand = x * x - compensation;
        let preliminary = sum + summand;
        compensation = (preliminary - sum) - summand;
        sum = preliminary;
    }
    max * sum.sqrt()
}

/// A single-argument `Math.<op>` computation, matching JS where it diverges
/// from Rust (`round` half-up; `sign` preserves ±0 and maps NaN→NaN). The
/// variadic/binary ops never reach here with the real call paths; they fall
/// back to operating on the one value provided.
pub(crate) fn math_unary(op: crate::bytecode::MathFn, x: f64) -> f64 {
    use crate::bytecode::MathFn as M;
    match op {
        M::Abs => x.abs(),
        M::Floor => x.floor(),
        M::Ceil => x.ceil(),
        M::Round => {
            // Spec Math.round: preserve NaN/±Infinity/±0; (0,0.5)→+0, [-0.5,0)→-0
            // (so 1/Math.round(-0.4) is -Infinity); else half-up via floor(x+0.5).
            // The explicit (0,0.5)/[-0.5,0) branches also fix the fp edge where
            // x+0.5 rounds up to 1 for the largest double below 0.5.
            if x.is_nan() || x.is_infinite() || x == 0.0 {
                x
            } else if x > 0.0 && x < 0.5 {
                0.0
            } else if x < 0.0 && x >= -0.5 {
                -0.0
            } else if x.abs() >= 4503599627370496.0 {
                // |x| >= 2^52: every double is already an integer, and x+0.5 would
                // round the magnitude UP to the next representable value, so
                // Math.round(-(2^53-1)) must return x unchanged.
                x
            } else {
                (x + 0.5).floor()
            }
        }
        M::Trunc => x.trunc(),
        M::Sign => {
            if x.is_nan() {
                f64::NAN
            } else if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                x
            }
        }
        M::Sqrt => x.sqrt(),
        M::Cbrt => x.cbrt(),
        M::Exp => x.exp(),
        M::Log => x.ln(),
        M::Log2 => x.log2(),
        M::Log10 => x.log10(),
        M::Sin => x.sin(),
        M::Cos => x.cos(),
        M::Tan => x.tan(),
        M::Asin => x.asin(),
        M::Acos => x.acos(),
        M::Atan => x.atan(),
        M::Expm1 => x.exp_m1(),
        M::Log1p => x.ln_1p(),
        M::Sinh => x.sinh(),
        M::Cosh => x.cosh(),
        M::Tanh => x.tanh(),
        M::Asinh => x.asinh(),
        M::Acosh => acosh(x),
        M::Atanh => atanh(x),
        // Math.clz32: leading zeros of ToUint32(x). Math.fround: round to f32.
        M::Clz32 => to_uint32(x).leading_zeros() as f64,
        M::Fround => x as f32 as f64,
        // Pow/Atan2/Imul/Min/Max/Hypot aren't unary; degrade gracefully.
        M::Min | M::Max => x,
        M::Hypot => x.abs(),
        M::Pow | M::Atan2 | M::Imul => f64::NAN,
    }
}

/// `Math.pow`, `Math.atan2` and `Math.imul` on their two (already ToNumber'd)
/// operands.
pub(crate) fn math_binary(op: crate::bytecode::MathFn, a: f64, b: f64) -> f64 {
    use crate::bytecode::MathFn as M;
    match op {
        M::Pow => js_pow(a, b),
        M::Atan2 => a.atan2(b),
        M::Imul => (to_uint32(a).wrapping_mul(to_uint32(b)) as i32) as f64,
        _ => math_unary(op, a),
    }
}

/// `Math.acosh(x)`.
///
/// Rust's `f64::acosh` is `ln(x + sqrt(x-1)*sqrt(x+1))`, whose argument is
/// `1 + tiny` for x just above 1 — the addition to 1 throws away every bit of
/// `tiny` below 2^-52, so `acosh(1.0000000000000013)` came out
/// 5.1619136520741884e-8 against the correct 5.1619136559035694e-8 (a relative
/// error near 1e-9, orders of magnitude past the 2-ULP the tests allow).
/// Reassociating around `ln_1p` keeps the small term small.
fn acosh(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x < 1.0 {
        return f64::NAN;
    }
    // Beyond 2^28, x*x overflows the useful range and acosh(x) → ln(2x).
    if x >= 268_435_456.0 {
        return x.ln() + std::f64::consts::LN_2;
    }
    if x > 2.0 {
        return (2.0 * x - 1.0 / (x + (x * x - 1.0).sqrt())).ln();
    }
    let t = x - 1.0; // exact for 1 ≤ x ≤ 2 (Sterbenz)
    (t + (2.0 * t + t * t).sqrt()).ln_1p()
}

/// `Math.atanh(x)`.
///
/// Rust's `f64::atanh` applies `0.5 * ln_1p(2x / (1 - x))` to the SIGNED
/// argument. For x near -1 that leaves `1 - x ≈ 2`, so the quotient lands a
/// few ULP from -1 and `ln_1p` is handed a value with almost no significant
/// bits left: `atanh(-0.9999999999999983)` came out -17.395445210310893 instead
/// of -17.36094877456742. Folding the sign FIRST puts the cancelling term in
/// the denominator, where `1 - |x|` is exact.
fn atanh(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    let a = x.abs();
    if a > 1.0 {
        return f64::NAN;
    }
    if a == 1.0 {
        return f64::INFINITY.copysign(x);
    }
    let t = if a < 0.5 {
        // Split so that small |x| does not cancel inside the quotient:
        // 2a + 2a²/(1-a) == 2a/(1-a), but the leading term stays exact.
        0.5 * (2.0 * a + 2.0 * a * a / (1.0 - a)).ln_1p()
    } else {
        0.5 * ((a + a) / (1.0 - a)).ln_1p()
    };
    t.copysign(x)
}

/// `Math.f16round(x)`: round `x` to the nearest IEEE-754 binary16 (half) value
/// (round-ties-to-even), returned as an f64. NaN/±0/±Infinity pass through;
/// magnitudes at/above the round-to-infinity threshold (65520) become ±Infinity.
pub(crate) fn f16_round(x: f64) -> f64 {
    if !x.is_finite() {
        return x; // NaN, ±Infinity
    }
    if x == 0.0 {
        return x; // preserves ±0
    }
    let neg = x.is_sign_negative();
    let a = x.abs();
    // Largest finite half is 65504; the round-to-nearest-even tie point to infinity
    // is 65520 (midpoint between 65504 and 2^16).
    if a >= 65520.0 {
        return if neg {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    // Determine the binade exponent e with 2^e <= a < 2^(e+1) (robust to log2 noise).
    let mut e = a.log2().floor() as i32;
    while (e as f64).exp2() > a {
        e -= 1;
    }
    while ((e + 1) as f64).exp2() <= a {
        e += 1;
    }
    // Half has a 10-bit fraction → ulp = 2^(e-10) for normals; subnormals (e < -14)
    // share the fixed ulp 2^-24.
    let ulp_exp = if e < -14 { -24 } else { e - 10 };
    let ulp = (ulp_exp as f64).exp2();
    let rounded = (a / ulp).round_ties_even() * ulp;
    if neg {
        -rounded
    } else {
        rounded
    }
}

/// Decode an IEEE-754 binary16 (half) bit pattern to an f64 (exact — every half
/// value is representable as an f64). Drives `DataView.prototype.getFloat16`.
pub(crate) fn f16_bits_to_f64(bits: u16) -> f64 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = (bits >> 10) & 0x1f;
    let mant = (bits & 0x3ff) as f64;
    match exp {
        0 => sign * mant * 2f64.powi(-24), // subnormal (±0 when mant == 0)
        0x1f if mant == 0.0 => sign * f64::INFINITY, // ±Infinity
        0x1f => f64::NAN,                  // NaN
        _ => sign * (1.0 + mant / 1024.0) * 2f64.powi((exp as i32) - 15),
    }
}

/// Encode an f64 as the nearest IEEE-754 binary16 (half) bit pattern, rounding
/// ties to even (overflow → ±Infinity, NaN → a canonical quiet NaN). Drives
/// `DataView.prototype.setFloat16`.
pub(crate) fn f64_to_f16_bits(f: f64) -> u16 {
    if f.is_nan() {
        return 0x7e00;
    }
    let sign: u16 = if f.is_sign_negative() { 0x8000 } else { 0 };
    let a = f.abs();
    if a.is_infinite() || a >= 65520.0 {
        return sign | 0x7c00; // ±Infinity (65520 is the round-to-Inf tie point)
    }
    if a == 0.0 {
        return sign;
    }
    let bits = a.to_bits();
    let e = ((bits >> 52) & 0x7ff) as i32 - 1023; // unbiased binary exponent
    let m = bits & 0x000f_ffff_ffff_ffff; // 52-bit trailing significand
    if e < -14 {
        // Subnormal half: round (a / 2^-24) to a nearest even integer mantissa.
        // a = (2^52 | m) * 2^(e-52); divide by 2^-24 → shift right by (28 - e).
        let full = (1u64 << 52) | m;
        let shift = (28 - e) as u32;
        let rounded = round_shift_u64(full, shift);
        // `rounded == 1024` naturally becomes the smallest NORMAL (exp 1, mant 0).
        return sign | (rounded as u16);
    }
    // Normal half: round the 52-bit significand to 10 bits (ties to even).
    let f16_exp = (e + 15) as u16; // 1..=30 here (a < 65520 ⇒ no exp-15 overflow)
    let rounded_mant = round_shift_u64(m, 42);
    if rounded_mant == 1024 {
        // Mantissa carried out → bump the exponent (never reaches Inf for a<65520).
        return sign | ((f16_exp + 1) << 10);
    }
    sign | (f16_exp << 10) | (rounded_mant as u16)
}

/// `val >> shift`, rounded to nearest with ties to even.
fn round_shift_u64(val: u64, shift: u32) -> u64 {
    if shift == 0 {
        return val;
    }
    if shift >= 64 {
        return 0;
    }
    let quotient = val >> shift;
    let remainder = val & ((1u64 << shift) - 1);
    let half = 1u64 << (shift - 1);
    if remainder > half || (remainder == half && (quotient & 1) == 1) {
        quotient + 1
    } else {
        quotient
    }
}

/// `Math.sumPrecise(numbers)`: the correctly-rounded sum of the finite f64s, via
/// Shewchuk's non-overlapping-partials algorithm. NaN if any input is NaN or if
/// both +∞ and −∞ appear; otherwise the lone infinity if present. The empty sum
/// (and an all-`-0` sum) is −0.
pub(crate) fn sum_precise(nums: &[f64]) -> f64 {
    let mut has_pos_inf = false;
    let mut has_neg_inf = false;
    let mut all_neg_zero = true;
    for &x in nums {
        if x.is_nan() {
            return f64::NAN;
        }
        if x.is_infinite() {
            if x > 0.0 {
                has_pos_inf = true;
            } else {
                has_neg_inf = true;
            }
        }
        // A value that is not negative zero makes the (possible) zero result +0.
        if !(x == 0.0 && x.is_sign_negative()) {
            all_neg_zero = false;
        }
    }
    if has_pos_inf && has_neg_inf {
        return f64::NAN;
    }
    if has_pos_inf {
        return f64::INFINITY;
    }
    if has_neg_inf {
        return f64::NEG_INFINITY;
    }
    // Exact fixed-point accumulation: every finite f64 is ±m·2^E with m < 2^53
    // and E ∈ [-1074, 971], so the exact sum of ANY number of them fits a
    // ~2100-bit signed fixed-point accumulator (bit p holds weight 2^(p−1074)).
    // Per-limb i128s defer carries (2^63 elements of headroom). The value is
    // rounded ONCE at the end (to nearest, ties to even), so the result is
    // correct even where intermediate f64 partial sums would overflow:
    // MAX + MAX − tiny must round DOWN to MAX_F64, not blow up to Infinity.
    const LIMBS: usize = 36; // 2304 bits ≥ top weight 2^1023 ⇒ bit 2097, + headroom
    let mut acc = [0i128; LIMBS];
    for &x in nums {
        if x == 0.0 {
            continue;
        }
        let bits = x.to_bits();
        let neg = bits >> 63 != 0;
        let exp_field = ((bits >> 52) & 0x7ff) as i32;
        let frac = bits & ((1u64 << 52) - 1);
        let (m, e) = if exp_field == 0 {
            (frac, -1074) // subnormal
        } else {
            (frac | (1u64 << 52), exp_field - 1075)
        };
        let pos = (e + 1074) as usize;
        let (idx, sh) = (pos / 64, pos % 64);
        let wide = (m as u128) << sh; // ≤ 116 bits — spans two limbs
        let (lo, hi) = (wide as u64, (wide >> 64) as u64);
        if neg {
            acc[idx] -= lo as i128;
            acc[idx + 1] -= hi as i128;
        } else {
            acc[idx] += lo as i128;
            acc[idx + 1] += hi as i128;
        }
    }
    // Carry-normalize into a base-2^64 magnitude + sign. A final carry of −1
    // means the whole number is negative — two's-complement it back.
    let mut limbs = [0u64; LIMBS];
    let mut carry: i128 = 0;
    for i in 0..LIMBS {
        let total = acc[i] + carry;
        let rem = (total & 0xFFFF_FFFF_FFFF_FFFF_i128) as u64; // total mod 2^64 ∈ [0, 2^64)
        carry = (total - rem as i128) >> 64;
        limbs[i] = rem;
    }
    let negative = carry < 0;
    if negative {
        let mut c = 1u64;
        for l in limbs.iter_mut() {
            let (s, o) = (!*l).overflowing_add(c);
            *l = s;
            c = u64::from(o);
        }
    }
    // Top set bit ⇒ the result's binade; round at its 53-bit ULP (clamped to
    // bit 0 — everything at or below 2^-1074 is exact in a subnormal result).
    let mut top: i64 = -1;
    for i in (0..LIMBS).rev() {
        if limbs[i] != 0 {
            top = (i as i64) * 64 + (63 - limbs[i].leading_zeros() as i64);
            break;
        }
    }
    if top < 0 {
        return if all_neg_zero { -0.0 } else { 0.0 };
    }
    let ulp = (top - 52).max(0); // bit position of the result's lowest kept bit
    let bit_at = |p: i64| (limbs[(p / 64) as usize] >> (p % 64)) & 1 == 1;
    // The 53 (or fewer) kept bits, as an integer.
    let q0 = {
        let (idx, sh) = ((ulp / 64) as usize, (ulp % 64) as u32);
        let lo = limbs[idx] >> sh;
        let hi = if sh > 0 && idx + 1 < LIMBS {
            limbs[idx + 1] << (64 - sh)
        } else {
            0
        };
        lo | hi
    };
    let round = ulp > 0 && bit_at(ulp - 1);
    let sticky = ulp > 1 && {
        let (idx, sh) = (((ulp - 1) / 64) as usize, ((ulp - 1) % 64) as u32);
        limbs[..idx].iter().any(|&l| l != 0) || (limbs[idx] & ((1u64 << sh) - 1)) != 0
    };
    let q = if round && (sticky || q0 & 1 == 1) {
        q0 + 1
    } else {
        q0
    };
    // Exact power of two for the scale; q·2^(ulp−1074) is exact (≤ 53
    // significant bits landing on representable weights), and a magnitude at
    // or beyond 2^1024 overflows to Infinity in the multiply per IEEE 754 —
    // which IS the correctly-rounded answer there.
    let k = (ulp - 1074) as i32;
    let scale = if k >= -1022 {
        if k <= 1023 {
            f64::from_bits(((k + 1023) as u64) << 52)
        } else {
            f64::INFINITY
        }
    } else {
        f64::from_bits(1u64 << (k + 1074)) // subnormal power of two
    };
    let mag = (q as f64) * scale;
    if negative {
        -mag
    } else {
        mag
    }
}

/// `Number.isInteger`: a number with no fractional part (no coercion).
pub(crate) fn num_is_integer(v: Value) -> bool {
    if v.is_int() {
        true
    } else if v.is_double() {
        let n = v.as_f64();
        n.is_finite() && n.fract() == 0.0
    } else {
        false
    }
}

/// `Number.isFinite`: a finite number (no coercion).
pub(crate) fn num_is_finite(v: Value) -> bool {
    v.is_int() || (v.is_double() && v.as_f64().is_finite())
}

/// `Number.isSafeInteger`: an integer within ±(2^53 − 1).
pub(crate) fn num_is_safe_integer(v: Value) -> bool {
    num_is_integer(v) && {
        let n = if v.is_int() {
            v.as_int() as f64
        } else {
            v.as_f64()
        };
        n.abs() <= 9_007_199_254_740_991.0
    }
}

// ── Date helpers (proleptic Gregorian, UTC; Howard Hinnant's algorithms) ──

/// Days since 1970-01-01 for (year, month 1..=12, day) — `day` may be out of
/// [1,31] and is carried linearly (so day 0 = the prior day), matching JS's
/// field normalization.
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// (year, month 1..=12, day) from days since 1970-01-01.
pub(crate) fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = (if z >= 0 { z } else { z - 146096 }) / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Break epoch ms into UTC parts: (year, month0, day, hour, min, sec, ms,
/// weekday 0=Sun..6=Sat). Uses floored division so negative ms work.
pub(crate) fn date_parts(ms: f64) -> (i64, i64, i64, i64, i64, i64, i64, i64) {
    let total = ms.floor() as i64;
    let day = total.div_euclid(86_400_000);
    let rem = total.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(day);
    let h = rem / 3_600_000;
    let mi = (rem / 60_000) % 60;
    let s = (rem / 1000) % 60;
    let mss = rem % 1000;
    let wd = (day.rem_euclid(7) + 4) % 7; // 1970-01-01 was a Thursday (4)
    (y, m - 1, d, h, mi, s, mss, wd)
}

/// Epoch ms from UTC components (month0-based; out-of-range fields normalized
/// like JS). NOTE: the legacy 2-digit-year→19xx mapping is applied by the numeric
/// CONSTRUCTORS (`Date.UTC`, `new Date(y,m,…)`), NOT here — ISO string parsing
/// must take the year literally (year 1 = 1, not 1901).
pub(crate) fn ms_from_utc(y: i64, mo0: i64, d: i64, h: i64, mi: i64, s: i64, ms: i64) -> f64 {
    let year = y + mo0.div_euclid(12);
    let month = mo0.rem_euclid(12); // 0-based → 1-based below
    let days = days_from_civil(year, month + 1, d);
    days as f64 * 86_400_000.0
        + h as f64 * 3_600_000.0
        + mi as f64 * 60_000.0
        + s as f64 * 1000.0
        + ms as f64
}

/// The legacy 2-digit-year mapping for the Number-domain constructor path.
pub(crate) fn legacy_year_f64(y: f64) -> f64 {
    if (0.0..=99.0).contains(&y) {
        1900.0 + y
    } else {
        y
    }
}

/// Epoch ms from UTC components as the SPEC's MakeDay/MakeTime/MakeDate over
/// f64 NUMBERS — with the spec's exact IEEE-754 association, so huge component
/// values round/overflow exactly like `day × msPerDay + time` requires
/// (`Date.UTC(1970, 0, 213503982336, 0, 0, 0, -18446744073709552000)` is the
/// FINITE 34447360 — the two ~1.8e19 terms cancel only if each is rounded the
/// way the spec's operation order produces). Components must be ToInteger'd
/// (truncated) finite Numbers; a year too large for the i64 civil-day math is
/// NaN (it would TimeClip to NaN regardless).
pub(crate) fn ms_from_utc_f64(y: f64, mo0: f64, d: f64, h: f64, mi: f64, s: f64, ms: f64) -> f64 {
    // MakeDay: ym = y + floor(m / 12), month = m modulo 12.
    let ym = y + (mo0 / 12.0).floor();
    let mn = mo0.rem_euclid(12.0);
    if !ym.is_finite() || ym.abs() > 1.0e9 {
        return f64::NAN;
    }
    let day = days_from_civil(ym as i64, mn as i64 + 1, 1) as f64 + d - 1.0;
    // MakeTime: ((h·msPerHour + m·msPerMinute) + s·msPerSecond) + milli.
    let time = ((h * 3_600_000.0 + mi * 60_000.0) + s * 1_000.0) + ms;
    // MakeDate: day × msPerDay + time.
    day * 86_400_000.0 + time
}

/// JS TimeClip: NaN if non-finite or |t| > 8.64e15 (±100M days); else truncate
/// toward zero to an integer millisecond.
pub(crate) fn time_clip(n: f64) -> f64 {
    if !n.is_finite() || n.abs() > 8.64e15 {
        f64::NAN
    } else {
        // Spec step 3 is `ToInteger(time) + (+0)`: the `+ 0.0` exists to normalize a
        // truncated -0 to +0 (Rust's (-0.0).trunc() preserves the negative-zero bit).
        n.trunc() + 0.0
    }
}

/// `toISOString` form: `YYYY-MM-DDTHH:mm:ss.sssZ` (±YYYYYY outside 0..=9999).
pub(crate) fn date_to_iso(ms: f64) -> String {
    let (y, mo0, d, h, mi, s, mss, _) = date_parts(ms);
    if (0..=9999).contains(&y) {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            y,
            mo0 + 1,
            d,
            h,
            mi,
            s,
            mss
        )
    } else {
        let sign = if y < 0 { '-' } else { '+' };
        format!(
            "{}{:06}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            sign,
            y.abs(),
            mo0 + 1,
            d,
            h,
            mi,
            s,
            mss
        )
    }
}

/// Abbreviated weekday names, `date_parts` weekday order (0 = Sunday).
const WEEKDAY: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
/// Abbreviated month names, 0-based (`date_parts` month0 order).
const MONTH: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A year zero-padded to at least 4 digits, a negative year sign-prefixed
/// (`-1` → `-0001`, `20` → `0020`, `2014` → `2014`) — the year field shared by the
/// `Date.prototype.to{,UTC,Date}String` forms.
fn fmt_year(y: i64) -> String {
    if y < 0 {
        format!("-{:04}", -y)
    } else {
        format!("{:04}", y)
    }
}

/// `Date.prototype.toDateString`: `"Thu Jan 01 1970"` (Weekday Mon DD YYYY, UTC).
pub(crate) fn date_to_date_string(ms: f64) -> String {
    let (y, mo0, d, _, _, _, _, wd) = date_parts(ms);
    format!(
        "{} {} {:02} {}",
        WEEKDAY[wd as usize],
        MONTH[mo0 as usize],
        d,
        fmt_year(y)
    )
}

/// `Date.prototype.toTimeString`: `"00:00:00 GMT+0000"`. The engine is UTC-only, so
/// the zone is always `GMT+0000` and the optional `(Zone Name)` suffix is omitted.
pub(crate) fn date_to_time_string(ms: f64) -> String {
    let (_, _, _, h, mi, s, _, _) = date_parts(ms);
    format!("{:02}:{:02}:{:02} GMT+0000", h, mi, s)
}

/// `Date.prototype.toString`: DateString + " " + TimeString + TimeZone, e.g.
/// `"Thu Jan 01 1970 00:00:00 GMT+0000"`. `"Invalid Date"` for a NaN time.
pub(crate) fn date_to_string(ms: f64) -> String {
    if ms.is_nan() {
        return "Invalid Date".to_string();
    }
    format!("{} {}", date_to_date_string(ms), date_to_time_string(ms))
}

/// `Date.prototype.toUTCString` (and its legacy `toGMTString` alias):
/// `"Thu, 01 Jan 1970 00:00:00 GMT"` (Weekday, DD Mon YYYY HH:MM:SS GMT).
pub(crate) fn date_to_utc_string(ms: f64) -> String {
    let (y, mo0, d, h, mi, s, _, wd) = date_parts(ms);
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        WEEKDAY[wd as usize],
        d,
        MONTH[mo0 as usize],
        fmt_year(y),
        h,
        mi,
        s
    )
}

/// Date-string parsing, in the two layers every engine has.
///
/// 21.4.3.2 `Date.parse` first tries the **Date Time String Format** of
/// 21.4.1.20 — the only shape the spec pins down — and, failing that, falls back
/// to an implementation-defined heuristic. Folding the two into one permissive
/// scan (what this used to be) makes the strict form accept things it must
/// reject: `1997-3-8T11:19:20`, `1997-03-08T1:1`, `1997-03-08T` and
/// `1997-03-08T11:19:10-07` are all NaN in V8 and SpiderMonkey precisely
/// because a `T` selects the strict grammar, while the SAME fields after a
/// SPACE reach the legacy parser and are accepted
/// (staging/sm/Date/non-iso.js).
///
/// `parse_iso_date_time` is the strict layer; `parse_legacy_date` is the
/// heuristic one, modelled on V8's `DateParser` (`src/date/dateparser*`) because
/// that is the behaviour test262's staging tests were written against.
pub(crate) fn parse_date(s: &str) -> f64 {
    let s = s.trim();
    if let Some(t) = parse_iso_date_time(s) {
        return time_clip(t);
    }
    time_clip(parse_legacy_date(s))
}

// ---- strict: the Date Time String Format (21.4.1.20) -----------------------

/// Read exactly `n` ASCII digits at `i`, advancing `i`.
fn take_digits(b: &[u8], i: &mut usize, n: usize) -> Option<i64> {
    if *i + n > b.len() {
        return None;
    }
    let mut v: i64 = 0;
    for k in 0..n {
        let c = b[*i + k];
        if !c.is_ascii_digit() {
            return None;
        }
        v = v * 10 + (c - b'0') as i64;
    }
    *i += n;
    Some(v)
}

/// `YYYY-MM-DDTHH:mm:ss.sssZ` and its documented subsets, with every field
/// range-checked. Returns `None` (not NaN) when the string is not in this
/// format at all, so the caller can try the legacy parser; a string that IS in
/// this format but carries an out-of-range field returns `Some(NaN)` — it must
/// not fall through and be re-read by the looser grammar.
fn parse_iso_date_time(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut i = 0usize;
    // `YYYY`, or an expanded `±YYYYYY`. A negative zero year is not a year.
    let year = if b.first() == Some(&b'+') || b.first() == Some(&b'-') {
        let neg = b[0] == b'-';
        i = 1;
        let y = take_digits(b, &mut i, 6)?;
        if neg && y == 0 {
            return Some(f64::NAN);
        }
        if neg {
            -y
        } else {
            y
        }
    } else {
        take_digits(b, &mut i, 4)?
    };
    let mut month = 1i64;
    let mut day = 1i64;
    if b.get(i) == Some(&b'-') {
        i += 1;
        month = take_digits(b, &mut i, 2)?;
        if b.get(i) == Some(&b'-') {
            i += 1;
            day = take_digits(b, &mut i, 2)?;
        }
    }
    let (mut h, mut mi, mut sec, mut ms) = (0i64, 0i64, 0i64, 0i64);
    let mut has_time = false;
    // A lowercase `t`/`z` is not in the grammar, but every engine accepts it and
    // real-world data carries it, so the STRICT layer takes both spellings. The
    // legacy layer still rejects `t` outright, which is what keeps
    // `1997-3-8T11:19:20` (one-digit month, so not the strict format) NaN.
    if b.get(i) == Some(&b'T') || b.get(i) == Some(&b't') {
        has_time = true;
        i += 1;
        h = take_digits(b, &mut i, 2)?;
        if b.get(i) != Some(&b':') {
            return None;
        }
        i += 1;
        mi = take_digits(b, &mut i, 2)?;
        if b.get(i) == Some(&b':') {
            i += 1;
            sec = take_digits(b, &mut i, 2)?;
            if b.get(i) == Some(&b'.') {
                i += 1;
                // The grammar spells exactly three digits, but every engine
                // accepts any number of them (and `toJSON` round-trips are not
                // the only producers) — take the first three, ignore the rest.
                let start = i;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                if i == start {
                    return None;
                }
                let frac = &s[start..i];
                let mut scaled = String::with_capacity(3);
                scaled.push_str(&frac[..frac.len().min(3)]);
                while scaled.len() < 3 {
                    scaled.push('0');
                }
                ms = scaled.parse::<i64>().ok()?;
            }
        }
    }
    // `Z`, or `±HH:mm`. Absent: a date-only form is UTC and a date-time is local
    // time — identical here, since this engine's local time zone IS UTC
    // (`getTimezoneOffset` is 0 unconditionally).
    let mut offset_min = 0i64;
    let mut has_zone = false;
    if i < b.len() {
        has_zone = true;
        match b[i] {
            b'Z' | b'z' => {
                i += 1;
            }
            b'+' | b'-' => {
                let sign = if b[i] == b'-' { -1 } else { 1 };
                i += 1;
                let oh = take_digits(b, &mut i, 2)?;
                // `±HH:mm`, or the colon-less `±HHmm` every engine also takes.
                // An hours-ONLY `±HH` is not accepted here: `1997-03-08T11:19:10-07`
                // must be NaN (staging/sm/Date/non-iso.js), and only the legacy
                // layer — reached through a SPACE separator — reads that form.
                let om = if b.get(i) == Some(&b':') {
                    i += 1;
                    take_digits(b, &mut i, 2)?
                } else {
                    take_digits(b, &mut i, 2)?
                };
                if oh > 23 || om > 59 {
                    return Some(f64::NAN);
                }
                offset_min = sign * (oh * 60 + om);
            }
            _ => return None,
        }
    }
    if i != b.len() {
        return None;
    }
    // `DateTimeUTCOffset` only follows a `TimeSpec`, so a zone with no time
    // (`1970-01-01Z`) is not in the format.
    if has_zone && !has_time {
        return None;
    }
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || h > 24
        || mi > 59
        || sec > 59
        || (h == 24 && (mi != 0 || sec != 0 || ms != 0))
    {
        return Some(f64::NAN);
    }
    Some(ms_from_utc(year, month - 1, day, h, mi, sec, ms) - offset_min as f64 * 60_000.0)
}

// ---- heuristic: the legacy forms (V8's DateParser) -------------------------

fn is_day_num(n: i64) -> bool {
    (1..=31).contains(&n)
}

/// Everything the Date Time String Format does not cover: `toString` /
/// `toUTCString` output (`Thu Jan 01 1970 00:00:00 GMT+0000`), the
/// space-separated relaxed ISO forms (`1997-3-8 11:19:20`), and the US
/// `M/D/Y` + month-name orderings (`12/25/1995`, `may 1 1999`, `1 1999 may`).
///
/// Ordering and the two-digit-year window follow V8's `DayComposer::Write`:
/// three bare numbers are `Y/M/D` when the first cannot be a day-of-month and
/// `M/D/Y` otherwise; with a month NAME the first number is the day when it can
/// be one and the year otherwise; and a year of 0–49 means 20xx, 50–99 means
/// 19xx. staging/sm/Date/two-digit-years.js asserts exactly that, across
/// 100 × 12 × 31 dates plus 1000 written-month ones.
fn parse_legacy_date(s: &str) -> f64 {
    let b = s.as_bytes();
    let mut i = 0usize;
    // Up to three bare numbers (a fourth is a parse failure, which is what makes
    // `1997-03-08 11` — year, month, day, then a stray hour — NaN).
    let mut nums: Vec<i64> = Vec::new();
    let mut named_month: Option<i64> = None;
    let mut time: Option<(i64, i64, i64, i64)> = None;
    let mut pm: Option<bool> = None;
    let mut tz_utc = false;
    let mut offset_min: Option<i64> = None;

    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() || c == b',' {
            i += 1;
            continue;
        }
        // `(…)` is a comment — the `(Australian Eastern Daylight Time)` tail of
        // a `toString`. Nesting counts, as in V8.
        if c == b'(' {
            let mut depth = 0usize;
            while i < b.len() {
                if b[i] == b'(' {
                    depth += 1;
                } else if b[i] == b')' {
                    depth -= 1;
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
                i += 1;
            }
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            let n: i64 = match s[start..i].parse() {
                Ok(v) => v,
                Err(_) => return f64::NAN, // absurdly long digit run
            };
            if b.get(i) == Some(&b':') {
                // A time: HH:mm[:ss[.sss]].
                if time.is_some() {
                    return f64::NAN;
                }
                i += 1;
                let m = match read_uint(b, &mut i) {
                    Some(v) => v,
                    None => return f64::NAN,
                };
                let mut sec = 0i64;
                let mut ms = 0i64;
                if b.get(i) == Some(&b':') {
                    i += 1;
                    sec = match read_uint(b, &mut i) {
                        Some(v) => v,
                        None => return f64::NAN,
                    };
                }
                if b.get(i) == Some(&b'.') && b.get(i + 1).is_some_and(|d| d.is_ascii_digit()) {
                    i += 1;
                    let fs = i;
                    while i < b.len() && b[i].is_ascii_digit() {
                        i += 1;
                    }
                    let frac = &s[fs..i];
                    let mut scaled = String::with_capacity(3);
                    scaled.push_str(&frac[..frac.len().min(3)]);
                    while scaled.len() < 3 {
                        scaled.push('0');
                    }
                    ms = scaled.parse::<i64>().unwrap_or(0);
                }
                time = Some((n, m, sec, ms));
            } else {
                if nums.len() == 3 {
                    return f64::NAN;
                }
                nums.push(n);
                // `1997-3-8` / `5/1/1999`: the separator belongs to the date.
                if b.get(i) == Some(&b'-') || b.get(i) == Some(&b'/') {
                    i += 1;
                }
            }
            continue;
        }
        if c == b'+' || c == b'-' {
            let sign = if c == b'-' { -1 } else { 1 };
            // V8's rule: a sign is a time-zone offset once a time (or an
            // explicit UTC marker) has been seen, and otherwise the sign of a
            // date number — which is how `+001997-3-8 11:19:20` and this
            // engine's own `Sat Jan 01 -0001 …` both parse.
            if time.is_some() || tz_utc {
                i += 1;
                let oh = match read_uint(b, &mut i) {
                    Some(v) => v,
                    None => return f64::NAN,
                };
                // Checked arithmetic: `read_uint` accepts any digit run that
                // fits an i64, and a wrapped `oh * 60` landed absurd offsets
                // back in range (`+307445734561825861:00` read as +44 minutes).
                let minutes = if b.get(i) == Some(&b':') {
                    i += 1;
                    let om = match read_uint(b, &mut i) {
                        Some(v) => v,
                        None => return f64::NAN,
                    };
                    oh.checked_mul(60).and_then(|m| m.checked_add(om))
                } else if oh >= 100 {
                    // `-0700` — hours and minutes written without the colon.
                    (oh / 100).checked_mul(60).and_then(|m| m.checked_add(oh % 100))
                } else {
                    // `-07` — hours only.
                    oh.checked_mul(60)
                };
                match minutes {
                    Some(m) => offset_min = Some(sign * m),
                    None => return f64::NAN,
                }
                continue;
            }
            i += 1;
            let n = match read_uint(b, &mut i) {
                Some(v) => v,
                None => return f64::NAN,
            };
            if nums.len() == 3 {
                return f64::NAN;
            }
            nums.push(sign * n);
            if b.get(i) == Some(&b'-') || b.get(i) == Some(&b'/') {
                i += 1;
            }
            continue;
        }
        if c.is_ascii_alphabetic() {
            let start = i;
            while i < b.len() && b[i].is_ascii_alphabetic() {
                i += 1;
            }
            let word = &s[start..i];
            // V8 keys its keyword table on the first three letters and ignores
            // whatever follows, so `March` and `Mar` are the same token.
            let key: String = word
                .chars()
                .take(3)
                .flat_map(crate::vm::special_casing::to_lower)
                .collect();
            if let Some(m) = MONTH.iter().position(|x| x.eq_ignore_ascii_case(&key)) {
                if named_month.is_some() {
                    return f64::NAN;
                }
                named_month = Some(m as i64);
            } else if WEEKDAY.iter().any(|w| w.eq_ignore_ascii_case(&key)) {
                // Ignored — never validated against the date.
            } else if word.eq_ignore_ascii_case("gmt")
                || word.eq_ignore_ascii_case("ut")
                || word.eq_ignore_ascii_case("utc")
                || word.eq_ignore_ascii_case("z")
            {
                tz_utc = true;
                if offset_min.is_none() {
                    offset_min = Some(0);
                }
            } else if word.eq_ignore_ascii_case("am") {
                pm = Some(false);
            } else if word.eq_ignore_ascii_case("pm") {
                pm = Some(true);
            } else {
                return f64::NAN;
            }
            continue;
        }
        // Anything else (including a bare `T`, which selects the STRICT grammar
        // and so must not be readable here) is not a legacy date.
        return f64::NAN;
    }

    // DayComposer::Write.
    if nums.is_empty() {
        return f64::NAN;
    }
    while nums.len() < 3 {
        nums.push(1);
    }
    let (year, month, day) = match named_month {
        None => {
            if !is_day_num(nums[0]) {
                (nums[0], nums[1], nums[2]) // Y/M/D
            } else {
                (nums[2], nums[0], nums[1]) // M/D/Y
            }
        }
        Some(m) => {
            let (y, d) = if !is_day_num(nums[0]) {
                (nums[0], nums[1])
            } else {
                (nums[1], nums[0])
            };
            (y, m + 1, d)
        }
    };
    let year = match year {
        0..=49 => year + 2000,
        50..=99 => year + 1900,
        _ => year,
    };
    // Every year past ±275,760 is outside the time value range anyway. Beyond
    // a few million, `days_from_civil`'s `era * 146097` wraps in release
    // builds, and a 17-digit year came back as year 91.
    if !(1..=12).contains(&month) || !is_day_num(day) || year.unsigned_abs() > 1_000_000 {
        return f64::NAN;
    }
    let (mut h, mi, sec, ms) = time.unwrap_or((0, 0, 0, 0));
    // A 12-hour clock, as V8's `TimeComposer::Write` spells it: the hour must be
    // at most 12, 12 folds to 0, and `pm` then adds 12. So `12:30 am` is 00:30,
    // `12:30 pm` is 12:30, `0:30 am` is 00:30 and `13:30 pm` is not a time.
    if let Some(is_pm) = pm {
        if h > 12 {
            return f64::NAN;
        }
        if h == 12 {
            h = 0;
        }
        if is_pm {
            h += 12;
        }
    }
    if h > 24 || mi > 59 || sec > 59 || (h == 24 && (mi != 0 || sec != 0 || ms != 0)) {
        return f64::NAN;
    }
    ms_from_utc(year, month - 1, day, h, mi, sec, ms) - offset_min.unwrap_or(0) as f64 * 60_000.0
}

/// Read a run of ASCII digits at `i` (at least one), advancing `i`.
fn read_uint(b: &[u8], i: &mut usize) -> Option<i64> {
    let start = *i;
    let mut v: i64 = 0;
    while *i < b.len() && b[*i].is_ascii_digit() {
        v = v.checked_mul(10)?.checked_add((b[*i] - b'0') as i64)?;
        *i += 1;
    }
    if *i == start {
        None
    } else {
        Some(v)
    }
}

/// Powers of five and of ten up to the largest that fits a u128.
const POW5_U128: [u128; 56] = pow_table(5);
const POW10_U128: [u128; 39] = pow_table(10);

const fn pow_table<const N: usize>(base: u128) -> [u128; N] {
    let mut table = [1u128; N];
    let mut i = 1;
    while i < N {
        table[i] = table[i - 1] * base;
        i += 1;
    }
    table
}

/// A positive finite `a` as `m × 2^e` with `m` odd.
fn odd_binary(a: f64) -> (u64, i32) {
    let bits = a.to_bits();
    let biased = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (m, e) = if biased == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1u64 << 52), biased - 1075)
    };
    let tz = m.trailing_zeros();
    (m >> tz, e + tz as i32)
}

/// `m × 2^e × 10^k`, exactly, as its floor and whether what the floor drops
/// is at least one half; None when the operands do not fit a u128. With
/// 10^k = 5^k × 2^k only the power of five is ever multiplied in, so any
/// value of moderate magnitude fits at twenty-odd digits.
fn scale_pow10(m: u64, e: i32, k: i32) -> Option<(u128, bool)> {
    let m = m as u128;
    let s = e + k;
    if k >= 0 {
        // a × 10^k = (m × 5^k) × 2^s.
        let num = m.checked_mul(*POW5_U128.get(k as usize)?)?;
        if s >= 0 {
            return (s < num.leading_zeros() as i32).then(|| (num << s, false));
        }
        let sh = s.unsigned_abs();
        if sh > 128 {
            return Some((0, false));
        }
        if sh == 128 {
            return Some((0, num >> 127 != 0));
        }
        let rest = num & ((1u128 << sh) - 1);
        Some((num >> sh, rest >= 1u128 << (sh - 1)))
    } else {
        // a × 10^k = m × 2^s / 5^-k.
        let five = *POW5_U128.get(k.unsigned_abs() as usize)?;
        let (num, den) = if s >= 0 {
            if s >= m.leading_zeros() as i32 {
                return None;
            }
            (m << s, five)
        } else {
            let sh = s.unsigned_abs();
            if sh >= five.leading_zeros() {
                return None;
            }
            (m, five << sh)
        };
        let rest = num % den;
        Some((num / den, rest >= den - rest))
    }
}

/// `scale_pow10` for operands of any size: by 10^k to 128 bits, None where
/// what those leave out could matter.
fn scale_pow10_wide(m: u64, e: i32, k: i32) -> Option<(u128, bool)> {
    let power = zipp_numparse::power_of_five(k)?;
    let up = m.leading_zeros();
    let m = m << up;
    // The product is a × 10^k × 2^t: 192 bits, the last word of them `last`.
    let low = u128::from(m) * u128::from(power as u64);
    let high = u128::from(m) * (power >> 64) + (low >> 64);
    let last = low as u64;
    let t = 127 - ((k * 217_706) >> 16) - e + up as i32;
    if !(66..=191).contains(&t) {
        return None;
    }
    // The power is within one of the true one, so the product within `m`.
    let least = high - u128::from(last < m);
    let most = high + u128::from(last.checked_add(m).is_none());
    let halves = least >> (t - 65);
    (halves == most >> (t - 65)).then_some((halves >> 1, halves & 1 != 0))
}

/// A positive finite `a` rounded to `sig` (1..=101) significant digits,
/// halves away from zero as toExponential and toPrecision round: the digits
/// and the decimal exponent of the first. Exact integer arithmetic answers
/// whenever it fits; otherwise Rust's precision formatting, which is exact
/// too but settles a tie to even, so a possible tie takes the guard-digit
/// rounding instead.
pub(crate) fn sig_digits_half_up(a: f64, sig: usize) -> (NumText, i32) {
    let (m, e) = odd_binary(a);
    let mut out = NumText::new();
    if sig <= 38 {
        // The exponent by the power of two below `a`: right, or one less.
        let mut x = ((e + 63 - m.leading_zeros() as i32) * 315_653) >> 20;
        for _ in 0..3 {
            let k = sig as i32 - 1 - x;
            let Some((floor, up)) = scale_pow10(m, e, k).or_else(|| scale_pow10_wide(m, e, k)) else {
                break;
            };
            // The estimate of the exponent can be one off either way.
            if floor >= POW10_U128[sig] {
                x += 1;
                continue;
            }
            if floor < POW10_U128[sig - 1] {
                x -= 1;
                continue;
            }
            let mut n = floor + up as u128;
            if n == POW10_U128[sig] {
                n = POW10_U128[sig - 1];
                x += 1;
            }
            out.push_uint(n, 0);
            return (out, x);
        }
    }
    let digits_of = |out: &mut NumText, mantissa: &str| {
        mantissa.bytes().filter(|&c| c != b'.').for_each(|c| out.push(c));
    };
    let text = format!("{:.*e}", sig - 1, a);
    let epos = text.find('e').unwrap();
    let x: i32 = text[epos + 1..].parse().unwrap_or(0);
    // A tie ends the exact expansion (whose last digit sits at 10^e) with a
    // 5 in the first dropped place, 10^(X - sig) for the exponent X before
    // rounding: Rust's, or one less if the rounding carried.
    if e == x - sig as i32 || e == x - 1 - sig as i32 {
        let (mant, x) = round_exp_half_away(a, sig - 1);
        digits_of(&mut out, &mant);
        return (out, x);
    }
    digits_of(&mut out, &text[..epos]);
    (out, x)
}

/// Round a POSITIVE finite `a` to `d` fractional mantissa digits in exponential
/// form, rounding half-AWAY-from-zero, returning ("D.FFFF", exponent). Works on
/// the exact decimal digits (formatted at high precision, so the (d+1)th digit is
/// exact) to avoid the f64 round-trip drift a `*10^d` reconstruction would cause.
pub(crate) fn round_exp_half_away(a: f64, d: usize) -> (String, i32) {
    // High-precision digits — exact for the first d+1 fractional places.
    let guard = d + 25;
    let raw = format!("{a:.guard$e}");
    let epos = raw.find('e').unwrap();
    let mantissa = &raw[..epos]; // "D.FFFF…"
    let mut exp: i32 = raw[epos + 1..].parse().unwrap_or(0);
    // Digit string without the '.': 1 leading (integer) digit + `guard` fractional.
    let mut ds: Vec<u8> = mantissa
        .bytes()
        .filter(|&b| b != b'.')
        .map(|b| b - b'0')
        .collect();
    // For a positive value, nearest-rounding (half-away) rounds the kept prefix up
    // iff the first dropped digit is >= 5 (the >= folds the exact-tie case to up).
    let keep = 1 + d;
    let round_up = ds.get(keep).is_some_and(|&dig| dig >= 5);
    ds.truncate(keep);
    if round_up {
        let mut i = ds.len();
        loop {
            if i == 0 {
                ds.insert(0, 1); // carry past the leading digit: 9.. -> 10..
                break;
            }
            i -= 1;
            if ds[i] == 9 {
                ds[i] = 0;
            } else {
                ds[i] += 1;
                break;
            }
        }
    }
    // A carry that grew the integer part to two digits (e.g. 9.99 -> 10.0)
    // renormalises: drop the extra trailing digit and bump the exponent.
    if ds.len() > 1 + d {
        ds.truncate(1 + d);
        exp += 1;
    }
    let int_digit = (b'0' + ds[0]) as char;
    let mant = if d == 0 {
        int_digit.to_string()
    } else {
        let frac: String = ds[1..].iter().map(|&x| (b'0' + x) as char).collect();
        format!("{int_digit}.{frac}")
    };
    (mant, exp)
}

/// `Number.prototype.toFixed(f)`. JS rounds half AWAY from zero — `(0.5).toFixed(0)`
/// is "1", `(2.5).toFixed(0)` is "3" — whereas Rust's `{:.*}` formatter rounds
/// half-to-even. We round the EXACT value of the f64 (not `x*10^f`, whose
/// product error would mis-round e.g. `0.15` whose true value is `0.14999…`):
/// in integer arithmetic when it fits, else with Rust's formatter when no tie
/// is possible, else from guard digits. Huge magnitudes (≥1e21) defer to the
/// default rendering (JS switches to exponential there too).
pub(crate) fn to_fixed(n: f64, f: usize) -> NumText {
    let mut out = NumText::new();
    if n.is_finite() && n.abs() < 1e21 && n != 0.0 {
        let neg = n < 0.0;
        let a = n.abs();
        let (m, e) = odd_binary(a);
        if neg {
            out.push(b'-');
        }
        if let Some((floor, up)) = scale_pow10(m, e, f as i32).or_else(|| scale_pow10_wide(m, e, f as i32)) {
            // At least one digit before the point.
            out.push_uint(floor + up as u128, f + 1);
            if f > 0 {
                out.point(out.len() - f);
            }
            return out;
        }
        // The exact expansion ends at 10^e with a 5: a tie only there.
        if e != -(f as i32 + 1) {
            use std::fmt::Write;
            let _ = write!(out, "{a:.f$}");
            return out;
        }
        out = NumText::new();
    }
    out.push_str(&to_fixed_guarded(n, f));
    out
}

/// `to_fixed` from guard digits: exact for every value it is given.
fn to_fixed_guarded(n: f64, f: usize) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if n.abs() >= 1e21 {
        // JS switches to exponential here — use the ECMAScript Number→String
        // (`fmt_f64`), NOT Rust's `{}` which prints the full decimal: e.g.
        // `(1e21).toFixed(2)` is "1e+21", not "1000000000000000000000".
        return fmt_f64(n);
    }
    // Step 10 is `If x < 0`, not "if the sign bit is set" — so `-0` carries no
    // sign (`(-0).toFixed(2)` is "0.00") while `-0.0001` still does ("-0.00").
    let neg = n < 0.0;
    // Exact decimal of |n| with 30 guard digits past `f`; the digit at index `f`
    // (first dropped) decides the rounding, and the formatter computes it exactly.
    let s = format!("{:.*}", f + 30, n.abs());
    let dot = s.find('.').unwrap();
    let int_part = &s[..dot];
    let frac = s[dot + 1..].as_bytes();
    let round_up = frac[f] >= b'5';
    // Digits we keep (integer + first `f` fractional), as a mutable byte buffer.
    let mut digits: Vec<u8> = int_part.bytes().chain(frac[..f].iter().copied()).collect();
    if round_up {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, b'1'); // carried past the most-significant digit
                break;
            }
            i -= 1;
            if digits[i] == b'9' {
                digits[i] = b'0';
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    // Place the decimal point `f` digits from the right.
    let mut out = String::from_utf8(digits).unwrap();
    if f > 0 {
        let point = out.len() - f;
        out.insert(point, '.');
    }
    if neg {
        out.insert(0, '-');
    }
    out
}

/// `Number.prototype.toString(radix)` for `radix` in 2..=36 other than 10.
///
/// The algorithm is implementation-defined, so this follows V8's
/// `DoubleToRadixCString` digit for digit, which keeps the output identical
/// to node's. The integer part is produced by repeated floating-point
/// division, never a `u64` cast: the cast saturated at 2^64, so
/// `(1e21).toString(16)` printed `ffffffffffffffff`. Digits below the value's
/// precision print as `0`. The fraction is produced by repeated
/// multiplication and stops once the remainder is within half a ULP (`delta`)
/// of the input, rounding the last digit, so `(0.5).toString(2)` is `0.1` and
/// `Math.random().toString(36)` has digits after the point. The sign is kept
/// for every negative value, including those in (-1, 0).
pub(crate) fn num_to_radix(n: f64, radix: u32) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if n == 0.0 {
        return "0".into();
    }
    let radix_f = radix as f64;
    let negative = n < 0.0;
    let value = n.abs();
    // Whole values below 2^53 (the common `i.toString(16)`) skip the
    // fraction machinery; their digits come from `radix_int_digits` below.
    if value.fract() == 0.0 && value < 9_007_199_254_740_992.0 {
        let mut out = String::with_capacity(56);
        if negative {
            out.push('-');
        }
        radix_int_digits(&mut out, value, radix);
        return out;
    }
    let mut integer = value.floor();
    let mut fraction = value - integer;
    // Fraction digits are only meaningful down to the input's own precision.
    // `next_up` of the largest finite double is Infinity, which leaves no
    // fraction to print, as it should.
    let mut delta = (0.5 * (value.next_up() - value)).max(0.0f64.next_up());
    // At most 1074 + 52 digits (radix 2, the smallest subnormal), which the
    // bound only restates: V8's buffer holds 1100.
    let mut frac: Vec<u8> = Vec::new();
    if fraction >= delta {
        while frac.len() < 1100 {
            fraction *= radix_f;
            delta *= radix_f;
            let digit = fraction as usize;
            frac.push(digit as u8);
            fraction -= digit as f64;
            // Round half to even on the last digit.
            if fraction > 0.5 || (fraction == 0.5 && (digit & 1) == 1) {
                if fraction + delta > 1.0 {
                    // Carry into the digits already written, and possibly into
                    // the integer part.
                    loop {
                        match frac.pop() {
                            None => {
                                integer += 1.0;
                                break;
                            }
                            Some(d) if (d as u32) + 1 < radix => {
                                frac.push(d + 1);
                                break;
                            }
                            Some(_) => {}
                        }
                    }
                    break;
                }
            }
            if fraction < delta {
                break;
            }
        }
    }
    let mut out = String::with_capacity(frac.len() + 56);
    if negative {
        out.push('-');
    }
    radix_int_digits(&mut out, integer, radix);
    if !frac.is_empty() {
        out.push('.');
        out.extend(frac.iter().map(|&d| RADIX_DIGITS[d as usize] as char));
    }
    out
}

const RADIX_DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// Append the digits of the whole, non-negative `integer` in `radix`, as V8's
/// `DoubleToRadixCString` computes them: exactly below 2^53, and above it by
/// repeated floating-point division, where a digit below the double's
/// precision (`integer / radix` still at least 2^53, V8's
/// `Double(integer / radix).Exponent() > 0`) prints as 0.
fn radix_int_digits(out: &mut String, integer: f64, radix: u32) {
    if integer < 9_007_199_254_740_992.0 {
        // Exact below 2^53, where both computations agree digit for digit.
        let (mut int, r) = (integer as u64, radix as u64);
        let mut buf = [0u8; 64];
        let mut at = buf.len();
        loop {
            at -= 1;
            buf[at] = RADIX_DIGITS[(int % r) as usize];
            int /= r;
            if int == 0 {
                break;
            }
        }
        out.push_str(std::str::from_utf8(&buf[at..]).unwrap_or_default());
        return;
    }
    // At most 1024 digits (radix 2, near f64::MAX), written right to left.
    let radix_f = radix as f64;
    let mut integer = integer;
    let mut buf = [0u8; 1100];
    let mut at = buf.len();
    while integer / radix_f >= 9_007_199_254_740_992.0 && at > 1 {
        integer /= radix_f;
        at -= 1;
        buf[at] = b'0';
    }
    while at > 0 {
        let remainder = integer % radix_f;
        at -= 1;
        buf[at] = RADIX_DIGITS[remainder as usize];
        integer = (integer - remainder) / radix_f;
        if integer <= 0.0 {
            break;
        }
    }
    out.push_str(std::str::from_utf8(&buf[at..]).unwrap_or_default());
}

/// Normalize a Map key / Set element: `-0` becomes `+0` (SameValueZero treats
/// them equal, and iteration must yield `+0`). Everything else is unchanged.
pub(crate) fn normalize_zero(v: Value) -> Value {
    if v.is_double() && v.as_f64() == 0.0 {
        Value::num(0.0)
    } else {
        v
    }
}

/// JS `%` on two Numbers (Number::remainder): the truncating remainder, with
/// the dividend's sign and -0 kept. Two integral operands under 2^53 take the
/// exact integer remainder: `f64 % f64` is a call to a software `fmod`, and
/// `(x >>> 0) % n` (an index past 2^31, a hash) is a double on both sides.
/// The rest (a fraction, a zero divisor, NaN, an infinity) is the IEEE fmod,
/// by [`fma_rem`] where the machine has the instruction.
#[inline]
pub(crate) fn js_rem(x: f64, y: f64) -> f64 {
    const EXACT: f64 = 9_007_199_254_740_992.0;
    if y != 0.0 && x.abs() < EXACT && y.abs() < EXACT && x == x.trunc() && y == y.trunc() {
        let r = (x as i64) % (y as i64);
        if r != 0 {
            r as f64
        } else if x.is_sign_negative() {
            -0.0
        } else {
            0.0
        }
    } else {
        #[cfg(target_arch = "aarch64")]
        return fma_rem(x, y);
        #[cfg(all(target_arch = "x86_64", not(feature = "safe-sandbox")))]
        if std::arch::is_x86_feature_detected!("fma") {
            // SAFETY: the machine has it.
            return unsafe { fma_rem_x86(x, y) };
        }
        #[cfg(not(target_arch = "aarch64"))]
        return x % y;
    }
}

/// `x % y` by one division and one fused multiply-add, exact while the
/// quotient is under 2^53. Rounded to a double and truncated it is the true
/// one or, having rounded up to an integer, one more; either way
/// `|x| - q * |y|` is a multiple of `y`'s last place no larger than `y`, so
/// a double, and one more `y` makes up for the second case.
#[cfg(any(target_arch = "aarch64", all(target_arch = "x86_64", not(feature = "safe-sandbox"))))]
#[inline(always)]
fn fma_rem(x: f64, y: f64) -> f64 {
    let (a, b) = (x.abs(), y.abs());
    if a < b {
        return x;
    }
    let q = a / b;
    // Not so: a zero divisor, an infinity, NaN.
    if q < 9_007_199_254_740_992.0 {
        let r = (-q.trunc()).mul_add(b, a);
        return (if r < 0.0 { r + b } else { r }).copysign(x);
    }
    x % y
}

#[cfg(all(target_arch = "x86_64", not(feature = "safe-sandbox")))]
#[target_feature(enable = "fma,sse4.1")]
fn fma_rem_x86(x: f64, y: f64) -> f64 {
    fma_rem(x, y)
}

/// [`js_rem`] of two Int-tagged operands: the i32 remainder when it is one,
/// else the double (a zero divisor's NaN, a negative dividend's -0).
#[inline]
pub(crate) fn js_rem_int(x: i32, y: i32) -> Value {
    match x.checked_rem(y) {
        Some(r) if r != 0 || x >= 0 => Value::int(r),
        _ => Value::num(js_rem(x as f64, y as f64)),
    }
}

/// JS `ToInt32`: truncate toward zero, take modulo 2^32, interpret as signed.
/// NaN/±Infinity → 0. Used by the bitwise operators.
pub(crate) fn to_int32(n: f64) -> i32 {
    to_uint32(n) as i32
}

/// JS `ToUint32`: truncate toward zero, take modulo 2^32 as an unsigned value.
pub(crate) fn to_uint32(n: f64) -> u32 {
    if !n.is_finite() || n == 0.0 {
        return 0;
    }
    // rem_euclid keeps the result in [0, 2^32); `as u32` then wraps exactly.
    let m = n.trunc().rem_euclid(4_294_967_296.0);
    m as u32
}

pub(crate) fn fmt_f64(n: f64) -> String {
    // Room for the longest text (25 bytes), so no number grows it.
    let mut out = String::with_capacity(25);
    fmt_f64_into(&mut out, n);
    out
}

/// The shortest round-trip significant digits of a positive finite `abs`, and
/// the decimal exponent of the first one (the `{:e}` convention: `"6.25e-1"`
/// is `("625", -1)`), chosen as ECMAScript Number::toString step 5 chooses.
///
/// Rust's `{:e}` supplies the digits. When two equally short strings are
/// equally close to the value it keeps the upper one, where the spec keeps the
/// even one: 600479950316068.25 printed …068.3 for node's …068.2.
///
/// Everything stays on the stack: `{:e}` wrote into a fresh `String`, growing
/// it piece by piece, and the digits were collected into another, three
/// allocations of the 250 ns a random double took to print.
pub(crate) fn shortest_digits(abs: f64) -> (Digits, i32) {
    use std::fmt::Write;
    // "1.2345e2", "1e21", "5e-1": at most 17 digits, a point and "e-324".
    let mut sci = Digits::new::<32>();
    let _ = write!(sci, "{abs:e}");
    let text = sci.bytes();
    let at_e = text.iter().position(|&c| c == b'e').unwrap_or(text.len());
    let mut digits = Digits::new::<17>();
    for &c in &text[..at_e] {
        if c != b'.' {
            digits.push_byte(c);
        }
    }
    let (minus, exp) = match text.get(at_e + 1..) {
        Some([b'-', rest @ ..]) => (true, rest),
        Some(rest) => (false, rest),
        None => (false, &[][..]),
    };
    let e = exp.iter().fold(0i32, |e, &c| e * 10 + i32::from(c - b'0'));
    let e = if minus { -e } else { e };
    match shortest_tie_neighbour(abs, &digits, e) {
        Some(even) => (even, e),
        None => (digits, e),
    }
}

/// The longest text a method of Number makes, on the stack: a sign, the
/// twenty-one digits before the point and the hundred after it. Only ASCII is
/// written. A write past the end is dropped, never a panic; no caller comes
/// near it.
pub(crate) struct NumText {
    buf: [u8; 128],
    len: usize,
}

impl NumText {
    pub(crate) fn new() -> NumText {
        NumText { buf: [0; 128], len: 0 }
    }

    pub(crate) fn push(&mut self, c: u8) {
        if self.len < self.buf.len() && c.is_ascii() {
            self.buf[self.len] = c;
            self.len += 1;
        }
    }

    pub(crate) fn push_str(&mut self, s: &str) {
        if let Some(to) = self.buf.get_mut(self.len..self.len + s.len()) {
            if s.is_ascii() {
                to.copy_from_slice(s.as_bytes());
                self.len += s.len();
            }
        }
    }

    pub(crate) fn zeros(&mut self, n: usize) {
        if let Some(to) = self.buf.get_mut(self.len..self.len + n) {
            to.fill(b'0');
            self.len += n;
        }
    }

    /// `v` in decimal, with zeros before it up to `width` digits.
    fn push_uint(&mut self, v: u128, width: usize) {
        const CHUNK: u128 = 10_000_000_000_000_000_000;
        let mut digits = [b'0'; 40];
        let (mut at, mut rest) = (digits.len(), v);
        while rest != 0 {
            let (above, mut part) = if rest < CHUNK { (0, rest as u64) } else { (rest / CHUNK, (rest % CHUNK) as u64) };
            let end = at;
            while part >= 100 {
                at -= 2;
                let two = (part % 100) as u8;
                part /= 100;
                digits[at] += two / 10;
                digits[at + 1] += two % 10;
            }
            while part != 0 {
                at -= 1;
                digits[at] += (part % 10) as u8;
                part /= 10;
            }
            rest = above;
            if rest != 0 {
                at = end - 19;
            }
        }
        let n = digits.len() - at;
        self.zeros(width.saturating_sub(n));
        if let Some(to) = self.buf.get_mut(self.len..self.len + n) {
            to.copy_from_slice(&digits[at..]);
            self.len += n;
        }
    }

    /// Puts a point before the byte at `at`.
    pub(crate) fn point(&mut self, at: usize) {
        if at <= self.len && self.len < self.buf.len() {
            self.buf.copy_within(at..self.len, at + 1);
            self.buf[at] = b'.';
            self.len += 1;
        }
    }

    /// The exponent, as JavaScript writes one.
    pub(crate) fn exponent(&mut self, e: i32) {
        self.push(b'e');
        self.push(if e < 0 { b'-' } else { b'+' });
        self.push_uint(u128::from(e.unsigned_abs()), 1);
    }
}

impl std::fmt::Write for NumText {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.push_str(s);
        Ok(())
    }
}

impl std::ops::Deref for NumText {
    type Target = str;
    fn deref(&self) -> &str {
        ascii_text(&self.buf[..self.len])
    }
}

/// A number's text on the stack: the digits [`shortest_digits`] returns (at
/// most 17) or a whole formatted number (at most 25 bytes, as in
/// `-1.2345678901234567e-308` or `-0.0000012345678901234567`). Only ASCII is
/// ever written. A write past the capacity is dropped, never a panic; no caller
/// comes near it.
#[derive(Clone, Copy)]
pub(crate) struct Digits {
    buf: [u8; 32],
    len: u8,
    cap: u8,
}

impl Digits {
    pub(crate) fn new<const CAP: usize>() -> Digits {
        Digits { buf: [0; 32], len: 0, cap: CAP.min(32) as u8 }
    }

    fn bytes(&self) -> &[u8] {
        &self.buf[..self.len as usize]
    }

    fn push_byte(&mut self, c: u8) {
        if self.len < self.cap && c.is_ascii() {
            self.buf[self.len as usize] = c;
            self.len += 1;
        }
    }

    fn push_str(&mut self, s: &str) {
        let (at, end) = (self.len as usize, self.len as usize + s.len());
        if end <= self.cap as usize && s.is_ascii() {
            self.buf[at..end].copy_from_slice(s.as_bytes());
            self.len = end as u8;
        }
    }
}

impl std::fmt::Write for Digits {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.push_str(s);
        Ok(())
    }
}

impl std::ops::Deref for Digits {
    type Target = str;
    fn deref(&self) -> &str {
        ascii_text(self.bytes())
    }
}

/// Bytes every writer above keeps ASCII, as text: unchecked where the
/// profile allows it, since validating them cost as much as composing them.
#[inline]
fn ascii_text(bytes: &[u8]) -> &str {
    debug_assert!(bytes.is_ascii());
    #[cfg(not(feature = "safe-sandbox"))]
    {
        // SAFETY: ASCII is valid UTF-8; `Digits` and the general path's
        // buffer only ever hold ASCII bytes.
        unsafe { std::str::from_utf8_unchecked(bytes) }
    }
    #[cfg(feature = "safe-sandbox")]
    {
        std::str::from_utf8(bytes).unwrap_or_default()
    }
}

/// When the odd shortest digits `digits` (first digit at 10^e) are one of two
/// equally close candidates for `abs`, the other, even one.
///
/// With the last digit at 10^p, the midpoint toward a neighbour is
/// `N × 10^(p-1)`, `N = 10·d ± 5`, which is odd. Writing `abs = m × 2^q` with
/// `m` odd, equality needs the powers of two to agree, `q == p - 1`, and then
/// `m × 5^(1-p) == N` in integers, so the test costs a few integer operations
/// on the odd half of all non-integral conversions. `p - 1 < 0` always: a
/// midpoint `5 × 10^(p-1)` from both candidates fits within half an ulp of
/// `abs` only below the units digit.
fn shortest_tie_neighbour(abs: f64, digits: &str, e: i32) -> Option<Digits> {
    let last = *digits.as_bytes().last()?;
    if (last - b'0') % 2 == 0 {
        return None;
    }
    let k = digits.len() as i32;
    let s = e - k; // p - 1, with p = e - k + 1 the last digit's exponent
    let bits = abs.to_bits();
    let biased = ((bits >> 52) & 0x7FF) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    let (mut m, mut q) = if biased == 0 {
        (frac, -1074)
    } else {
        (frac | (1u64 << 52), biased - 1075)
    };
    if m == 0 {
        return None;
    }
    let tz = m.trailing_zeros();
    m >>= tz;
    q += tz as i32;
    // N < 2^60, so 5^(-s) must be too: -s ≤ 25.
    if q != s || s >= 0 || s < -25 {
        return None;
    }
    let lhs = (m as u128).checked_mul(5u128.checked_pow((-s) as u32)?)?;
    let d: u64 = digits.parse().ok()?;
    let ten_d = d as u128 * 10;
    let neighbour = if lhs + 5 == ten_d {
        d - 1
    } else if lhs == ten_d + 5 {
        d + 1
    } else {
        return None;
    };
    // Equally short (no borrow out of, or carry into, a digit), and it must
    // still read back as `abs`.
    let text = neighbour.to_string();
    if text.len() != digits.len() {
        return None;
    }
    let back = crate::num_parse::parse_f64(&format!("{text}e{}", s + 1))?;
    if back != abs {
        return None;
    }
    let mut even = Digits::new::<17>();
    even.push_str(&text);
    Some(even)
}

/// Print `abs` when it is `n / 2^d` for an odd `n` and `1 <= d <= 7`: a half,
/// a quarter, down to a 128th. Returns false, writing nothing, for anything
/// else.
///
/// Such a value is its own shortest decimal. `n * 5^d / 10^d` is the value
/// exactly, in `d` fraction digits of which the last is a 5. A decimal with
/// fewer digits is at least `10^-d` away, and with `n * 5^d < 2^52` that is
/// more than half the spacing of doubles at `abs`, so no shorter decimal
/// reads back as it; the exact one does, and is closest. It lies between
/// 1/128 and 2^52, inside the range Number::toString prints without an
/// exponent.
///
/// The general path reaches the same digits by running the shortest-digits
/// search through the formatting machinery into one `String`, collecting the
/// digits into another and probing the neighbours for a tie: 83 ns for every
/// `x.5` a document holds, where this is a multiply and a digit loop.
fn fmt_binary_fraction_into(out: &mut String, neg: bool, abs: f64) -> bool {
    const POW5: [u64; 8] = [1, 5, 25, 125, 625, 3125, 15_625, 78_125];
    const POW10: [u64; 8] = [1, 10, 100, 1_000, 10_000, 100_000, 1_000_000, 10_000_000];
    // Scaling by a power of two is exact, so this is an integer exactly when
    // `abs` has at most seven fraction bits.
    let scaled = abs * 128.0;
    if !(scaled < 4_503_599_627_370_496.0) || scaled.fract() != 0.0 {
        return false;
    }
    let scaled = scaled as u64;
    let spare = scaled.trailing_zeros();
    if spare >= 7 {
        // An integer (or zero): the caller's integer branch prints those.
        return false;
    }
    let d = (7 - spare) as usize;
    let n = scaled >> spare;
    if n > ((1u64 << 52) - 1) / POW5[d] {
        return false;
    }
    let m = n * POW5[d];
    let (whole, mut frac) = (m / POW10[d], m % POW10[d]);
    // At most 16 digits of whole part, a point and seven of fraction.
    let mut buf = [0u8; 25];
    let mut p = buf.len();
    for _ in 0..d {
        p -= 1;
        buf[p] = b'0' + (frac % 10) as u8;
        frac /= 10;
    }
    p -= 1;
    buf[p] = b'.';
    let mut whole = whole;
    loop {
        p -= 1;
        buf[p] = b'0' + (whole % 10) as u8;
        whole /= 10;
        if whole == 0 {
            break;
        }
    }
    if neg {
        p -= 1;
        buf[p] = b'-';
    }
    out.push_str(std::str::from_utf8(&buf[p..]).unwrap());
    true
}

/// `fmt_f64` appending into an existing buffer — the JSON.stringify fast path,
/// which otherwise paid a fresh `String` per serialized number. The allocating
/// wrapper above stays for every other caller.
pub(crate) fn fmt_f64_into(out: &mut String, n: f64) {
    if n.is_nan() {
        out.push_str("NaN");
        return;
    }
    if n.is_infinite() {
        out.push_str(if n > 0.0 { "Infinity" } else { "-Infinity" });
        return;
    }
    if n == 0.0 {
        out.push('0');
        return;
    }
    let neg = n < 0.0;
    let abs = n.abs();
    // Integer-valued doubles below the 1e21 exponential cutoff print without a
    // decimal point. Rust's `{}` is shortest-round-trip (matches JS Number→String,
    // e.g. 4660046610375530000 not …496) — NOT `n as i64`, which prints excess
    // digits the f64 can't distinguish and overflows for whole doubles > i64::MAX.
    if abs.fract() == 0.0 && abs < 1e21 {
        // Below 2^53 every integer is exactly representable and no two share an
        // f64, so the shortest round-trip form IS the exact decimal expansion —
        // integer formatting produces the identical string, and does it without
        // running the float shortest-round-trip search. Measured: an integral
        // double above i32 went 132ns -> 71ns per conversion.
        //
        // At or above 2^53 the f64 formatter is REQUIRED, not merely preferred:
        // integers there have gaps, so `as u64` would print excess digits the
        // f64 cannot distinguish (e.g. 4660046610375529984 where JS must say
        // 4660046610375530000).
        if neg {
            out.push('-');
        }
        if abs < 9_007_199_254_740_992.0 {
            // Digits written backward into a stack buffer (2^53-1 has 16),
            // then appended in one push — no intermediate String.
            let mut i = abs as u64;
            let mut buf = [0u8; 16];
            let mut p = buf.len();
            loop {
                p -= 1;
                buf[p] = b'0' + (i % 10) as u8;
                i /= 10;
                if i == 0 {
                    break;
                }
            }
            out.push_str(std::str::from_utf8(&buf[p..]).unwrap());
            return;
        }
        use std::fmt::Write;
        let _ = write!(out, "{abs}");
        return;
    }
    if fmt_binary_fraction_into(out, neg, abs) {
        return;
    }
    if fmt_short_decimal_into(out, neg, abs) {
        return;
    }
    fmt_f64_general_into(out, neg, abs);
}

/// Print a non-integral `abs` in `[1e-4, 1e15)` whose shortest decimal is
/// short — a price, a ratio, `0.1` — without the formatting machinery.
/// Returns false, writing nothing, for anything else.
///
/// At `d` fraction digits, `N / 10^d` is a candidate for each integer `N`
/// near `m = abs × 10^d`. With `N < 2^53` and `10^d` both exact,
/// `N as f64 / 10^d` is the correctly rounded quotient — exactly what
/// reading the decimal back gives — so `N` round-trips iff that equals
/// `abs`. While `m < 2^51`, `10^d` times an ulp of `abs` is under a half, so
/// at most one `N` round-trips, within a quarter of the exact product and so
/// among the four integers around `m` (itself within half an ulp of that
/// product). So one try at the largest such `d` decides it: the shortest
/// round-tripping decimal, scaled to `d` digits, is a round-tripping
/// candidate there, hence THE candidate, and its trailing zeros come off to
/// give the shortest digits Number::toString prints. No candidate means the
/// shortest needs more digits (sixteen or so significant ones), which the
/// general path handles.
///
/// The general path ran the shortest-digits search through `{:e}` into a
/// fresh `String`, split it, collected the digits into another and probed
/// for a tie: most of the number formatting in JSON.stringify of prices.
fn fmt_short_decimal_into(out: &mut String, neg: bool, abs: f64) -> bool {
    const POW10: [f64; 16] = [
        1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
    ];
    const LIMIT: f64 = 2_251_799_813_685_248.0; // 2^51
    if !(1e-4..1e15).contains(&abs) {
        return false;
    }
    let mut d = 15usize;
    while d > 0 && !(abs * POW10[d] < LIMIT) {
        d -= 1;
    }
    if d == 0 {
        return false;
    }
    let p = POW10[d];
    let m = abs * p;
    // Nearly always the nearest integer; the other three only when not.
    let near = m.round() as u64;
    let base = (m.floor() as u64).saturating_sub(1);
    let Some(mut n) = std::iter::once(near)
        .chain((base..base + 4).filter(|&n| n != near))
        .find(|&n| n as f64 / p == abs)
    else {
        return false;
    };
    while n % 10 == 0 && d > 0 {
        n /= 10;
        d -= 1;
    }
    if d == 0 {
        // Integral after all: the caller's integer branch prints those.
        return false;
    }
    // Digits backward: `d` fraction digits (leading zeros included), the
    // point, the whole part, the sign. `n < 2^51` has at most 16 digits, and
    // below 1 the whole part is the one `0`: at most 19 bytes.
    let mut buf = [0u8; 24];
    let mut at = buf.len();
    let scale = 10u64.pow(d as u32);
    let mut frac = n % scale;
    for _ in 0..d {
        at -= 1;
        buf[at] = b'0' + (frac % 10) as u8;
        frac /= 10;
    }
    at -= 1;
    buf[at] = b'.';
    let mut w = n / scale;
    loop {
        at -= 1;
        buf[at] = b'0' + (w % 10) as u8;
        w /= 10;
        if w == 0 {
            break;
        }
    }
    if neg {
        at -= 1;
        buf[at] = b'-';
    }
    out.push_str(std::str::from_utf8(&buf[at..]).unwrap());
    true
}

/// The general case of [`fmt_f64_into`]: a finite, non-zero, non-integral
/// magnitude (or an integral one at or past 1e21).
fn fmt_f64_general_into(out: &mut String, neg: bool, abs: f64) {
    // General case: ECMAScript Number::toString (7.1.12.1). Extract the shortest
    // round-trip significant digits `s` (k of them) and the decimal point position
    // `n` such that the value is `s × 10^(n-k)`, via Rust's `{:e}` (also shortest
    // round-trip, ties settled as the spec says in `shortest_digits`), then format
    // with JS's exponential cutoffs (n > 21 or n ≤ -6).
    let (digits, e) = shortest_digits(abs);
    let s = digits.bytes();
    let k = s.len();
    let np = e + 1; // decimal-point position (value ≈ 0.s × 10^np)
    // Composed on the stack and appended once: piece by piece, `out` grew
    // two or three times for one number. The buffer starts as zeros, so the
    // padding zeros are only skipped over. The longest text is 25 bytes
    // (`-0.00000` and 17 digits).
    let mut buf = [b'0'; 32];
    let mut n = usize::from(neg);
    buf[0] = if neg { b'-' } else { b'0' };
    if (k as i32) <= np && np <= 21 {
        // Integer: all digits, then (np-k) trailing zeros.
        buf[n..n + k].copy_from_slice(s);
        n += np as usize;
    } else if 0 < np && np <= 21 {
        // Point inside the digits.
        let p = np as usize;
        buf[n..n + p].copy_from_slice(&s[..p]);
        buf[n + p] = b'.';
        buf[n + p + 1..n + k + 1].copy_from_slice(&s[p..]);
        n += k + 1;
    } else if -6 < np && np <= 0 {
        // Leading "0." then (-np) zeros then the digits.
        buf[n + 1] = b'.';
        n += 2 + (-np) as usize;
        buf[n..n + k].copy_from_slice(s);
        n += k;
    } else {
        // Exponential: first digit, optional ".rest", then e±(np-1).
        buf[n] = s[0];
        n += 1;
        if k > 1 {
            buf[n] = b'.';
            buf[n + 1..n + k].copy_from_slice(&s[1..]);
            n += k;
        }
        let e2 = np - 1;
        buf[n] = b'e';
        buf[n + 1] = if e2 >= 0 { b'+' } else { b'-' };
        n += 2;
        let e2 = e2.unsigned_abs();
        if e2 >= 100 {
            buf[n] = b'0' + (e2 / 100) as u8;
            n += 1;
        }
        if e2 >= 10 {
            buf[n] = b'0' + (e2 / 10 % 10) as u8;
            n += 1;
        }
        buf[n] = b'0' + (e2 % 10) as u8;
        n += 1;
    }
    out.push_str(ascii_text(&buf[..n]));
}

#[cfg(test)]
mod fmt_short_decimal_tests {
    use super::{fmt_f64_general_into, fmt_short_decimal_into};

    /// Whenever the short-decimal path prints, it prints what the general
    /// path does; and it takes the common short decimals.
    #[test]
    fn short_decimals_match_the_general_path() {
        let mut taken = 0usize;
        let mut check = |x: f64| {
            for v in [x, -x] {
                if v == 0.0 || !v.is_finite() || v.fract() == 0.0 {
                    continue;
                }
                let mut fast = String::new();
                if fmt_short_decimal_into(&mut fast, v < 0.0, v.abs()) {
                    let mut slow = String::new();
                    fmt_f64_general_into(&mut slow, v < 0.0, v.abs());
                    assert_eq!(fast, slow, "for {v:e}");
                    taken += 1;
                }
            }
        };
        for k in 1..300_000u64 {
            check(k as f64 / 100.0);
            check(k as f64 / 1000.0);
            check(k as f64 / 7.0);
            check(k as f64 * 0.1);
        }
        for x in [0.1 + 0.2, 1.0 / 3.0, std::f64::consts::PI, 1e-4, 0.0001234, 99999999999999.9, 123456789012.345] {
            check(x);
        }
        // Pseudo-random doubles across the range, and their short roundings.
        let mut s = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..300_000 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            let x = f64::from_bits((s >> 12) | 0x3F00_0000_0000_0000) * 2f64.powi((s % 60) as i32 - 20);
            check(x);
            check((x * 1e4).round() / 1e4);
            check((x * 1e2).round() / 1e2);
        }
        assert!(taken > 1_000_000, "the path took only {taken}");
        let mut out = String::new();
        assert!(fmt_short_decimal_into(&mut out, false, 42.17));
        assert_eq!(out, "42.17");
    }
}

#[cfg(test)]
mod fmt_general_stack_tests {
    use super::fmt_f64_general_into;

    /// The general path as it was written before it composed on the stack:
    /// `{:e}`'s digits through a `String`, the tie settled by the same probe.
    fn reference(neg: bool, abs: f64) -> String {
        let sci = format!("{abs:e}");
        let (mant, exp) = sci.split_once('e').unwrap();
        let e: i32 = exp.parse().unwrap();
        let mut digits: String = mant.chars().filter(|c| *c != '.').collect();
        if let Some(even) = super::shortest_tie_neighbour(abs, &digits, e) {
            digits = even.to_string();
        }
        let s = digits.as_str();
        let k = s.len() as i32;
        let np = e + 1;
        let mut out = String::new();
        if neg {
            out.push('-');
        }
        if k <= np && np <= 21 {
            out.push_str(s);
            out.extend(std::iter::repeat('0').take((np - k) as usize));
        } else if 0 < np && np <= 21 {
            out.push_str(&s[..np as usize]);
            out.push('.');
            out.push_str(&s[np as usize..]);
        } else if -6 < np && np <= 0 {
            out.push_str("0.");
            out.extend(std::iter::repeat('0').take((-np) as usize));
            out.push_str(s);
        } else {
            out.push_str(&s[..1]);
            if k > 1 {
                out.push('.');
                out.push_str(&s[1..]);
            }
            let e2 = np - 1;
            out.push('e');
            out.push(if e2 >= 0 { '+' } else { '-' });
            out.push_str(&e2.abs().to_string());
        }
        out
    }

    #[test]
    fn stack_composition_matches_the_string_composition() {
        let check = |abs: f64| {
            if !(abs.is_finite() && abs > 0.0) {
                return;
            }
            for neg in [false, true] {
                let mut got = String::new();
                fmt_f64_general_into(&mut got, neg, abs);
                assert_eq!(got, reference(neg, abs), "{abs:e}");
            }
        };
        // Every bit pattern class: random mantissas at every exponent.
        let mut s = 0x2545_F491_4F6C_DD1Du64;
        for _ in 0..400_000 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            check(f64::from_bits(s & 0x7FFF_FFFF_FFFF_FFFF));
        }
        // Each layout's edges: the 1e21 and 1e-6 cutoffs, integers with
        // trailing zeros, subnormals, the extremes, the spec's ties.
        for e in -325..=309 {
            let p = 10f64.powi(e);
            for m in [1.0, 1.5, 9.999_999_999_999_999, 1.234_567_890_123_456_7, 5.0, 7.25] {
                check(m * p);
                check(f64::from_bits((m * p).to_bits() + 1));
                check(f64::from_bits((m * p).to_bits().saturating_sub(1)));
            }
        }
        for abs in [5e-324, 2.2250738585072014e-308, f64::MAX, 1e21, 1e-7, 1e-6, 123e18, 600479950316068.25, 0.3] {
            check(abs);
        }
    }
}

#[cfg(test)]
mod fmt_f64_int_fast_path_tests {
    use super::fmt_f64;

    /// The integer fast path must be INDISTINGUISHABLE from the float formatter
    /// it replaces, including at the 2^53 boundary where it must hand back over.
    #[test]
    fn integer_fast_path_matches_float_formatter() {
        fn reference(n: f64) -> String {
            // What the code did before the fast path, for the integral branch.
            let neg = n < 0.0;
            let abs = n.abs();
            if neg {
                format!("-{abs}")
            } else {
                format!("{abs}")
            }
        }
        let mut vals: Vec<f64> = Vec::new();
        for i in 0..2000u64 {
            vals.push(i as f64);
        }
        for e in 0..53 {
            let b = (1u64 << e) as f64;
            for d in [-2.0, -1.0, 0.0, 1.0, 2.0] {
                let v = b + d;
                if v >= 0.0 && v.fract() == 0.0 {
                    vals.push(v);
                }
            }
        }
        // Straddle the hand-back point exactly.
        for k in 0..64u64 {
            vals.push(9_007_199_254_740_992.0 - k as f64);
            vals.push(9_007_199_254_740_992.0 + 2.0 * k as f64);
        }
        vals.push(4_294_967_295.0);
        vals.push(4_294_967_296.0);
        vals.push(1e20);
        for v in vals {
            for signed in [v, -v] {
                if signed.fract() != 0.0 || signed.abs() >= 1e21 {
                    continue;
                }
                assert_eq!(fmt_f64(signed), reference(signed), "mismatch at {signed}");
            }
        }
    }
}

#[cfg(test)]
mod binary_fraction_tests {
    use super::{fmt_binary_fraction_into, fmt_f64_general_into, fmt_f64_into};

    fn general(neg: bool, abs: f64) -> String {
        let mut s = String::new();
        fmt_f64_general_into(&mut s, neg, abs);
        s
    }

    fn fast(neg: bool, abs: f64) -> Option<String> {
        let mut s = String::new();
        fmt_binary_fraction_into(&mut s, neg, abs).then_some(s)
    }

    #[test]
    fn every_128th_below_2048_prints_as_the_general_path_prints_it() {
        let mut taken = 0u32;
        for k in 1u32..2048 * 128 {
            let abs = f64::from(k) / 128.0;
            if abs.fract() == 0.0 {
                assert_eq!(fast(false, abs), None, "{abs} is an integer");
                continue;
            }
            taken += 1;
            assert_eq!(fast(false, abs).as_deref(), Some(general(false, abs).as_str()), "{abs}");
            if k % 97 == 0 {
                assert_eq!(fast(true, abs).as_deref(), Some(general(true, abs).as_str()), "-{abs}");
            }
        }
        assert_eq!(taken, 2048 * 127);
    }

    #[test]
    fn large_magnitudes_agree_up_to_the_bound_and_decline_past_it() {
        // A deterministic walk over whole parts across the range, with every
        // fraction of each denominator.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let (mut taken, mut declined) = (0u32, 0u32);
        for _ in 0..20_000 {
            let bits = next() % 53;
            let whole = (next() >> 11) & ((1u64 << bits) - 1);
            for d in 1..=7u32 {
                let numer = (next() % (1 << d)) | 1;
                let abs = whole as f64 + numer as f64 / f64::from(1u32 << d);
                if abs.fract() == 0.0 {
                    continue;
                }
                match fast(false, abs) {
                    Some(text) => {
                        taken += 1;
                        assert_eq!(text, general(false, abs), "{abs:?}");
                        assert_eq!(crate::num_parse::parse_f64(&text), Some(abs));
                    }
                    None => declined += 1,
                }
            }
        }
        assert!(taken > 50_000 && declined > 1_000, "{taken} taken, {declined} declined");
    }

    #[test]
    fn values_that_are_not_short_binary_fractions_are_left_to_the_general_path() {
        for abs in [0.1, 0.2, 0.3, 1.1, 2.675, 0.000123, 1.0 / 256.0, 3.0 / 256.0, 1e15 + 0.5, 1e21, 5e-324, 123.0] {
            assert_eq!(fast(false, abs), None, "{abs}");
        }
        for (n, text) in [
            (0.5, "0.5"),
            (-0.5, "-0.5"),
            (1.25, "1.25"),
            (0.0078125, "0.0078125"),
            (1999.5, "1999.5"),
            (-12345.875, "-12345.875"),
            (0.1, "0.1"),
            (1e21, "1e+21"),
            (-0.000001, "-0.000001"),
            (1e-7, "1e-7"),
        ] {
            let mut s = String::new();
            fmt_f64_into(&mut s, n);
            assert_eq!(s, text);
        }
    }
}

#[cfg(test)]
mod exact_rounding_tests {
    use super::{round_exp_half_away, sig_digits_half_up, to_fixed, to_fixed_guarded};

    /// Random bit patterns, the bench's kinds of value, and values built to
    /// sit on a tie at some digit count: dyadic fractions, integers
    /// 2^c × 5^(c+1) × odd, the classic decimal near-ties, the extremes.
    fn values() -> Vec<f64> {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut v = Vec::new();
        while v.len() < 300 {
            let x = f64::from_bits(next() & !(1u64 << 63));
            if x.is_finite() && x > 0.0 {
                v.push(x);
            }
        }
        for _ in 0..200 {
            let r = next();
            let k = (r >> 8) % 1_000_000_000;
            v.push(match r % 6 {
                0 => k as f64 / 1000.0,
                1 => (k % 1_000_000) as f64 * 1.1 + 1.0,
                2 => (k % 100_000 + 1) as f64 * 1e-9,
                3 => (k % 1000 + 1) as f64 * 1e18 + (k % 997) as f64,
                4 => 1.0 / (1 + k % 1000) as f64,
                _ => ((k % 100_000) as f64 + 0.5) / 128.0,
            });
        }
        for k in 0..60u32 {
            v.push((2 * k + 1) as f64 / 2f64.powi(k as i32 % 20 + 1));
        }
        for c in 0..21i32 {
            for odd in [1u64, 3, 7, 11] {
                let x = odd as f64 * 5f64.powi(c + 1) * 2f64.powi(c);
                if x < 9e15 {
                    v.push(x);
                }
            }
        }
        v.extend([
            1.005, 1.45, 0.5, 1.5, 2.5, 9.5, 0.125, 0.375, 1.25, 8.345, 1.255, 123.456, 0.000001, 0.1, 0.3,
            9.995, 99.5, 999.5, 5e-324, 2.2250738585072014e-308, f64::MAX, 1e21 - 65536.0, 999999999999999900000.0,
            1e300, 1e-300, 3e-310, 1.7e-150, 2.5e22, 4.5e30, 5e40, 1.5e25, 6.02214076e23, 1.6e-35,
            1e20, 4.35, 1e-7, 2f64.powi(-60), 2f64.powi(70), 2f64.powi(100) * 5f64.powi(22), 1e23, 9007199254740993.0,
        ]);
        let mut ten = 1e-30;
        for _ in 0..50 {
            v.push(ten);
            v.push(ten.next_up());
            v.push(ten.next_down());
            ten *= 10.0;
        }
        v
    }

    #[test]
    fn exact_rounding_matches_the_guard_digit_rounding() {
        for a in values() {
            for sig in 1..=101 {
                let (mant, x) = round_exp_half_away(a, sig - 1);
                let (digits, exp) = sig_digits_half_up(a, sig);
                assert_eq!((&*digits, exp), (&*mant.replace('.', ""), x), "{a:e} to {sig} digits");
            }
            if a < 1e21 {
                for f in 0..=100 {
                    assert_eq!(&*to_fixed(a, f), to_fixed_guarded(a, f), "{a:e} fixed {f}");
                    assert_eq!(&*to_fixed(-a, f), to_fixed_guarded(-a, f), "-{a:e} fixed {f}");
                }
            }
        }
    }
}
