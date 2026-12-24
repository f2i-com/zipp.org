//! The order of text by locale, where it needs no locale data: the root
//! collation's for ASCII, which every build has, and where the rest of
//! Unicode goes around it.
use std::cmp::Ordering;

/// The options of an `Intl.Collator` that a comparison depends on.
#[derive(Clone, Copy)]
pub(crate) struct CollateOptions {
    /// White space and punctuation do not count.
    pub(crate) ignore_punct: bool,
    /// `numeric: true` / `-u-kn`: a run of decimal digits is ONE primary
    /// element ordered by its numeric value (CLDR/UTS #10 numeric collation).
    pub(crate) numeric: bool,
    /// Accents tell strings apart (`"accent"` and `"variant"`).
    pub(crate) accents: bool,
    /// Case does (`"case"` and `"variant"`).
    pub(crate) case: bool,
    pub(crate) upper_first: bool,
}

impl CollateOptions {
    /// What a Collator made with no options has.
    pub(crate) const DEFAULT: Self =
        CollateOptions { ignore_punct: false, numeric: false, accents: true, case: true, upper_first: false };
}

/// ASCII in the root collation's order, a letter's two cases together. What
/// is not here (the other control characters) has no weight.
const ORDER: &[u8] = b"\t\n\x0B\x0C\r _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789abcdefghijklmnopqrstuvwxyz";

/// The weight of `%`, the last of the punctuation.
pub(crate) const LAST_PUNCTUATION: u8 = weight_of(b'%');
/// Weights between `$` and `0`, and between `9` and `a`: before each sign for
/// money of the rest of Unicode, and before each digit-like character there.
const OTHER_MONEY: u8 = weight_of(b'$') + 1;
const OTHER_NUMBER: u8 = weight_of(b'9') + 1;

const fn weight_of(b: u8) -> u8 {
    let mut i = 0;
    while ORDER[i] != b {
        i += 1;
    }
    i as u8 + 1 + (b.is_ascii_digit() || b.is_ascii_lowercase()) as u8 + b.is_ascii_lowercase() as u8
}

/// The primary weight of each ASCII character, 0 for none.
pub(crate) const ASCII: [u8; 128] = {
    let mut t = [0; 128];
    let mut i = 0;
    while i < ORDER.len() {
        let b = ORDER[i];
        t[b as usize] = weight_of(b);
        if b.is_ascii_lowercase() {
            t[b.to_ascii_uppercase() as usize] = weight_of(b);
        }
        i += 1;
    }
    t
};

/// CompareStrings for two ASCII strings, but for a numeric collation.
pub(crate) fn ascii(a: &[u8], b: &[u8], opts: CollateOptions) -> Ordering {
    let floor = if opts.ignore_punct { LAST_PUNCTUATION } else { 0 };
    let weight = |c: u8| ASCII[(c & 0x7F) as usize];
    let next = |s: &[u8], at: &mut usize| loop {
        let c = *s.get(*at)?;
        *at += 1;
        if weight(c) > floor {
            return Some(c);
        }
    };
    let (mut i, mut j, mut case) = (0, 0, Ordering::Equal);
    loop {
        match (next(a, &mut i), next(b, &mut j)) {
            (Some(x), Some(y)) if x == y => {}
            (Some(x), Some(y)) => match weight(x).cmp(&weight(y)) {
                // The two cases of a letter: the first such pair decides
                // between strings that are otherwise the same.
                Ordering::Equal => case = case.then(y.cmp(&x)),
                other => return other,
            },
            (None, None) => break,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
        }
    }
    match (opts.case, opts.upper_first) {
        (false, _) => Ordering::Equal,
        (_, true) => case.reverse(),
        _ => case,
    }
}

/// The order of the ECMA-262-only artifact, for code points `a` and `b` of
/// decomposed text: `ascii`'s, with everything else after `z` by code point.
#[cfg(feature = "wasm-lite")]
pub(crate) fn lite<I: Iterator<Item = u32>>(a: impl Fn() -> I, b: impl Fn() -> I) -> Ordering {
    let weight = |c: u32| if c < 128 { u32::from(ASCII[c as usize]) } else { c };
    let upper = |c: u32| (b'A' as u32..=b'Z' as u32).contains(&c);
    let primary = |s: I| s.map(weight).filter(|&w| w != 0);
    let case = |s: I| s.filter(|&c| weight(c) != 0).map(upper);
    primary(a()).cmp(primary(b())).then_with(|| case(a()).cmp(case(b())))
}

