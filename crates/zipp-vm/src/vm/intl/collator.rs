#![allow(unused_imports)]
use super::*;
use crate::vm::collate::{self, CollateOptions};
use crate::bytecode::{Instr, Program, UpvalSource};
use crate::heap::{
    AsyncGenState, AsyncStateData, ClassData, GenState, Handler, Heap, HeapObj, ObjMap,
    PromiseState, PropAttr, ReactionPair, Reactions,
};
use crate::value::Value;
use crate::vm::*;
use crate::vm::{cldr_en, dtf_pattern};

impl<'p> Vm<'p> {
    /// CompareStrings for a resolved `Intl.Collator`.
    ///
    /// **There is still no DUCET/CLDR collation here.** What this DOES implement
    /// is the part of ECMA-402 §10.3.2 that is not weight data at all: the
    /// multi-level comparison the four `sensitivity` values name. A string is
    /// decomposed (NFD) into three keys —
    ///
    /// * **primary** — the base characters (combining marks removed), lowercased
    /// * **secondary** — the combining marks, in order
    /// * **tertiary** — the case of each base character
    ///
    /// — and `sensitivity` chooses how many of them count: `"base"` primary
    /// only, `"accent"` primary+secondary, `"case"` primary+tertiary, `"variant"`
    /// all three. Ties at the tertiary level order lowercase before uppercase,
    /// which is the DUCET tertiary weight ordering (0x0002 for small letters,
    /// 0x0008 for capitals) and what `caseFirst: "upper"` exists to reverse.
    ///
    /// The primary level has the root collation's order for ASCII
    /// ([`super::super::collate`]), puts what is no letter or digit before the
    /// digits, and orders the letters of every other script **by code point**,
    /// because zipp ships no `allkeys_CLDR.txt`. That agrees with the root
    /// collation across any script whose code points already run in
    /// alphabetical order, and is not guaranteed to elsewhere — a real weight
    /// table is the only fix for that, and
    /// `Collator/prototype/compare/non-normative-*.js` are the tests that would
    /// notice. Locale collation TAILORINGS (German `search` folding ä to "ae",
    /// `-u-co-phonebk`) are likewise absent; `Collator/usage-de.js` is theirs.
    ///
    /// Shared with `String.prototype.localeCompare`, which ECMA-402 specifies as
    /// `Intl.Collator(locales, options).compare(this, that)` — so the two agree
    /// by construction rather than by two copies of the same approximation
    /// (`localeCompare/returns-same-results-as-Collator.js`).
    pub(crate) fn collator_compare(
        &mut self,
        resolved: u32,
        a: &str,
        b: &str,
    ) -> Result<f64, Thrown> {
        let work = a
            .len()
            .checked_add(b.len())
            .ok_or_else(|| Thrown::from_static("RangeError: native builtin iteration limit exceeded"))?;
        self.preflight_native_iteration_work(work as u64)?;
        let is = |key: &str, text: &str| {
            let v = self.intl_slot(resolved, key);
            v.is_heap() && matches!(self.heap.get(v.heap_index()), HeapObj::Str(s) if s.as_bytes() == text.as_bytes())
        };
        let variant = is("sensitivity", "variant");
        let opts = CollateOptions {
            ignore_punct: self.intl_slot(resolved, "ignorePunctuation") == Value::bool(true),
            numeric: self.intl_slot(resolved, "numeric") == Value::bool(true),
            accents: variant || is("sensitivity", "accent"),
            case: variant || is("sensitivity", "case"),
            upper_first: is("caseFirst", "upper"),
        };
        self.collate(a, b, opts).map(|ord| f64::from(ord as i8))
    }

    /// CompareStrings under `opts`, the work already charged.
    pub(crate) fn collate(&mut self, a: &str, b: &str, opts: CollateOptions) -> Result<std::cmp::Ordering, Thrown> {
        if a.is_ascii() && b.is_ascii() && !opts.numeric {
            return Ok(collate::ascii(a.as_bytes(), b.as_bytes(), opts));
        }
        let a_lengths = collation_key_lengths(a, opts)?;
        let b_lengths = collation_key_lengths(b, opts)?;
        let key_bytes = a_lengths
            .0
            .checked_add(a_lengths.1)
            .and_then(|n| n.checked_add(a_lengths.2))
            .and_then(|n| n.checked_add(b_lengths.0))
            .and_then(|n| n.checked_add(b_lengths.1))
            .and_then(|n| n.checked_add(b_lengths.2))
            .filter(|&n| n <= MAX_STRING_BYTES)
            .ok_or_else(|| Thrown::from_static("RangeError: Invalid string length"))?;
        self.preflight_guest_string_size(key_bytes)?;
        let (ka, kb) = (
            collation_key(a, opts, a_lengths)?,
            collation_key(b, opts, b_lengths)?,
        );
        Ok(match ka.0.cmp(&kb.0) {
            std::cmp::Ordering::Equal => {
                // Secondary (accents) is skipped by "base" and "case"; tertiary
                // (case) is skipped by "base" and "accent".
                let sec = if opts.accents { ka.1.cmp(&kb.1) } else { std::cmp::Ordering::Equal };
                if sec != std::cmp::Ordering::Equal || !opts.case {
                    return Ok(sec);
                }
                let t = ka.2.cmp(&kb.2);
                if opts.upper_first {
                    t.reverse()
                } else {
                    t
                }
            }
            other => other,
        })
    }
}

