//! The matcher's step counts for a fixed set of patterns and subjects, as the
//! checked profile meters them (`bounded-backtracking`). A change to the
//! matcher that changes what a match charges must update this table, so the
//! difference is visible in its diff and stated in its commit. Run with
//! `STEP_COUNTS_PRINT=1` to print the table as the code now counts it.

#![cfg(all(feature = "bounded-backtracking", feature = "utf16"))]

use regress::{Match, MatchLimitError, MatchLimits, MatchUsage, Regex};

/// How the engine runs a subject: the ASCII twin over one-byte text, or the
/// unicode program over UTF-16 code points (`u`/`v`) or code units.
#[derive(Clone, Copy, Debug)]
enum Mode {
    Ascii,
    Utf16,
    Ucs2,
}

/// (pattern, flags, subject, mode, steps over every match in the checked
/// profile (`prohibit-unsafe`, the WebAssembly modules), the same without
/// it, number of matches). The two differ where an alternation of three or
/// more is built as a balanced tree in the checked profile (`parse::make_alt`;
/// the ordinary profile balances only alternations longer than 64).
const CASES: &[(&str, &str, &str, Mode, u64, u64, usize)] = &[
    (r"needle", "", "hay hay needle hay needle", Mode::Ascii, 4, 4, 2),
    (r"[a-z]+\d", "", "abc1 de2 fgh", Mode::Ascii, 20, 20, 2),
    (r"(\d{1,3})\.(\d{1,3})", "", "ip 10.0.0.1 and 192.168.1.1", Mode::Ascii, 61, 61, 4),
    (r"\b(\w+)\s+\1\b", "", "the cat cat sat on on the mat", Mode::Ascii, 113, 113, 2),
    (r"(?:(?<d>ab)|(?<d>cd))\k<d>", "", "cdab cdcd abab abcd", Mode::Ascii, 81, 81, 2),
    (r"(?:(?<d>ab)|(?<d>cd))\k<d>", "i", "CDcd AbaB cdab", Mode::Ascii, 58, 58, 2),
    (r"(?:(?<d>x)|(?<d>y)|z)\k<d>", "", "zyyxxz", Mode::Ascii, 59, 57, 4),
    (r"<b>(.*?)</b>", "", "x <b>bold</b> y <b>more</b> z", Mode::Ascii, 49, 49, 2),
    (r"<(\w+)>.*?</\1>", "", "<i>a</i> <em>b</em>", Mode::Ascii, 39, 39, 2),
    (r"(?:foo|bar|baz)+qux", "", "foobarbazqux barqux fooqu", Mode::Ascii, 73, 70, 2),
    (r"(?<=\$)\d+(?:\.\d\d)?", "", "cost $12.50 or $7", Mode::Ascii, 25, 25, 2),
    (r"(?<!no )milk", "", "no milk, milk, oat milk", Mode::Ascii, 14, 14, 2),
    (r"(?<=(\d+)(\d+))$", "", "1053", Mode::Ascii, 99, 99, 1),
    (r"(?<=\b[a-z]{2,4}?)X", "", "ab X abcdX abcdeX", Mode::Ascii, 34, 34, 1),
    (r"(?<=(?:ab|c)+)d", "", "ababcd cd xd", Mode::Ascii, 46, 46, 2),
    (r"(?<=\1(a))b", "", "aab ab", Mode::Ascii, 22, 22, 1),
    (r"\d+(?=kg)", "", "5kg 10 lb 20kg", Mode::Ascii, 35, 35, 2),
    (r"hello\s+world", "i", "HELLO   World hello world", Mode::Ascii, 30, 30, 2),
    (r"^(?:\w+\s)+end$", "", "one two three end", Mode::Ascii, 38, 38, 1),
    (r"(a|aa)+$", "", "aaaaaaaaaa!", Mode::Ascii, 8091, 8091, 0),
    (r"\p{L}+", "u", "héllo wörld κόσμε", Mode::Utf16, 24, 24, 3),
    (r"(?<=\p{Lu})\p{Ll}+", "u", "Ωmega Δelta", Mode::Utf16, 28, 28, 2),
    (r"(?<!\p{L})\d+", "u", "a1 22 б3 444", Mode::Utf16, 25, 25, 2),
    (r"[\p{L}--[a-z]]+", "v", "abcΣΤΥdef", Mode::Utf16, 6, 6, 1),
    (r"(?<=é{1,3})x", "", "éx ééx eeex", Mode::Ucs2, 19, 19, 2),
    (r"(?<=(ab)+?)c", "i", "ABABc abc", Mode::Ucs2, 28, 28, 2),
    (r"σ+", "i", "ΣσςΣ", Mode::Ucs2, 7, 7, 1),
];