/// A character with no weight at any level: control and formatting ones.
pub(crate) fn ignorable(c: char) -> bool {
    if c.is_ascii() {
        return ASCII[c as usize] == 0;
    }
    matches!(c, '\u{80}'..='\u{84}' | '\u{86}'..='\u{9F}' | '\u{AD}' | '\u{61C}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}')
}

/// The characters CLDR's root collation gives *variable* (shifted) weights:
/// white space and punctuation, which `Intl.Collator`'s `ignorePunctuation`
/// drops before comparing. Symbols (`+`, `$`, `€`) keep theirs.
pub(crate) fn variable(c: char) -> bool {
    if c.is_ascii() {
        return (1..=LAST_PUNCTUATION).contains(&ASCII[c as usize]);
    }
    c.is_whitespace()
        || matches!(c, '\u{A1}' | '\u{A7}' | '\u{AB}' | '\u{B6}' | '\u{B7}' | '\u{BB}' | '\u{BF}'
            | '\u{37E}' | '\u{387}' | '\u{55A}'..='\u{55F}' | '\u{589}'..='\u{58A}' | '\u{5BE}' | '\u{5F3}'..='\u{5F4}'
            | '\u{60C}'..='\u{60D}' | '\u{61B}' | '\u{61D}'..='\u{61F}' | '\u{66A}'..='\u{66D}' | '\u{6D4}'
            | '\u{964}'..='\u{965}' | '\u{E4F}' | '\u{10FB}' | '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{2051}' | '\u{2053}'..='\u{205E}'
            | '\u{207D}'..='\u{207E}' | '\u{208D}'..='\u{208E}' | '\u{2308}'..='\u{230B}' | '\u{2329}'..='\u{232A}'
            | '\u{2768}'..='\u{2775}' | '\u{27E6}'..='\u{27EF}' | '\u{2983}'..='\u{2998}' | '\u{2E00}'..='\u{2E5D}'
            | '\u{3001}'..='\u{3003}' | '\u{3008}'..='\u{3011}' | '\u{3014}'..='\u{301F}' | '\u{3030}' | '\u{30A0}' | '\u{30FB}'
            | '\u{FE10}'..='\u{FE19}' | '\u{FE30}'..='\u{FE61}' | '\u{FF01}'..='\u{FF03}' | '\u{FF05}'..='\u{FF0A}'
            | '\u{FF0C}'..='\u{FF0F}' | '\u{FF1A}'..='\u{FF1B}' | '\u{FF1F}'..='\u{FF20}' | '\u{FF3B}'..='\u{FF3D}' | '\u{FF3F}'
            | '\u{FF5B}' | '\u{FF5D}' | '\u{FF5F}'..='\u{FF65}')
}

/// The primary key of `c`, already lowercase: the weight of an ASCII one;
/// for another that of what it goes after, but for letters, which follow `z`
/// by code point (as do private and unassigned characters, among
/// them the ones `collation_view` shows lone surrogates as).
pub(crate) fn push_primary(c: char, mut push: impl FnMut(char)) {
    if c.is_ascii() {
        return push(ASCII[c as usize] as char);
    }
    let after = |b: u8| ASCII[b as usize] as char;
    if c.is_numeric() {
        if c < '\u{2160}' {
            push(OTHER_NUMBER as char);
        }
    } else if variable(c) {
        push(after(match c {
            '\u{2010}'..='\u{2015}' => b'-',
            '\u{2018}'..='\u{201B}' | '\u{2039}' | '\u{203A}' => b'\'',
            '\u{201C}'..='\u{201F}' | '\u{AB}' | '\u{BB}' => b'"',
            '\u{2024}'..='\u{2026}' => b'.',
            '\u{A1}' => b'!',
            '\u{BF}' => b'?',
            _ if c.is_whitespace() => b' ',
            _ => b'%',
        }));
    } else if !c.is_alphabetic() && !matches!(c, '\u{E000}'..='\u{F8FF}' | '\u{FFFD}' | '\u{20000}'..) && !crate::unorm::is_combining_mark(c) {
        // Money goes last of the symbols, after the dollar.
        push(match c {
            '\u{A2}'..='\u{A5}' | '\u{20A0}'..='\u{20CF}' => OTHER_MONEY as char,
            _ => after(b'~'),
        });
    }
    push(c)
}