/// The value of a decimal digit (Unicode `Nd`) — ASCII, or any digit of the
/// ECMA-402 Table 10 numbering systems, whose ten digits are consecutive.
fn numeric_digit(c: char) -> Option<u8> {
    if c.is_ascii_digit() {
        return Some(c as u8 - b'0');
    }
    if (c as u32) < 0x660 {
        return None;
    }
    // `hanidec`'s digits are not consecutive (its "zero" U+3007 is followed by
    // CJK brackets), so it is not a range.
    NUMBERING_SYSTEM_ZERO
        .iter()
        .find(|(name, zero)| *name != "hanidec" && (*zero..zero + 10).contains(&(c as u32)))
        .map(|(_, zero)| (c as u32 - zero) as u8)
}

/// The primary-key encoding of one digit run under numeric collation: a `'0'`
/// marker (so the run sorts where a digit would against any other character),
/// the significant-digit count as eight fixed-width `A`..`P` nibbles, then the
/// significant digits. Two runs therefore compare by length and then by digits,
/// i.e. by value, and leading zeros are ignored at every level ("a01" equals
/// "a1", as in ICU). `digits` holds the run's digit values.
fn push_numeric_run(primary: &mut String, digits: &[u8]) {
    let sig = match digits.iter().position(|d| *d != 0) {
        Some(i) => &digits[i..],
        None => &[0][..],
    };
    primary.push(collate::ASCII[b'0' as usize] as char);
    let n = sig.len() as u32;
    for shift in (0..8).rev() {
        primary.push((b'A' + ((n >> (shift * 4)) & 0xF) as u8) as char);
    }
    primary.extend(sig.iter().map(|d| (b'0' + d) as char));
}

/// The encoded byte length of a digit run (see `push_numeric_run`).
fn numeric_run_len(digits: &[u8]) -> usize {
    let sig = digits
        .iter()
        .position(|d| *d != 0)
        .map_or(1, |i| digits.len() - i);
    9 + sig
}

/// The (primary, secondary, tertiary) sort key `collator_compare` documents:
/// NFD, then split each scalar into its base-letter, accent and case
/// contributions. `ignore_punct` drops the variable characters first, so they
/// affect no level at all, as the characters with no weight never do.
///
/// The case level records one flag per BASE character rather than per scalar of
/// the lowercased primary, because a full case mapping can change length
/// (U+0130 lowercases to two scalars) and the two levels must stay independent.
/// Under `numeric` a digit run is one primary element with no case flag.
fn collation_key_lengths(s: &str, opts: CollateOptions) -> Result<(usize, usize, usize), Thrown> {
    let mut primary = 0usize;
    let mut secondary = 0usize;
    let mut case = 0usize;
    let mut run: Vec<u8> = Vec::new();
    for c in crate::unorm::nfd(s) {
        if opts.numeric {
            if let Some(d) = numeric_digit(c) {
                run.push(d);
                continue;
            }
            if !run.is_empty() {
                primary = primary
                    .checked_add(numeric_run_len(&run))
                    .ok_or_else(|| Thrown::from_static("RangeError: Invalid string length"))?;
                run.clear();
            }
        }
        if collate::ignorable(c) || opts.ignore_punct && collate::variable(c) {
            continue;
        }
        if crate::unorm::is_combining_mark(c) {
            secondary = secondary
                .checked_add(c.len_utf8())
                .ok_or_else(|| Thrown::from_static("RangeError: Invalid string length"))?;
            continue;
        }
        for mapped in crate::vm::special_casing::to_lower(c) {
            let mut len = 0;
            collate::push_primary(mapped, |c| len += c.len_utf8());
            primary = primary
                .checked_add(len)
                .ok_or_else(|| Thrown::from_static("RangeError: Invalid string length"))?;
        }
        case = case
            .checked_add(1)
            .ok_or_else(|| Thrown::from_static("RangeError: Invalid string length"))?;
    }
    if !run.is_empty() {
        primary = primary
            .checked_add(numeric_run_len(&run))
            .ok_or_else(|| Thrown::from_static("RangeError: Invalid string length"))?;
    }
    primary
        .checked_add(secondary)
        .and_then(|n| n.checked_add(case))
        .filter(|&n| n <= MAX_STRING_BYTES)
        .ok_or_else(|| Thrown::from_static("RangeError: Invalid string length"))?;
    Ok((primary, secondary, case))
}

fn collation_key(
    s: &str,
    opts: CollateOptions,
    lengths: (usize, usize, usize),
) -> Result<(String, String, Vec<u8>), Thrown> {
    let mut primary = String::new();
    primary
        .try_reserve_exact(lengths.0)
        .map_err(|_| Thrown::from_static("RangeError: collation allocation failed"))?;
    let mut secondary = String::new();
    secondary
        .try_reserve_exact(lengths.1)
        .map_err(|_| Thrown::from_static("RangeError: collation allocation failed"))?;
    let mut case = Vec::new();
    case.try_reserve_exact(lengths.2)
        .map_err(|_| Thrown::from_static("RangeError: collation allocation failed"))?;
    let mut run: Vec<u8> = Vec::new();
    for c in crate::unorm::nfd(s) {
        if opts.numeric {
            if let Some(d) = numeric_digit(c) {
                run.push(d);
                continue;
            }
            if !run.is_empty() {
                push_numeric_run(&mut primary, &run);
                run.clear();
            }
        }
        if collate::ignorable(c) || opts.ignore_punct && collate::variable(c) {
            continue;
        }
        if crate::unorm::is_combining_mark(c) {
            secondary.push(c);
            continue;
        }
        for mapped in crate::vm::special_casing::to_lower(c) {
            collate::push_primary(mapped, |c| primary.push(c));
        }
        case.push(u8::from(c.is_uppercase()));
    }
    if !run.is_empty() {
        push_numeric_run(&mut primary, &run);
    }
    debug_assert_eq!(primary.len(), lengths.0);
    debug_assert_eq!(secondary.len(), lengths.1);
    debug_assert_eq!(case.len(), lengths.2);
    Ok((primary, secondary, case))
}