fn steps(pattern: &str, flags: &str, subject: &str, mode: Mode) -> (u64, usize) {
    let cps: Vec<u32> = pattern.chars().map(u32::from).collect();
    let limits = MatchLimits::SANDBOX;
    match mode {
        Mode::Ascii => {
            let re = Regex::from_unicode_byteopt(cps.iter().copied(), flags).unwrap();
            let mut it = re.find_from_ascii_with_limits(subject, 0, limits);
            let n = it.by_ref().count();
            (it.match_usage().steps, n)
        }
        Mode::Utf16 | Mode::Ucs2 => {
            let re = Regex::from_unicode(cps.iter().copied(), flags).unwrap();
            let units: Vec<u16> = subject.encode_utf16().collect();
            if let Mode::Utf16 = mode {
                let mut it = re.find_from_utf16_with_limits(&units, 0, limits);
                let n = it.by_ref().count();
                (it.match_usage().steps, n)
            } else {
                let mut it = re.find_from_ucs2_with_limits(&units, 0, limits);
                let n = it.by_ref().count();
                (it.match_usage().steps, n)
            }
        }
    }
}

#[test]
fn repeated_classes_stop_at_the_scalar_budget_boundary() {
    // One loop instruction and one goal instruction, plus the attempted
    // characters. A bounded repeat does not try a character beyond its cap.
    for (pattern, flags, text, mode, end, attempts) in [
        (r"[a-z]+", "", "abcd!", Mode::Ascii, 4, 5),
        (r"[a-z]{2,4}", "", "abcdef", Mode::Ascii, 4, 4),
        (r"[Α-Ω]+", "", "ΩΣΑ!", Mode::Ucs2, 3, 4),
        (r"[Α-Ω]+", "u", "ΩΣΑ😀", Mode::Utf16, 3, 4),
        (r"[\ue000-\uffff]+", "u", "\u{e000}\u{ffff}😀", Mode::Utf16, 2, 3),
        (r"[\ud800-\udfff]+", "", "😀!", Mode::Ucs2, 2, 3),
        (r"[\ud800-\udfff]{1,3}", "", "😀😀", Mode::Ucs2, 3, 3),
        (r"[αζψ😀🙏]+", "u", "αζψ😀🙏αζψ😀🙏!", Mode::Utf16, 14, 11),
        (r"[😀-🙏]+", "u", "😀😃🙏!", Mode::Utf16, 6, 4),
        (r"[😀-🙏]{2,3}", "u", "😀😃🙏😁", Mode::Utf16, 6, 3),
        (r"[😀-🙏]+", "u", "😀🙏🚀", Mode::Utf16, 4, 3),
        (r"[\u{10000}-\u{103ff}]+", "u", "\u{10000}\u{103ff}\u{10400}", Mode::Utf16, 4, 3),
        (r"[^α]+", "u", "😀bα", Mode::Utf16, 3, 3),
        (r"[sk]+", "iu", "ſKsk!", Mode::Utf16, 4, 5),
        (r"[sk]+", "iu", "ſKskKSKſKſ!", Mode::Utf16, 10, 11),
        (r"[αβζκπχψ]+", "u", "αψβχπκζαβ!", Mode::Utf16, 9, 10),
        (r"[αγεηιμπσ]+", "u", "αγεηιμπσα!", Mode::Utf16, 9, 10),
        (r".+", "", "😀a\n", Mode::Ucs2, 3, 4),
        (r".+", "u", "😀a\u{2028}", Mode::Utf16, 3, 3),
        (r".+", "su", "😀a\n", Mode::Utf16, 4, 4),
        (r".+", "u", "a😀😃😄\u{2029}", Mode::Utf16, 7, 5),
        (r".{1,3}", "u", "a😀😃😄\n", Mode::Utf16, 5, 3),
        (r".+", "u", "😀😃😄a😀\r", Mode::Utf16, 9, 6),
        (r".{1,3}", "", "a😀😃😄\n", Mode::Ucs2, 3, 3),
        (r"α+", "", "αααα!", Mode::Ucs2, 4, 5),
        (r"😀+", "u", "😀😀😀!", Mode::Utf16, 6, 4),
    ] {
        let chars = pattern.chars().map(u32::from);
        let re = match mode {
            Mode::Ascii => Regex::from_unicode_byteopt(chars, flags),
            _ => Regex::from_unicode(chars, flags),
        }
        .unwrap();
        let units = text.encode_utf16().collect::<Vec<_>>();
        let required = 2 + attempts;
        for max_steps in 0..=required + 1 {
            let limits = MatchLimits { max_steps, ..MatchLimits::SANDBOX };
            let (found, usage) = match mode {
                Mode::Ascii => re.find_first_ascii_with_limits(text, 0, true, limits),
                _ => re.find_first_units_with_limits(
                    &units, 0, matches!(mode, Mode::Utf16), true, limits,
                ),
            };
            let ok = max_steps >= required;
            let context = format!("{pattern}/{flags} {text:?}, budget {max_steps}");
            assert_eq!(usage.steps, max_steps.min(required), "{context}");
            assert_eq!(usage.exhaustion, (!ok).then_some(MatchLimitError::Steps), "{context}");
            assert_eq!(found.map(|m| m.range), ok.then_some(0..end), "{context}");
        }
    }
}

#[test]
fn utf16_pair_runs_preserve_lone_units_and_capture_boundaries() {
    let compile = |pattern: &str| Regex::from_unicode(pattern.chars().map(u32::from), "u").unwrap();
    // A lone lead, three pairs, a lone lead and a line terminator.
    let text = [0xd800, 0xd83d, 0xde00, 0xd83d, 0xde00, 0xd83d, 0xde00, 0xd83d, 10];
    for (pattern, end) in [("😀+", 7), ("[😀-🙏]+", 7), (".+", 8)] {
        assert_eq!(compile(pattern).match_at_utf16(&text, 1).unwrap().range, 1..end);
    }
    for (pattern, capture) in [("(?<=(😀+))", 1..7), ("(?<=(😀{1,2}))", 3..7)] {
        let found = compile(pattern).match_at_utf16(&text, 7).unwrap();
        assert_eq!(found.range, 7..7);
        assert_eq!(found.captures, [Some(capture)]);
    }
    // The greedy repeat must give back exactly one complete pair.
    let found = compile("(😀+)😀").match_at_utf16(&text, 1).unwrap();
    assert_eq!(found.range, 1..7);
    assert_eq!(found.captures, [Some(1..5)]);
}

#[test]
fn literal_alternatives_preserve_every_budget_boundary() {
    // The first arm can fail immediately, or match and need a later retry.
    // Include the final failed attempt at EOF and an astral character.
    for (pattern, flags, text, required, matched) in [
        ("^(?:α|αβ)+γ$", "", "αβαβγ", 42, true),
        ("^(?:😀|😀β)+γ$", "u", "😀β😀βγ", 42, true),
        ("^(?:α|βα)+γ$", "", "βααγ", 21, true),
        ("^(?:😀|β😀)+γ$", "u", "β😀😀γ", 21, true),
        ("^(?:α|αβ)+γ$", "", "αβαβ", 45, false),
        ("^(?:😀|😀β)+γ$", "u", "😀β😀β", 45, false),
    ] {
        let re = Regex::from_unicode(pattern.chars().map(u32::from), flags).unwrap();
        let units = text.encode_utf16().collect::<Vec<_>>();
        for max_steps in 0..=required + 1 {
            let limits = MatchLimits { max_steps, ..MatchLimits::SANDBOX };
            let (found, usage) = re.find_first_units_with_limits(&units, 0, flags == "u", true, limits);
            let exhausted = max_steps < required;
            let context = format!("{pattern}/{flags} {text:?}, budget {max_steps}");
            assert_eq!(usage.steps, max_steps.min(required), "{context}");
            assert_eq!(usage.exhaustion, exhausted.then_some(MatchLimitError::Steps), "{context}");
            assert_eq!(found.map(|m| m.range), (matched && !exhausted).then_some(0..units.len()), "{context}");
        }
    }
}

#[test]
fn ascii_backreferences_charge_full_spans_and_failed_capture_undos() {
    // Baseline costs include the final empty stack probe. The backreference
    // charges the entire capture before comparing even the first byte.
    for (pattern, text, start, charge, required, end) in [
        (r"^(abc)\1", "abcxyz", 0, 6..9, 11, None),
        (r"^(abc)\1", "abcabz", 0, 6..9, 11, None),
        (r"^(abc)\1", "abcab", 0, 6..9, 11, None),
        (r"^(abc)\1", "abcabc", 0, 6..9, 11, Some(6)),
        (r"^(a)\1", "aa", 0, 6..7, 9, Some(2)),
        (r"^()\1", "", 0, 5..5, 7, Some(0)),
        (r"^(\w+)\s+\1\b", "cat dog", 0, 13..16, 18, None),
        (r"(?<=\1(ab))x", "ababx", 4, 7..9, 13, Some(5)),
        (r"(?<=\1(ab))x", "xbabx", 4, 7..9, 12, None),
    ] {
        let re = Regex::from_unicode_byteopt(pattern.chars().map(u32::from), "").unwrap();
        for max_steps in 0..=required + 1 {
            let limits = MatchLimits { max_steps, ..MatchLimits::SANDBOX };
            let (found, usage) = re.match_at_ascii_with_limits(text, start, limits);
            let exhausted = max_steps < required;
            let spent = if charge.contains(&max_steps) { charge.start } else { max_steps.min(required) };
            let context = format!("{pattern} {text:?}, budget {max_steps}");
            assert_eq!(usage.steps, spent, "{context}");
            assert_eq!(usage.exhaustion, exhausted.then_some(MatchLimitError::Steps), "{context}");
            let expected = end.filter(|_| !exhausted).map(|end| start..end);
            assert_eq!(found.map(|m| m.range), expected, "{context}");
        }
    }
}

#[test]
fn retrying_nested_alternatives_restores_loop_counts_and_capture_offsets() {
    // The greedy repeat must give back a complete iteration for the next
    // group. The lazy repeat must instead extend its group after a failed exit.
    for (pattern, flags, text, capture) in [
        ("^((?:😀|😀β){2,3})+γ$", "u", "😀β😀β😀β😀βγ", 6..12),
        ("^((?:α|αβ){2,3})+γ$", "", "αβαβαβαβγ", 4..8),
        ("^((?:😀|😀β){2,3}?)+γ$", "u", "😀β😀β😀βγ", 0..9),
        ("^((?:α|αβ){2,3}?)+γ$", "", "αβαβαβγ", 0..6),
    ] {
        let re = Regex::from_unicode(pattern.chars().map(u32::from), flags).unwrap();
        let units: Vec<_> = text.encode_utf16().collect();
        let (found, usage) =
            re.find_first_units_with_limits(&units, 0, flags == "u", true, MatchLimits::SANDBOX);
        let found = found.unwrap();
        assert_eq!(found.range, 0..units.len());
        assert_eq!(found.captures, [Some(capture)]);
        assert_eq!(usage.exhaustion, None);
        for max_steps in 0..usage.steps {
            let limits = MatchLimits { max_steps, ..MatchLimits::SANDBOX };
            let (partial, used) = re.find_first_units_with_limits(&units, 0, flags == "u", true, limits);
            assert!(partial.is_none());
            // Initial state charges two loop slots and one capture together.
            assert_eq!(used.steps, if max_steps < 3 { 0 } else { max_steps });
            assert_eq!(used.exhaustion, Some(MatchLimitError::Steps));
        }
    }
}

#[test]
fn single_search_preserves_matches_and_meter_at_every_offset() {
    let extra = [
        (r"[#!?]", "", "no punctuation", Mode::Ascii, 0, 0, 0),
        (r"[#!?]", "", "trailing!", Mode::Ascii, 0, 0, 0),
        (r"^|$", "", "abc", Mode::Ascii, 0, 0, 0),
        (r"^(.)x", "", "abx", Mode::Ascii, 0, 0, 0),
        (r"//+(\w+)", "", "///? //ok", Mode::Ascii, 0, 0, 0),
        (r"([a-z]+)=(\d+)", "", "x=? a=42", Mode::Ascii, 0, 0, 0),
        (r"(.)", "u", "a🌐b", Mode::Utf16, 0, 0, 0),
        (r"(.)", "", "a🌐b", Mode::Ucs2, 0, 0, 0),
        (r"^(.)x", "u", "a🌐x", Mode::Utf16, 0, 0, 0),
        (r"^(.)x", "", "a🌐x", Mode::Ucs2, 0, 0, 0),
    ];
    for &(pattern, flags, subject, mode, ..) in CASES.iter().chain(&extra) {
        let chars = pattern.chars().map(u32::from);
        let re = match mode {
            Mode::Ascii => Regex::from_unicode_byteopt(chars, flags),
            _ => Regex::from_unicode(chars, flags),
        }
        .unwrap();
        let units = subject.encode_utf16().collect::<Vec<_>>();
        for start in 0..=units.len() + 1 {
            let spans = |m: Match| (m.range, m.captures);
            // The limited match_at wrappers call the very entry under test.
            // The original single-attempt APIs take a separate path.
            let at = match mode {
                Mode::Ascii => re.match_at_ascii(subject, start),
                Mode::Utf16 => re.match_at_utf16(&units, start),
                Mode::Ucs2 => re.match_at_ucs2(&units, start),
            }
            .map(spans);
            for limits in [
                MatchLimits::SANDBOX,
                MatchLimits {
                    max_steps: 1,
                    ..MatchLimits::SANDBOX
                },
                MatchLimits {
                    max_memory_bytes: 0,
                    ..MatchLimits::SANDBOX
                },
            ] {
                let expected = match mode {
                    Mode::Ascii => {
                        let mut it = re.find_from_ascii_with_limits(subject, start, limits);
                        (it.next().map(spans), it.match_usage())
                    }
                    Mode::Utf16 => {
                        let mut it = re.find_from_utf16_with_limits(&units, start, limits);
                        (it.next().map(spans), it.match_usage())
                    }
                    Mode::Ucs2 => {
                        let mut it = re.find_from_ucs2_with_limits(&units, start, limits);
                        (it.next().map(spans), it.match_usage())
                    }
                };
                let search = |sticky| {
                    let (found, spent) = match mode {
                        Mode::Ascii => match re.ascii_attempt_start(subject.as_bytes(), start, sticky) {
                            Some(pos) => re.find_first_ascii_with_limits(subject, pos, sticky, limits),
                            None => (None, MatchUsage::UNMETERED),
                        },
                        Mode::Utf16 | Mode::Ucs2 => re.find_first_units_with_limits(
                            &units, start, matches!(mode, Mode::Utf16), sticky, limits,
                        ),
                    };
                    (found.map(spans), spent)
                };
                let context = format!("{pattern:?} {mode:?} at {start}, {limits:?}");
                assert_eq!(search(false), expected, "{context}");
                let sticky = search(true);
                if limits == MatchLimits::SANDBOX || sticky.1.exhaustion.is_none() {
                    assert_eq!(sticky.0, at, "sticky {context}");
                }
                // At an immediate hit or an anchored attempt the ordinary
                // iterator tries exactly the same candidate, even under
                // tight limits. Other misses can search farther than sticky.
                if at.is_some() || (start == 0 && re.start_anchored()) || start > units.len() {
                    assert_eq!(
                        sticky, expected, "single attempt {context}"
                    );
                }
            }
        }
    }
}

#[test]
fn step_counts_are_as_recorded() {
    let print = std::env::var_os("STEP_COUNTS_PRINT").is_some();
    let mut wrong = Vec::new();
    for &(pattern, flags, subject, mode, checked, unchecked, matches) in CASES {
        let expected = if cfg!(feature = "prohibit-unsafe") { checked } else { unchecked };
        let (got, n) = steps(pattern, flags, subject, mode);
        if print {
            println!("    (r\"{pattern}\", \"{flags}\", \"{subject}\", Mode::{mode:?}, {got}, {n}),");
        }
        if (got, n) != (expected, matches) {
            wrong.push(format!(
                "{pattern:?} /{flags} {subject:?} {mode:?}: {got} steps, {n} matches (recorded {expected}, {matches})"
            ));
        }
    }
    assert!(wrong.is_empty(), "step counts changed:\n{}", wrong.join("\n"));
}

#[test]
fn lazy_retry_and_class_scan_step_limits() {
    // Counts from the scalar interpreter, including misses and partial
    // literal matches. Try every budget to cover interrupted retries.
    for (pattern, flags, text, required, end) in [
        (r"^.*?Z", "", "aaaaaaaaaaaaaaaaaaaZ", 62, Some(20)),
        (r"^.*?literal", "", "aaaaaaaaaaaaalitxaliteral", 59, Some(25)),
        (r"^.{2,5}?Z", "", "aaaaaZ", 16, Some(6)),
        (r"^.{2,5}?Z", "", "aaaaaaZ", 17, None),
        (r"^.*?Z", "", "aaaa\r..Z", 19, None),
        (r"^.*?Z", "s", "aaaa\r..Z", 26, Some(8)),
        (r"^.*?Z", "", "aaaaaaaaaa", 37, None),
        (r"^(.*?)END", "", "abcdefghEND", 41, Some(11)),
        (r"^(.+?)abc", "", "aaaaaaxabc", 34, Some(10)),
        (r"^([a-z]+)\s\1$", "", "alphabet!", 17, None),
        (r"a*?b", "", "aaaaaaaaab", 31, Some(10)),
        (r"a*?b", "", "aaaaXb", 18, None),
        (r"a+?aa", "", "aaaaaa", 5, Some(3)),
        (r"(a{1,4}?)xyz", "", "aaaaaxyz", 22, None),
        (r"(a{1,4}?)xyz", "", "aaaaxyz", 21, Some(7)),
        (r"^([0-9]{1,3})\.[0-9]{1,3}", "", "10.123.", 15, Some(6)),
        (r"^[0-9]{2,5}9", "", "1239.", 11, Some(4)),
        (r"^[0-9]{2,5}9", "", "1.", 4, None),
    ] {
        let re = Regex::from_unicode_byteopt(pattern.chars().map(u32::from), flags).unwrap();
        for max_steps in 0..=required + 1 {
            let limits = MatchLimits { max_steps, ..MatchLimits::SANDBOX };
            let (found, usage) = re.find_first_ascii_with_limits(text, 0, true, limits);
            let exhausted = max_steps < required;
            let context = format!("{pattern}/{flags} {text:?}, budget {max_steps}");
            assert_eq!(usage.steps, max_steps.min(required), "{context}");
            assert_eq!(usage.exhaustion, exhausted.then_some(MatchLimitError::Steps), "{context}");
            let expected = end.filter(|_| !exhausted).map(|end| 0..end);
            assert_eq!(found.map(|m| m.range), expected, "{context}");
        }
    }
}

#[test]
fn literal_assertions_keep_their_two_inner_steps_without_scratch() {
    for (pattern, text, start, required, end) in [
        (r"(?<=ab)c", "abc", 2, 5, Some(3)),
        (r"(?<!ab)c", "abc", 2, 4, None),
        (r"(?<!ab)c", "axc", 2, 5, Some(3)),
        (r"^(?=abc)a", "abc", 0, 6, Some(1)),
        (r"^(?=abc)a", "axc", 0, 5, None),
        (r"^(?!abc)a", "axc", 0, 6, Some(1)),
        (r"^(?!abc)a", "abc", 0, 5, None),
        (r"(?<=aa)$", "aaaa", 4, 5, Some(4)),
    ] {
        let re = Regex::from_unicode_byteopt(pattern.chars().map(u32::from), "").unwrap();
        for max_steps in 0..=required + 1 {
            let limits = MatchLimits {
                max_steps,
                max_memory_bytes: 0,
                max_backtrack_bytes: 0,
            };
            let (found, usage) = re.find_first_ascii_with_limits(text, start, true, limits);
            let exhausted = max_steps < required;
            let context = format!("{pattern} {text:?} at {start}, budget {max_steps}");
            assert_eq!(usage.steps, max_steps.min(required), "{context}");
            assert_eq!(usage.exhaustion, exhausted.then_some(MatchLimitError::Steps), "{context}");
            let expected = end.filter(|_| !exhausted).map(|end| start..end);
            assert_eq!(found.map(|m| m.range), expected, "{context}");
        }
    }
}
