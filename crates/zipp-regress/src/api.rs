use crate::classicalbacktrack;
use crate::emit;
use crate::exec;
use crate::indexing;
use crate::insn::CompiledRegex;
use crate::optimizer;
use crate::parse;
use crate::types::MAX_CAPTURE_GROUPS;
use core::iter::FusedIterator;

#[cfg(feature = "utf16")]
use crate::{
    classicalbacktrack::MatchAttempter,
    indexing::{InputIndexer, Ucs2Input, Utf16Input},
};

use crate::util::to_char_sat;

#[cfg(not(feature = "std"))]
use alloc::{
    boxed::Box,
    string::{String, ToString},
    sync::Arc,
    vec::Vec,
};
use core::{fmt, str::FromStr};
#[cfg(feature = "std")]
use std::sync::Arc;

pub use parse::Error;

/// Flags used to control regex parsing.
/// The default flags are case-sensitive, not-multiline, and optimizing.
#[derive(Debug, Copy, Clone, Default)]
pub struct Flags {
    /// If set, make the regex case-insensitive.
    /// Equivalent to the 'i' flag in JavaScript.
    pub icase: bool,

    /// If set, ^ and $ match at line separators, not just the input boundaries.
    /// Equivalent to the 'm' flag in JavaScript.
    pub multiline: bool,

    /// If set, . matches at line separators as well as any other character.
    /// Equivalent to the 's' flag in JavaScript.
    pub dot_all: bool,

    /// If set, disable regex IR passes.
    pub no_opt: bool,

    /// If set, the regex is interpreted as a Unicode regex.
    /// Equivalent to the 'u' flag in JavaScript.
    pub unicode: bool,

    /// If set, the regex is interpreted as a UnicodeSets regex.
    /// Equivalent to the 'v' flag in JavaScript.
    pub unicode_sets: bool,
}

impl Flags {
    /// HasEitherUnicodeFlag (22.2.1): `v` selects a different GRAMMAR from `u`,
    /// but the same CHARACTER MODEL — code points, and simple case folding for
    /// Canonicalize. Everything about case therefore asks this, never
    /// `unicode` alone, or `/[k]/vi` would miss U+212A the way a legacy
    /// pattern is supposed to.
    #[inline]
    pub fn unicode_mode(&self) -> bool {
        self.unicode || self.unicode_sets
    }

    /// Construct a Flags from a Unicode codepoints iterator, using JavaScript field names.
    /// 'i' means to ignore case, 'm' means multiline, 'u' means unicode.
    /// Note the 'g' flag implies a stateful regex and is not supported.
    /// Other flags are not implemented and are ignored.
    #[inline]
    pub fn new<T: Iterator<Item = u32>>(chars: T) -> Self {
        let mut result = Self::default();
        for c in chars {
            match to_char_sat(c) {
                'm' => {
                    result.multiline = true;
                }
                'i' => {
                    result.icase = true;
                }
                's' => {
                    result.dot_all = true;
                }
                'u' => {
                    result.unicode = true;
                }
                'v' => {
                    result.unicode_sets = true;
                }
                _ => {
                    // Silently skip unsupported flags.
                }
            }
        }
        result
    }
}

impl From<&str> for Flags {
    /// Construct a Flags from a string, using JavaScript field names.
    ///
    /// See also: [`Flags::new`].
    #[inline]
    fn from(s: &str) -> Self {
        Self::new(s.chars().map(u32::from))
    }
}

impl fmt::Display for Flags {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.multiline {
            f.write_str("m")?;
        }
        if self.icase {
            f.write_str("i")?;
        }
        if self.dot_all {
            f.write_str("s")?;
        }
        if self.unicode {
            f.write_str("u")?;
        }
        Ok(())
    }
}

/// Range is used to express the extent of a match, as indexes into the input
/// string.
pub type Range = core::ops::Range<usize>;

/// Callback used by allocation-free drained ASCII scans.
pub type ScanSink<'a> = dyn FnMut(Range, &[Option<Range>]) + 'a;

/// Hard ceilings for one regex search/iterator.
///
/// `max_steps` counts classical bytecode instructions, backtrack operations,
/// and the element work hidden inside optimized one-character loops,
/// backreferences, and capture materialisation. `max_backtrack_bytes` caps
/// all simultaneously-live classical-executor scratch: loop/capture state,
/// explicit backtrack stacks, lookaround copies, and scan buffers.
/// `max_memory_bytes` caps that scratch plus capture buffers retained by
/// emitted matches across a global iterator.
/// These limits are enforced only when the `bounded-backtracking` feature is
/// enabled; the ordinary engine remains byte-for-byte unmetered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchLimits {
    pub max_steps: u64,
    pub max_backtrack_bytes: usize,
    pub max_memory_bytes: usize,
}

impl MatchLimits {
    /// The conservative ceilings used by the untrusted-code profile.
    ///
    /// Sixteen million work units permits a full 1 MiB `/./g` scan with ample
    /// headroom while stopping exponential failure promptly. Internal scratch
    /// is capped at 256 KiB and cumulative emitted-capture storage at 16 MiB;
    /// both are independent of compiled-program storage, which callers account
    /// separately.
    pub const SANDBOX: Self = Self {
        max_steps: 16 * 1024 * 1024,
        max_backtrack_bytes: 256 * 1024,
        max_memory_bytes: 16 * 1024 * 1024,
    };

    pub const UNLIMITED: Self = Self {
        max_steps: u64::MAX,
        max_backtrack_bytes: usize::MAX,
        max_memory_bytes: usize::MAX,
    };
}

/// A ceiling on the program one compile builds, checked while it is built.
///
/// A caller that refuses programs over some size after compiling them can
/// pass that size here instead, and the emitter stops as soon as the program
/// outgrows it. The count is a lower bound of [`Regex::resident_bytes`], so a
/// program the caller's own check would accept is never refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompileLimits {
    pub max_program_bytes: usize,
}

impl CompileLimits {
    pub const UNLIMITED: Self = Self {
        max_program_bytes: usize::MAX,
    };
}

/// Why a compile under [`CompileLimits`] failed.
#[derive(Debug, Clone)]
pub enum CompileError {
    /// The pattern is not a valid regular expression, or exceeds one of the
    /// parser's limits.
    Syntax(Error),
    /// The program would retain more than `max_program_bytes`. It was not
    /// finished, and nothing of it is kept.
    ProgramTooLarge,
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            CompileError::Syntax(error) => error.fmt(f),
            CompileError::ProgramTooLarge => f.write_str("Regular expression program is too large"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for CompileError {}

impl From<Error> for CompileError {
    fn from(error: Error) -> Self {
        CompileError::Syntax(error)
    }
}

impl CompileError {
    fn from_emit(error: emit::EmitError) -> Self {
        match error {
            emit::EmitError::ProgramTooLarge => CompileError::ProgramTooLarge,
            // The parser's message for the same limit.
            emit::EmitError::TooManyLoops => CompileError::Syntax(Error {
                text: "Loop count limit exceeded".into(),
            }),
        }
    }

    /// The error an unlimited compile reports.
    fn into_error(self) -> Error {
        match self {
            CompileError::Syntax(error) => error,
            CompileError::ProgramTooLarge => Error {
                text: CompileError::ProgramTooLarge.to_string(),
            },
        }
    }
}

/// The first hard regex-execution ceiling crossed by a search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchLimitError {
    Steps,
    BacktrackMemory,
}

/// Meter result for a regex iterator or drained scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchUsage {
    pub steps: u64,
    pub exhaustion: Option<MatchLimitError>,
}

impl MatchUsage {
    pub const UNMETERED: Self = Self {
        steps: 0,
        exhaustion: None,
    };
}

/// Result of a bounded drained scan. Exhaustion is structurally separate from
/// normal subject completion, so a caller cannot mistake a stopped search for
/// an ordinary `exhausted = true` answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitedScanResult {
    pub completion: Result<bool, MatchLimitError>,
    pub steps: u64,
}

impl LimitedScanResult {
    #[inline]
    pub fn match_usage(self) -> MatchUsage {
        MatchUsage {
            steps: self.steps,
            exhaustion: self.completion.err(),
        }
    }
}

/// An iterator type which yields `Match`es found in a string.
pub type Matches<'r, 't> = exec::Matches<backends::DefaultExecutor<'r, 't>>;

/// Explicitly-metered classical iterator. Available only in builds that opt
/// into hard backtracking ceilings.
#[cfg(feature = "bounded-backtracking")]
pub type LimitedMatches<'r, 't> =
    exec::Matches<classicalbacktrack::BacktrackExecutor<'r, indexing::Utf8Input<'t>>>;

#[cfg(feature = "bounded-backtracking")]
pub type LimitedAsciiMatches<'r, 't> =
    exec::Matches<classicalbacktrack::BacktrackExecutor<'r, indexing::AsciiInput<'t>>>;

/// An iterator type which yields `Match`es found in a string, supporting ASCII
/// only.
#[cfg(feature = "linear-ascii")]
pub type AsciiMatches<'r, 't> = crate::linear::AsciiMatches<'r, 't>;
#[cfg(not(feature = "linear-ascii"))]
pub type AsciiMatches<'r, 't> = exec::Matches<backends::DefaultAsciiExecutor<'r, 't>>;

/// An executor plan available for ASCII-only subjects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegexPlan {
    /// The complete ECMAScript backtracking executor.
    Classical,
    /// The bounded linear-time executor for the conservative regular subset.
    LinearAscii,
}

/// Why a pattern was not admitted to the bounded ASCII executor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegexFallbackReason {
    BackendUnavailable,
    NonAsciiPattern,
    UnicodeSets,
    PatternTooLarge,
    Backreference,
    Lookaround,
    UnsupportedEscape,
    UnsupportedClassSyntax,
    UnsupportedGroup,
    MultilineAnchor,
    CaptureResetSemantics,
    CaptureRepetitionSemantics,
    BackendRejected,
    CaptureLayoutMismatch,
}

/// A Match represents a portion of a string which was found to match a Regex.
#[derive(Debug, Clone)]
pub struct Match {
    /// The total range of the match. Note this may be empty, if the regex
    /// matched an empty string.
    pub range: Range,

    /// The list of captures. This has length equal to the number of capturing
    /// groups in the regex. For each capture, if the value is None, that group
    /// did not match (for example, it was in a not-taken branch of an
    /// alternation). If the value is Some, the group did match with the
    /// enclosed range.
    pub captures: Vec<Option<Range>>,

    // A list of capture group names. This is either:
    //   - Empty, if there were no named capture groups.
    //   - A list of names with length `captures.len()`, corresponding to the
    //     capture group names in order. Groups without names have an empty string.
    pub(crate) group_names: Option<Arc<[Box<str>]>>,
}

#[cfg(feature = "linear-ascii")]
pub(crate) fn clone_group_names(group_names: &Option<Arc<[Box<str>]>>) -> Option<Arc<[Box<str>]>> {
    group_names.clone()
}

impl Match {
    /// Access a group by index, using the convention of Python's group()
    /// function. Index 0 is the total match, index 1 is the first capture
    /// group.
    #[inline]
    pub fn group(&self, idx: usize) -> Option<Range> {
        if idx == 0 {
            Some(self.range.clone())
        } else if idx <= self.captures.len() {
            self.captures[idx - 1].clone()
        } else {
            None
        }
    }

    /// Access a named group by name.
    #[inline]
    pub fn named_group(&self, name: &str) -> Option<Range> {
        // Empty strings are used as sentinels to indicate unnamed group.
        if name.is_empty() {
            return None;
        }
        let pos = self
            .group_names
            .as_deref()?
            .iter()
            .position(|s| s.as_ref() == name)?;
        self.captures[pos].clone()
    }

    /// Return an iterator over the named groups of a Match.
    #[inline]
    pub fn named_groups(&self) -> NamedGroups<'_> {
        NamedGroups::new(self)
    }

    /// Returns the range over the starting and ending byte offsets of the match in the haystack.
    ///
    /// This is a convenience function to work around
    /// the fact that Range does not support Copy.
    #[inline]
    pub fn range(&self) -> Range {
        self.range.clone()
    }

    /// Returns the starting byte offset of the match in the haystack.
    #[inline]
    pub fn start(&self) -> usize {
        self.range.start
    }

    /// Returns the ending byte offset of the match in the haystack.
    #[inline]
    pub fn end(&self) -> usize {
        self.range.end
    }

    /// Returns the matched text as a string slice.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use regress::Regex;
    ///
    /// let re = Regex::new(r"\d+").unwrap();
    /// let text = "Price: $123";
    /// let m = re.find(text).unwrap();
    /// assert_eq!(m.as_str(text), "123");
    /// ```
    #[inline]
    pub fn as_str<'t>(&self, text: &'t str) -> &'t str {
        &text[self.range()]
    }

    /// Return an iterator over a Match. The first returned value is the total
    /// match, and subsequent values represent the capture groups.
    #[inline]
    pub fn groups(&self) -> Groups<'_> {
        Groups::new(self)
    }

    /// PATCH (see VENDORED.md): assemble a `Match` from a drained scan's raw
    /// ranges (`Regex::scan_ascii`). Only correct for patterns WITHOUT named
    /// capture groups — the assembled match carries no group names, so
    /// `named_group`/`named_groups` see none.
    #[inline]
    pub fn from_scan_parts(range: Range, captures: Vec<Option<Range>>) -> Self {
        Match {
            range,
            captures,
            group_names: None,
        }
    }
}

/// An iterator over the capture groups of a [`Match`]
///
/// This struct is created by the [`groups`] method on [`Match`].
///
/// [`Match`]: ../struct.Match.html
/// [`groups`]: ../struct.Match.html#method.groups
#[derive(Clone)]
pub struct Groups<'m> {
    mat: &'m Match,

    // The next group index to return, where 0 references the total match.
    next_group_idx: usize,

    // The maximum group index to return, with a +1 for the implicit total match.
    // For example, in a regex with 1 capture group, this will be 2.
    max: usize,
}

impl<'m> Groups<'m> {
    #[inline]
    fn new(mat: &'m Match) -> Self {
        Self {
            mat,
            next_group_idx: 0,
            max: mat.captures.len() + 1, // +1 for the total match
        }
    }
}

impl Iterator for Groups<'_> {
    type Item = Option<Range>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let i = self.next_group_idx;
        if i < self.max {
            self.next_group_idx += 1;
            Some(self.mat.group(i))
        } else {
            None
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let size = self.max.saturating_sub(self.next_group_idx);
        (size, Some(size))
    }
}

impl<'m> ExactSizeIterator for Groups<'m> {}
impl<'m> FusedIterator for Groups<'m> {}

/// An iterator over the named capture groups of a [`Match`]
///
/// This struct is created by the [`named_groups`] method on [`Match`].
///
/// [`Match`]: ../struct.Match.html
/// [`named_groups`]: ../struct.Match.html#method.named_groups
#[derive(Clone)]
pub struct NamedGroups<'m> {
    mat: &'m Match,

    // The next group name index to return.
    // Note unlike `Groups` this does NOT include the implicit total match.
    // That is, group 0 is the first capture group, NOT the total match.
    next_group_idx: usize,
}

impl<'m> NamedGroups<'m> {
    #[inline]
    fn new(mat: &'m Match) -> Self {
        Self {
            mat,
            next_group_idx: 0,
        }
    }
}

impl<'m> Iterator for NamedGroups<'m> {
    type Item = (&'m str, Option<Range>);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        // Increment next_group_idx until we find a non-empty name that we haven't seen yet.
        let group_names = self.mat.group_names.as_deref().unwrap_or_default();
        debug_assert!(self.next_group_idx <= group_names.len());
        let end = group_names.len();

        loop {
            let mut idx = self.next_group_idx;
            // Skip empty names
            while idx < end && group_names[idx].is_empty() {
                idx += 1;
            }
            if idx == end {
                return None;
            }

            let name = group_names[idx].as_ref();

            // Check if we've already returned this name (by looking backwards)
            let already_seen = group_names[..idx].iter().any(|n| n.as_ref() == name);

            if already_seen {
                // Skip this duplicate and continue to next
                self.next_group_idx = idx + 1;
                continue;
            }

            // This is the first occurrence of this name. Find the best range value.
            // Prefer a Some value over None when there are duplicate names.
            let mut best_range = self.mat.captures[idx].clone();
            for (check_idx, check_name) in group_names.iter().enumerate().take(end).skip(idx + 1) {
                if check_name.as_ref() == name {
                    // Found a duplicate name. Prefer a Some value over None.
                    if best_range.is_none() && self.mat.captures[check_idx].is_some() {
                        best_range = self.mat.captures[check_idx].clone();
                        break; // Stop once we find a Some value
                    }
                }
            }

            self.next_group_idx = idx + 1;
            return Some((name, best_range));
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let group_names = self.mat.group_names.as_deref().unwrap_or_default();
        let size = group_names[self.next_group_idx..]
            .iter()
            .filter(|s| !s.is_empty())
            .count();

        (size, Some(size))
    }
}

impl<'m> ExactSizeIterator for NamedGroups<'m> {}
impl<'m> FusedIterator for NamedGroups<'m> {}

/// A Regex is the compiled version of a pattern.
#[derive(Debug, Clone)]
pub struct Regex {
    cr: CompiledRegex,
    #[cfg(feature = "linear-ascii")]
    linear_candidate: crate::linear::LinearCandidate,
    #[cfg(feature = "linear-ascii")]
    linear_ascii: crate::linear::LinearPlan,
}

impl From<CompiledRegex> for Regex {
    fn from(cr: CompiledRegex) -> Self {
        Self {
            cr,
            #[cfg(feature = "linear-ascii")]
            linear_candidate: crate::linear::LinearCandidate::Fallback(
                RegexFallbackReason::BackendUnavailable,
            ),
            #[cfg(feature = "linear-ascii")]
            linear_ascii: Default::default(),
        }
    }
}

impl Regex {
    /// Approximate bytes retained by this compiled regular expression.
    ///
    /// This is capacity-based and includes nested instruction, character-set,
    /// group-name, start-predicate, and enabled lazy execution-tier allocations.
    /// It deliberately excludes transient parse/optimisation storage, which has
    /// been dropped by the time this method can be called.
    pub fn resident_bytes(&self) -> usize {
        let bytes = core::mem::size_of::<Self>().saturating_add(self.cr.resident_bytes());
        #[cfg(feature = "linear-ascii")]
        let bytes = bytes.saturating_add(crate::linear::resident_bytes(
            &self.linear_candidate,
            &self.linear_ascii,
        ));
        bytes
    }

    /// Construct a regex by parsing `pattern` using the default flags.
    /// An Error may be returned if the syntax is invalid.
    /// Note that this is rather expensive; prefer to cache a Regex which is
    /// intended to be used more than once.
    #[inline]
    pub fn new(pattern: &str) -> Result<Regex, Error> {
        Self::with_flags(pattern, Flags::default())
    }

    /// Construct a regex by parsing `pattern` with `flags`.
    /// An Error may be returned if the syntax is invalid.
    //
    /// Note it is preferable to cache a Regex which is intended to be used more
    /// than once, as the parse may be expensive. For example:
    #[inline]
    pub fn with_flags<F>(pattern: &str, flags: F) -> Result<Regex, Error>
    where
        F: Into<Flags>,
    {
        Self::from_unicode(pattern.chars().map(u32::from), flags)
    }

    /// Parse-only validation of a regex pattern and flags (skipping optimization,
    /// start-predicate construction, and bytecode emission).
    pub fn validate_unicode<I, F>(pattern: I, flags: F) -> Result<(), Error>
    where
        I: Iterator<Item = u32> + Clone,
        F: Into<Flags>,
    {
        let flags = flags.into();
        parse::try_parse(pattern, flags).map(|_| ())
    }

    /// Construct a regex by parsing `pattern` with `flags`, where
    /// `pattern` is an iterator of `u32` Unicode codepoints.
    /// An Error may be returned if the syntax is invalid.
    /// This allows parsing regular expressions from exotic strings in
    /// other encodings, such as UTF-16 or UTF-32.
    pub fn from_unicode<I, F>(pattern: I, flags: F) -> Result<Regex, Error>
    where
        I: Iterator<Item = u32> + Clone,
        F: Into<Flags>,
    {
        Self::from_unicode_with_limits(pattern, flags, CompileLimits::UNLIMITED)
            .map_err(CompileError::into_error)
    }

    /// PATCH (see FORK.md): [`Self::from_unicode`], stopping as soon as the
    /// program outgrows `limits`.
    pub fn from_unicode_with_limits<I, F>(
        pattern: I,
        flags: F,
        limits: CompileLimits,
    ) -> Result<Regex, CompileError>
    where
        I: Iterator<Item = u32> + Clone,
        F: Into<Flags>,
    {
        let flags = flags.into();
        #[cfg(feature = "linear-ascii")]
        let linear_candidate = crate::linear::collect_candidate(pattern.clone(), flags);
        let mut ire = parse::try_parse(pattern, flags)?;
        if !flags.no_opt {
            optimizer::optimize(&mut ire);
        }
        let cr = emit::emit_limited(&ire, limits.max_program_bytes)
            .map_err(CompileError::from_emit)?;
        Ok(Regex {
            cr,
            #[cfg(feature = "linear-ascii")]
            linear_candidate,
            #[cfg(feature = "linear-ascii")]
            linear_ascii: Default::default(),
        })
    }

    /// PATCH (see VENDORED.md): like `from_unicode`, but additionally runs the
    /// byte-literal optimization passes (literal `ByteSeq` instructions and
    /// byte-set start predicates), which the `utf16` feature otherwise
    /// disables. The resulting `Regex` matches correctly ONLY against
    /// byte-element inputs (`find_from` over `&str` / `find_from_ascii`) —
    /// never use it with `find_from_utf16` / `find_from_ucs2`.
    pub fn from_unicode_byteopt<I, F>(pattern: I, flags: F) -> Result<Regex, Error>
    where
        I: Iterator<Item = u32> + Clone,
        F: Into<Flags>,
    {
        Self::from_unicode_byteopt_with_limits(pattern, flags, CompileLimits::UNLIMITED)
            .map_err(CompileError::into_error)
    }

    /// PATCH (see FORK.md): [`Self::from_unicode_byteopt`], stopping as soon
    /// as the program outgrows `limits`.
    pub fn from_unicode_byteopt_with_limits<I, F>(
        pattern: I,
        flags: F,
        limits: CompileLimits,
    ) -> Result<Regex, CompileError>
    where
        I: Iterator<Item = u32> + Clone,
        F: Into<Flags>,
    {
        let flags = flags.into();
        #[cfg(feature = "linear-ascii")]
        let linear_candidate = crate::linear::collect_candidate(pattern.clone(), flags);
        let mut ire = parse::try_parse(pattern, flags)?;
        // Plan against the parser IR, before mandatory loop iterations are
        // unrolled. This preserves the exact P + one-required-loop-byte proof.
        let suffix_start = crate::suffix_start::derive(&ire);
        if !flags.no_opt {
            optimizer::optimize_bytes(&mut ire);
        }
        let mut cr = emit::emit_limited(&ire, limits.max_program_bytes)
            .map_err(CompileError::from_emit)?;
        cr.suffix_start = suffix_start;
        Ok(Regex {
            cr,
            #[cfg(feature = "linear-ascii")]
            linear_candidate,
            #[cfg(feature = "linear-ascii")]
            linear_ascii: Default::default(),
        })
    }

    /// Test/debug hook for the local ASCII start-prefilter mechanism.
    #[doc(hidden)]
    pub fn __rx_suffix_start_kind(&self) -> Option<&'static str> {
        self.cr.suffix_start.as_ref().map(|plan| plan.kind())
    }

    /// Return the executor available for ASCII-only subjects.
    ///
    /// This reports availability, not the environment-selected executor.
    #[inline]
    pub fn ascii_plan(&self) -> RegexPlan {
        #[cfg(feature = "linear-ascii")]
        if crate::linear::resolve_candidate(&self.linear_candidate, &self.cr, &self.linear_ascii)
            .is_ok()
        {
            return RegexPlan::LinearAscii;
        }
        RegexPlan::Classical
    }

    /// Return the stable classifier reason when the ASCII tier is unavailable.
    #[inline]
    pub fn ascii_fallback_reason(&self) -> Option<RegexFallbackReason> {
        #[cfg(feature = "linear-ascii")]
        {
            crate::linear::resolve_candidate(&self.linear_candidate, &self.cr, &self.linear_ascii)
                .err()
        }
        #[cfg(not(feature = "linear-ascii"))]
        {
            Some(RegexFallbackReason::BackendUnavailable)
        }
    }

    /// Whether `ZIPP_REGEX_TIER=auto` selects the available ASCII plan.
    #[inline]
    pub fn ascii_auto_eligible(&self) -> bool {
        #[cfg(feature = "linear-ascii")]
        {
            crate::linear::resolve_candidate(&self.linear_candidate, &self.cr, &self.linear_ascii)
                .is_ok_and(crate::linear::auto_eligible)
        }
        #[cfg(not(feature = "linear-ascii"))]
        {
            false
        }
    }

    /// Searches `text` to find the first match.
    #[inline]
    pub fn find(&self, text: &str) -> Option<Match> {
        self.find_iter(text).next()
    }

    /// Searches `text`, returning an iterator over non-overlapping matches.
    /// Note that the resulting Iterator borrows both the regex `'r` and the
    /// input string as `'t`.
    #[inline]
    pub fn find_iter<'r, 't>(&'r self, text: &'t str) -> Matches<'r, 't> {
        self.find_from(text, 0)
    }

    /// Returns an iterator for matches found in 'text' starting at byte index
    /// `start`. Note this may be different from passing a sliced `text` in
    /// the case of lookbehind assertions.
    /// Example:
    ///
    ///  ```rust
    ///   use regress::Regex;
    ///   let text = "xyxy";
    ///   let re = Regex::new(r"(?<=x)y").unwrap();
    ///   let t1 = re.find(&text[1..]).unwrap().range();
    ///   assert!(t1 == (2..3));
    ///   let t2 = re.find_from(text, 1).next().unwrap().range();
    ///   assert!(t2 == (1..2));
    ///   ```
    #[inline]
    pub fn find_from<'r, 't>(&'r self, text: &'t str, start: usize) -> Matches<'r, 't> {
        backends::find(self, text, start)
    }

    /// Classical search with caller-selected hard work and backtrack-storage
    /// ceilings. Inspect [`exec::Matches::match_usage`] after iteration; a
    /// limit is distinct from an ordinary no-match result.
    #[cfg(feature = "bounded-backtracking")]
    pub fn find_from_with_limits<'r, 't>(
        &'r self,
        text: &'t str,
        start: usize,
        limits: MatchLimits,
    ) -> LimitedMatches<'r, 't> {
        exec::Matches::new(
            classicalbacktrack::BacktrackExecutor::<indexing::Utf8Input<'t>>::with_limits(
                &self.cr, text, limits,
            ),
            start,
        )
    }

    /// Searches `text` to find the first match.
    /// The input text is expected to be ascii-only: only ASCII case-folding is
    /// supported.
    #[inline]
    pub fn find_ascii(&self, text: &str) -> Option<Match> {
        self.find_iter_ascii(text).next()
    }

    /// Searches `text`, returning an iterator over non-overlapping matches.
    /// The input text is expected to be ascii-only: only ASCII case-folding is
    /// supported.
    #[inline]
    pub fn find_iter_ascii<'r, 't>(&'r self, text: &'t str) -> AsciiMatches<'r, 't> {
        self.find_from_ascii(text, 0)
    }

    /// Returns an iterator for matches found in 'text' starting at byte index
    /// `start`.
    #[inline]
    pub fn find_from_ascii<'r, 't>(&'r self, text: &'t str, start: usize) -> AsciiMatches<'r, 't> {
        #[cfg(feature = "linear-ascii")]
        {
            crate::linear::AsciiMatches::new(
                &self.cr,
                &self.linear_candidate,
                &self.linear_ascii,
                text,
                start,
            )
        }
        #[cfg(not(feature = "linear-ascii"))]
        {
            backends::find(self, text, start)
        }
    }

    /// Earliest start to pass to the bounded ASCII matcher. A rejection
    /// costs zero matcher steps and no backtracking storage. Keep the
    /// original offset for suffix searches and approximate multi-literal
    /// candidates, whose exact attempts depend on the search window.
    #[cfg(feature = "bounded-backtracking")]
    pub fn ascii_attempt_start(&self, text: &[u8], start: usize, sticky: bool) -> Option<usize> {
        use crate::bytesearch::ByteSearcher;
        let tail = text.get(start..)?;
        let pred = &self.cr.start_pred;
        if sticky {
            return pred.matches_at(text, start).then_some(start);
        }
        if self.cr.suffix_start.is_some() {
            return Some(start);
        }
        #[cfg(not(feature = "compact-utf16"))]
        if matches!(pred, crate::insn::StartPredicate::MultiLiteral(_)) {
            return Some(start);
        }
        pred.find_in(tail).map(|offset| start + offset)
    }

    /// ASCII-element variant of [`Self::find_from_with_limits`]. This always
    /// selects the complete classical executor, never the optional linear
    /// tier, so work accounting has one stable unit.
    #[cfg(feature = "bounded-backtracking")]
    pub fn find_from_ascii_with_limits<'r, 't>(
        &'r self,
        text: &'t str,
        start: usize,
        limits: MatchLimits,
    ) -> LimitedAsciiMatches<'r, 't> {
        exec::Matches::new(
            classicalbacktrack::BacktrackExecutor::<indexing::AsciiInput<'t>>::with_limits(
                &self.cr, text, limits,
            ),
            start,
        )
    }

    /// PATCH (FORK.md B9): one match attempt anchored at byte offset `start`
    /// of an ASCII-only `text` — the ECMAScript sticky (`y`) semantics. The
    /// result, when present, starts exactly at `start`. A failed attempt costs
    /// only that attempt; `find_from_ascii(text, start).next()` followed by a
    /// start filter first tried every later position. Always the classical
    /// executor (never the optional linear tier).
    pub fn match_at_ascii(&self, text: &str, start: usize) -> Option<Match> {
        if !self.cr.start_pred.matches_at(text.as_bytes(), start) {
            return None;
        }
        <classicalbacktrack::BacktrackExecutor<'_, indexing::AsciiInput<'_>> as exec::Executor<
            '_,
            '_,
        >>::new(&self.cr, text)
        .match_at(start)
    }

    /// Only offset 0 can start a match: the pattern opens with a
    /// start-of-input assertion that no flag turns into a line start.
    #[inline]
    pub fn start_anchored(&self) -> bool {
        matches!(self.cr.start_pred, crate::insn::StartPredicate::StartAnchored)
    }

    /// PATCH (see asciirun.rs): when the answer of a search over an ASCII
    /// stretch of a text is the text's own.
    #[cfg(all(feature = "utf16", feature = "rx-jit"))]
    #[inline]
    pub fn ascii_run(&self) -> crate::asciirun::AsciiRun {
        self.cr.ascii_run
    }

    /// ONE attempt of the compiled program at byte `start` of an all-ASCII
    /// subject, for a caller that knows one attempt decides its search: a
    /// sticky match, or offset 0 of a [`Regex::start_anchored`] pattern.
    /// Returns the match end, [`Regex::ATTEMPT_MISS`], or
    /// [`Regex::ATTEMPT_DECLINED`] with `spans` as it was: no native program
    /// serves this regex here (not compiled yet, another engine's to run,
    /// the backtrack cap), and [`Regex::find_first_ascii_caps`] decides. On a
    /// match capture `g` is `spans[2g..2g + 2]`, `u32::MAX` twice for a
    /// group that took no part; the subject is shorter than `u32::MAX`.
    ///
    /// What it leaves out of that entry is the road to the program, not any
    /// of its answer: the start predicate, the `Option<Range>` per group,
    /// and three calls that each returned a struct through memory.
    ///
    /// A start-anchored pattern whose matches all begin with one of a known
    /// set of characters is decided here, in the caller, when the subject's
    /// byte at `start` is not one of them: half the calls of a validator
    /// like `/^-?[0-9]+$/` over mixed tokens, which each entered the program
    /// to fail on its first instruction.
    #[cfg(not(feature = "bounded-backtracking"))]
    #[inline(always)]
    pub fn attempt_ascii_spans(&self, bytes: &[u8], start: usize, spans: &mut [u32]) -> u64 {
        if let Some(first) = &self.cr.anchored_first {
            if let Some(&b) = bytes.get(start) {
                let word = if b < 64 { first[0] } else { first[1] };
                if b < 128 && (word >> (b & 63)) & 1 == 0 {
                    return Self::ATTEMPT_MISS;
                }
            }
        }
        self.attempt_ascii_spans_run(bytes, start, spans)
    }

    /// [`Regex::attempt_ascii_spans`] past the first-character test.
    #[cfg(not(feature = "bounded-backtracking"))]
    #[inline]
    fn attempt_ascii_spans_run(&self, bytes: &[u8], start: usize, spans: &mut [u32]) -> u64 {
        let ngroups = self.cr.groups as usize;
        if start > bytes.len()
            || spans.len() < 2 * ngroups
            || bytes.len() >= u32::MAX as usize
            || (ngroups == 0 && self.cr.ascii_fast.is_some())
        {
            return Self::ATTEMPT_DECLINED;
        }
        #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
        if !crate::classicalbacktrack::rxstats::enabled() {
            // Compiled already, most calls: one load, where `acquire` is a
            // call that goes on to count towards the compile.
            let code = match self.cr.rxjit.acquire_if_compiled() {
                Some(code) => Some(code),
                None => self.cr.rxjit.acquire(&self.cr),
            };
            if let Some(code) = code {
                // The start predicate is a necessary condition at any
                // offset: the attempt it rules out is not made.
                if !self.cr.start_pred.matches_at(bytes, start) {
                    return Self::ATTEMPT_MISS;
                }
                return crate::rxjit::attempt_spans(code, bytes, start, spans);
            }
        }
        Self::ATTEMPT_DECLINED
    }

    /// The first match at or after byte `start` of an all-ASCII subject,
    /// by the compiled program's own scan loop: `start << 32 | end` of the
    /// match with capture `g` in `spans[2g..2g + 2]` as
    /// [`Regex::attempt_ascii_spans`] leaves it, [`Regex::ATTEMPT_MISS`], or
    /// [`Regex::ATTEMPT_DECLINED`] for every search that is not exactly
    /// that loop's (no native program yet, a start plan or a literal set
    /// that names the candidates, an anchored pattern, the backtrack cap):
    /// [`Regex::find_first_ascii_caps`] decides those, and answers the same
    /// for the ones served here.
    #[cfg(not(feature = "bounded-backtracking"))]
    #[inline]
    pub fn scan_ascii_spans(&self, bytes: &[u8], start: usize, spans: &mut [u32]) -> u64 {
        let ngroups = self.cr.groups as usize;
        if start > bytes.len()
            || spans.len() < 2 * ngroups
            || bytes.len() >= u32::MAX as usize
            || (ngroups == 0 && self.cr.ascii_fast.is_some())
            || self.cr.suffix_start.is_some()
        {
            return Self::ATTEMPT_DECLINED;
        }
        #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
        {
            use crate::insn::StartPredicate;
            let scans = match &self.cr.start_pred {
                StartPredicate::StartAnchored => false,
                #[cfg(not(feature = "compact-utf16"))]
                StartPredicate::StartAnchoredMultiLit(_) | StartPredicate::MultiLiteral(_) => false,
                _ => true,
            };
            if scans && crate::rxjit::session_enabled() && !crate::classicalbacktrack::rxstats::enabled() {
                if let Some(code) = self.cr.rxjit.acquire_if_compiled() {
                    if let Some(found) = crate::rxjit::scan_spans(code, bytes, start, spans) {
                        return found;
                    }
                }
            }
        }
        Self::ATTEMPT_DECLINED
    }

    /// [`Regex::attempt_ascii_spans`]: the attempt found no match.
    pub const ATTEMPT_MISS: u64 = u64::MAX;
    /// [`Regex::attempt_ascii_spans`]: not served; ask the general entry.
    pub const ATTEMPT_DECLINED: u64 = u64::MAX - 1;

    /// Zero-allocation first-match span + capture group ranges for ASCII subjects
    /// (`capture_count() <= caps.len()`). Runs `AsciiFast` (0-capture) or compiled
    /// `rxjit` directly into `caps` with zero `BacktrackExecutor`, `Vec<GroupData>`,
    /// or `Vec<Option<Range>>` heap allocations. Leaves `caps` untouched on miss.
    #[cfg(not(feature = "bounded-backtracking"))]
    pub fn find_first_ascii_caps(
        &self,
        text: &str,
        start: usize,
        sticky: bool,
        caps: &mut [Option<Range>],
    ) -> Option<Range> {
        #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
        use crate::bytesearch::ByteSearcher;
        use crate::insn::StartPredicate;
        let ngroups = self.cr.groups as usize;
        debug_assert!(ngroups <= caps.len());
        let bytes = text.as_bytes();
        if start > bytes.len() {
            return None;
        }
        if ngroups == 0 {
            if let Some(af) = &self.cr.ascii_fast {
                return af.find_first(bytes, start, sticky);
            }
        }
        #[allow(unused_mut)]
        let mut search_start = start;
        if sticky {
            if !self.cr.start_pred.matches_at(bytes, start) {
                return None;
            }
            #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
            if !crate::classicalbacktrack::rxstats::enabled() {
                if let Some(code) = self.cr.rxjit.acquire(&self.cr) {
                    let dst = &mut caps[..ngroups];
                    match crate::rxjit::run_attempt(code, bytes, start, |g, s, e| {
                        dst[g] =
                            (s != u64::MAX && e != u64::MAX).then_some(s as usize..e as usize);
                    }) {
                        crate::rxjit::Outcome::Match { end, .. } => return Some(start..end),
                        crate::rxjit::Outcome::NoMatch { .. } => return None,
                        crate::rxjit::Outcome::Bail => {}
                    }
                }
            }
            let m = self.match_at_ascii(text, start)?;
            for (dst, src) in caps[..ngroups].iter_mut().zip(m.captures) {
                *dst = src;
            }
            return Some(m.range);
        }

        #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
        if let Some(plan) = self.cr.suffix_start.as_ref() {
            if crate::rxjit::session_enabled() && !crate::classicalbacktrack::rxstats::enabled() {
                if let Some(code) = self.cr.rxjit.acquire_if_compiled() {
                    let dst = &mut caps[..ngroups];
                    let res = crate::rxjit::with_session(code, bytes, |sess| {
                        let mut cur = start;
                        loop {
                            match plan.next_candidate(bytes, cur) {
                                crate::suffix_start::ByteSuffixSearch::Found {
                                    candidate,
                                    fail_resume,
                                } => match sess.attempt(candidate, |g, s, e| {
                                    dst[g] = (s != u64::MAX && e != u64::MAX)
                                        .then_some(s as usize..e as usize);
                                }) {
                                    crate::rxjit::Outcome::Match { end, .. } => {
                                        return Ok(Some(candidate..end));
                                    }
                                    crate::rxjit::Outcome::NoMatch { .. } => {
                                        cur = fail_resume;
                                    }
                                    crate::rxjit::Outcome::Bail => return Err(candidate),
                                },
                                crate::suffix_start::ByteSuffixSearch::Exhausted => {
                                    return Ok(None);
                                }
                                crate::suffix_start::ByteSuffixSearch::Fallback => {
                                    return Err(cur);
                                }
                            }
                        }
                    });
                    match res {
                        Ok(found) => return found,
                        Err(cand) => search_start = cand,
                    }
                }
            }
        }

        match &self.cr.start_pred {
            StartPredicate::StartAnchored => {
                if start != 0 {
                    return None;
                }
                #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
                if !crate::classicalbacktrack::rxstats::enabled() {
                    if let Some(code) = self.cr.rxjit.acquire(&self.cr) {
                        let dst = &mut caps[..ngroups];
                        match crate::rxjit::run_attempt(code, bytes, 0, |g, s, e| {
                            dst[g] =
                                (s != u64::MAX && e != u64::MAX).then_some(s as usize..e as usize);
                        }) {
                            crate::rxjit::Outcome::Match { end, .. } => return Some(0..end),
                            crate::rxjit::Outcome::NoMatch { .. } => return None,
                            crate::rxjit::Outcome::Bail => {}
                        }
                    }
                }
            }
            #[cfg(not(feature = "compact-utf16"))]
            StartPredicate::StartAnchoredMultiLit(dfa) => {
                if start != 0 || !dfa.matches_at(bytes, 0) {
                    return None;
                }
                #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
                if !crate::classicalbacktrack::rxstats::enabled() {
                    if let Some(code) = self.cr.rxjit.acquire(&self.cr) {
                        let dst = &mut caps[..ngroups];
                        match crate::rxjit::run_attempt(code, bytes, 0, |g, s, e| {
                            dst[g] =
                                (s != u64::MAX && e != u64::MAX).then_some(s as usize..e as usize);
                        }) {
                            crate::rxjit::Outcome::Match { end, .. } => return Some(0..end),
                            crate::rxjit::Outcome::NoMatch { .. } => return None,
                            crate::rxjit::Outcome::Bail => {}
                        }
                    }
                }
            }
            #[cfg(not(feature = "compact-utf16"))]
            StartPredicate::MultiLiteral(dfa) if self.cr.suffix_start.is_none() => {
                // Candidates, not proven starts: each gets an attempt.
                let rel = dfa.find_candidate(&bytes[start..])?;
                search_start = start + rel;
                #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
                if crate::rxjit::session_enabled()
                    && !crate::classicalbacktrack::rxstats::enabled()
                {
                    if let Some(code) = self.cr.rxjit.acquire(&self.cr) {
                        let dst = &mut caps[..ngroups];
                        let res = crate::rxjit::with_session(code, bytes, |sess| {
                            let mut cur = search_start;
                            loop {
                                match sess.attempt(cur, |g, s, e| {
                                    dst[g] = (s != u64::MAX && e != u64::MAX)
                                        .then_some(s as usize..e as usize);
                                }) {
                                    crate::rxjit::Outcome::Match { end, .. } => {
                                        return Ok(Some(cur..end));
                                    }
                                    crate::rxjit::Outcome::NoMatch { skip_hint } => {
                                        let next_min = cur + 1;
                                        let next = if skip_hint != u64::MAX
                                            && (skip_hint as usize) > next_min
                                        {
                                            skip_hint as usize
                                        } else {
                                            next_min
                                        };
                                        if next > bytes.len() {
                                            return Ok(None);
                                        }
                                        let Some(r2) = dfa.find_candidate(&bytes[next..]) else {
                                            return Ok(None);
                                        };
                                        cur = next + r2;
                                    }
                                    crate::rxjit::Outcome::Bail => return Err(cur),
                                }
                            }
                        });
                        match res {
                            Ok(found) => return found,
                            Err(cand) => search_start = cand,
                        }
                    }
                }
            }
            #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
            pred if self.cr.suffix_start.is_none() => {
                if crate::rxjit::session_enabled()
                    && !crate::classicalbacktrack::rxstats::enabled()
                {
                    if let Some(code) = self.cr.rxjit.acquire_if_compiled() {
                        let dst = &mut caps[..ngroups];
                        if code.has_scan_entry() {
                            match crate::rxjit::with_session(code, bytes, |sess| {
                                sess.scan_first(start, |g, s, e| {
                                    dst[g] = (s != u64::MAX && e != u64::MAX)
                                        .then_some(s as usize..e as usize);
                                })
                            }) {
                                crate::rxjit::ScanOutcome::Match { start: s, end: e } => {
                                    return Some(s..e);
                                }
                                crate::rxjit::ScanOutcome::NoMatch => return None,
                                crate::rxjit::ScanOutcome::BailAt(cand) => {
                                    search_start = cand;
                                }
                            }
                        } else {
                            let rel = pred.find_in(&bytes[start..])?;
                            search_start = start + rel;
                            let res = crate::rxjit::with_session(code, bytes, |sess| {
                                let mut cur = search_start;
                                loop {
                                    match sess.attempt(cur, |g, s, e| {
                                        dst[g] = (s != u64::MAX && e != u64::MAX)
                                            .then_some(s as usize..e as usize);
                                    }) {
                                        crate::rxjit::Outcome::Match { end, .. } => {
                                            return Ok(Some(cur..end));
                                        }
                                        crate::rxjit::Outcome::NoMatch { skip_hint } => {
                                            let next_min = cur + 1;
                                            let next = if skip_hint != u64::MAX
                                                && (skip_hint as usize) > next_min
                                            {
                                                skip_hint as usize
                                            } else {
                                                next_min
                                            };
                                            if next > bytes.len() {
                                                return Ok(None);
                                            }
                                            let Some(r2) = pred.find_in(&bytes[next..]) else {
                                                return Ok(None);
                                            };
                                            cur = next + r2;
                                        }
                                        crate::rxjit::Outcome::Bail => return Err(cur),
                                    }
                                }
                            });
                            match res {
                                Ok(found) => return found,
                                Err(cand) => search_start = cand,
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        let m = self.find_from_ascii(text, search_start).next()?;
        for (dst, src) in caps[..ngroups].iter_mut().zip(m.captures) {
            *dst = src;
        }
        Some(m.range)
    }

    /// Zero-allocation multi-match ASCII scanner starting at byte offset `start`,
    /// emitting at most `cap` matches while reusing ONE `rxjit::with_session` across
    /// all matches in `text`. Returns `true` if the subject was exhausted (no more
    /// matches remain), or `false` if stopped by `cap` or `on_match` returning `false`.
    #[cfg(not(feature = "bounded-backtracking"))]
    pub fn for_each_ascii_caps_from(
        &self,
        text: &str,
        start: usize,
        cap: usize,
        caps: &mut [Option<Range>],
        mut on_match: impl FnMut(Range, &[Option<Range>]) -> bool,
    ) -> bool {
        #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
        use crate::bytesearch::ByteSearcher;
        #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
        use crate::insn::StartPredicate;
        let ngroups = self.cr.groups as usize;
        debug_assert!(ngroups <= caps.len());
        if cap == 0 {
            return false;
        }
        let bytes = text.as_bytes();
        if start > bytes.len() {
            return true;
        }
        let mut emitted = 0usize;
        if ngroups == 0 {
            if let Some(af) = &self.cr.ascii_fast {
                return af.for_each(bytes, start, |r| {
                    let keep = on_match(r, &[]);
                    emitted += 1;
                    keep && emitted < cap
                });
            }
        }
        #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
        if let Some(plan) = self.cr.suffix_start.as_ref() {
            if crate::rxjit::session_enabled() && !crate::classicalbacktrack::rxstats::enabled() {
                if let Some(code) = self.cr.rxjit.acquire_if_compiled() {
                    let dst = &mut caps[..ngroups];
                    let res: Result<bool, usize> = crate::rxjit::with_session(code, bytes, |sess| {
                        let mut cur = start;
                        while cur <= bytes.len() {
                            match plan.next_candidate(bytes, cur) {
                                crate::suffix_start::ByteSuffixSearch::Found {
                                    candidate,
                                    fail_resume,
                                } => match sess.attempt(candidate, |g, s, e| {
                                    dst[g] = (s != u64::MAX && e != u64::MAX)
                                        .then_some(s as usize..e as usize);
                                }) {
                                    crate::rxjit::Outcome::Match { end, .. } => {
                                        let next_pos =
                                            if end > candidate { end } else { end + 1 };
                                        let keep = on_match(candidate..end, dst);
                                        emitted += 1;
                                        if !keep || emitted >= cap {
                                            return Ok(false);
                                        }
                                        cur = next_pos;
                                    }
                                    crate::rxjit::Outcome::NoMatch { .. } => {
                                        cur = fail_resume;
                                    }
                                    crate::rxjit::Outcome::Bail => return Err(candidate),
                                },
                                crate::suffix_start::ByteSuffixSearch::Exhausted => return Ok(true),
                                crate::suffix_start::ByteSuffixSearch::Fallback => {
                                    return Err(cur);
                                }
                            }
                        }
                        Ok(true)
                    });
                    match res {
                        Ok(exhausted) => return exhausted,
                        Err(resume_at) => {
                            for m in self.find_from_ascii(text, resume_at) {
                                for (d, s) in caps[..ngroups].iter_mut().zip(m.captures) {
                                    *d = s;
                                }
                                let keep = on_match(m.range, &caps[..ngroups]);
                                emitted += 1;
                                if !keep || emitted >= cap {
                                    return false;
                                }
                            }
                            return true;
                        }
                    }
                }
            }
        }
        #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
        if self.cr.suffix_start.is_none()
            && crate::rxjit::session_enabled()
            && !crate::classicalbacktrack::rxstats::enabled()
        {
            match &self.cr.start_pred {
                StartPredicate::StartAnchored => {
                    if start != 0 {
                        return true;
                    }
                    if let Some(code) = self.cr.rxjit.acquire(&self.cr) {
                        let dst = &mut caps[..ngroups];
                        match crate::rxjit::run_attempt(code, bytes, 0, |g, s, e| {
                            dst[g] =
                                (s != u64::MAX && e != u64::MAX).then_some(s as usize..e as usize);
                        }) {
                            crate::rxjit::Outcome::Match { end, .. } => {
                                let keep = on_match(0..end, dst);
                                emitted += 1;
                                return keep && emitted < cap;
                            }
                            crate::rxjit::Outcome::NoMatch { .. } => return true,
                            crate::rxjit::Outcome::Bail => {}
                        }
                    }
                }
                #[cfg(not(feature = "compact-utf16"))]
                StartPredicate::StartAnchoredMultiLit(dfa) => {
                    if start != 0 || !dfa.matches_at(bytes, 0) {
                        return true;
                    }
                    if let Some(code) = self.cr.rxjit.acquire(&self.cr) {
                        let dst = &mut caps[..ngroups];
                        match crate::rxjit::run_attempt(code, bytes, 0, |g, s, e| {
                            dst[g] =
                                (s != u64::MAX && e != u64::MAX).then_some(s as usize..e as usize);
                        }) {
                            crate::rxjit::Outcome::Match { end, .. } => {
                                let keep = on_match(0..end, dst);
                                emitted += 1;
                                return keep && emitted < cap;
                            }
                            crate::rxjit::Outcome::NoMatch { .. } => return true,
                            crate::rxjit::Outcome::Bail => {}
                        }
                    }
                }
                pred => {
                    if let Some(code) = self.cr.rxjit.acquire_if_compiled() {
                        let first_pos = if code.has_scan_entry() {
                            start
                        } else {
                            match pred.find_in(&bytes[start..]) {
                                Some(rel) => start + rel,
                                None => return true,
                            }
                        };
                        let dst = &mut caps[..ngroups];
                        let res: Result<bool, usize> =
                            crate::rxjit::with_session(code, bytes, |sess| {
                                let mut pos = first_pos;
                                if code.has_scan_entry() {
                                    while pos <= bytes.len() {
                                        match sess.scan_first(pos, |g, s, e| {
                                            dst[g] = (s != u64::MAX && e != u64::MAX)
                                                .then_some(s as usize..e as usize);
                                        }) {
                                            crate::rxjit::ScanOutcome::Match { start: s, end: e } => {
                                                let next_pos = if e > s { e } else { e + 1 };
                                                let keep = on_match(s..e, dst);
                                                emitted += 1;
                                                if !keep || emitted >= cap {
                                                    return Ok(false);
                                                }
                                                pos = next_pos;
                                            }
                                            crate::rxjit::ScanOutcome::NoMatch => return Ok(true),
                                            crate::rxjit::ScanOutcome::BailAt(cand) => {
                                                return Err(cand);
                                            }
                                        }
                                    }
                                    return Ok(true);
                                }
                                let mut cur = pos;
                                loop {
                                    loop {
                                        match sess.attempt(cur, |g, s, e| {
                                            dst[g] = (s != u64::MAX && e != u64::MAX)
                                                .then_some(s as usize..e as usize);
                                        }) {
                                            crate::rxjit::Outcome::Match { end, .. } => {
                                                let next_pos = if end > cur { end } else { end + 1 };
                                                let keep = on_match(cur..end, dst);
                                                emitted += 1;
                                                if !keep || emitted >= cap {
                                                    return Ok(false);
                                                }
                                                pos = next_pos;
                                                break;
                                            }
                                            crate::rxjit::Outcome::NoMatch { skip_hint } => {
                                                let next_min = cur + 1;
                                                let next = if skip_hint != u64::MAX
                                                    && (skip_hint as usize) > next_min
                                                {
                                                    skip_hint as usize
                                                } else {
                                                    next_min
                                                };
                                                if next > bytes.len() {
                                                    return Ok(true);
                                                }
                                                let Some(r2) = pred.find_in(&bytes[next..]) else {
                                                    return Ok(true);
                                                };
                                                cur = next + r2;
                                            }
                                            crate::rxjit::Outcome::Bail => return Err(cur),
                                        }
                                    }
                                    if pos > bytes.len() {
                                        return Ok(true);
                                    }
                                    let Some(rel) = pred.find_in(&bytes[pos..]) else {
                                        return Ok(true);
                                    };
                                    cur = pos + rel;
                                }
                            });
                        match res {
                            Ok(exhausted) => return exhausted,
                            Err(resume_at) => {
                                for m in self.find_from_ascii(text, resume_at) {
                                    for (d, s) in caps[..ngroups].iter_mut().zip(m.captures) {
                                        *d = s;
                                    }
                                    let keep = on_match(m.range, &caps[..ngroups]);
                                    emitted += 1;
                                    if !keep || emitted >= cap {
                                        return false;
                                    }
                                }
                                return true;
                            }
                        }
                    }
                }
            }
        }
        for m in self.find_from_ascii(text, start) {
            for (d, s) in caps[..ngroups].iter_mut().zip(m.captures) {
                *d = s;
            }
            let keep = on_match(m.range, &caps[..ngroups]);
            emitted += 1;
            if !keep || emitted >= cap {
                return false;
            }
        }
        true
    }

    /// Zero-allocation multi-match ASCII scanner (`global == true` visits all
    /// non-overlapping matches; `global == false` visits at most the first)
    /// reusing ONE `rxjit::with_session` across all matches in `text`.
    /// Stops early if `on_match` returns `false`.
    #[cfg(not(feature = "bounded-backtracking"))]
    #[inline]
    pub fn for_each_ascii_caps(
        &self,
        text: &str,
        global: bool,
        caps: &mut [Option<Range>],
        mut on_match: impl FnMut(Range, &[Option<Range>]) -> bool,
    ) {
        if !global {
            let ngroups = self.cr.groups as usize;
            debug_assert!(ngroups <= caps.len());
            if let Some(r) = self.find_first_ascii_caps(text, 0, false, &mut caps[..ngroups]) {
                let _ = on_match(r, &caps[..ngroups]);
            }
            return;
        }
        let _ = self.for_each_ascii_caps_from(text, 0, usize::MAX, caps, on_match);
    }

    /// Zero-allocation first-match span for ASCII subjects when the caller does
    /// not need capture groups (e.g. `capture_count() == 0`). Bypasses `Match`
    /// and `BacktrackExecutor` construction for `AsciiFast`, `StartAnchored`,
    /// `MultiLiteral`, `ByteSeq`, and compiled `rxjit` patterns.
    #[cfg(not(feature = "bounded-backtracking"))]
    #[inline]
    pub fn find_first_ascii_range(&self, text: &str, start: usize, sticky: bool) -> Option<Range> {
        if self.cr.groups == 0 {
            return self.find_first_ascii_caps(text, start, sticky, &mut []);
        }
        let mut scratch = [const { None }; 8];
        if (self.cr.groups as usize) <= scratch.len() {
            return self.find_first_ascii_caps(text, start, sticky, &mut scratch);
        }
        if sticky {
            self.match_at_ascii(text, start).map(|m| m.range)
        } else {
            self.find_from_ascii(text, start).next().map(|m| m.range)
        }
    }

    /// Metered form of [`Self::match_at_ascii`]; the usage report is the same
    /// one the limited iterators expose.
    #[cfg(feature = "bounded-backtracking")]
    pub fn match_at_ascii_with_limits(
        &self,
        text: &str,
        start: usize,
        limits: MatchLimits,
    ) -> (Option<Match>, MatchUsage) {
        self.find_first_ascii_with_limits(text, start, true, limits)
    }

    /// A single bounded search over an ASCII subject. Sticky searches make
    /// one attempt at the supplied position.
    #[cfg(feature = "bounded-backtracking")]
    pub fn find_first_ascii_with_limits(
        &self,
        text: &str,
        start: usize,
        sticky: bool,
        limits: MatchLimits,
    ) -> (Option<Match>, MatchUsage) {
        if sticky && !self.cr.start_pred.matches_at(text.as_bytes(), start) {
            return (None, MatchUsage::UNMETERED);
        }
        classicalbacktrack::BacktrackExecutor::<indexing::AsciiInput<'_>>::with_limits(
            &self.cr, text, limits,
        )
        .first_with_usage(start, sticky)
    }

    /// Search an ASCII-only subject with an explicit executor plan.
    ///
    /// This bypasses `ZIPP_REGEX_TIER` and is intended for differential
    /// validation and controlled performance experiments.
    #[cfg(feature = "linear-ascii")]
    #[inline]
    pub fn find_from_ascii_with_plan<'r, 't>(
        &'r self,
        text: &'t str,
        start: usize,
        plan: RegexPlan,
    ) -> AsciiMatches<'r, 't> {
        crate::linear::AsciiMatches::new_for_plan(
            &self.cr,
            &self.linear_candidate,
            &self.linear_ascii,
            text,
            start,
            plan,
        )
    }

    /// PATCH (see VENDORED.md): drained multi-match ASCII scan for the fused
    /// matchAll batch. Runs the classical backtracker over `text` from byte
    /// offset `start` exactly as `find_from_ascii` would drive it match by
    /// match — same attempt sequence, same advance — but with ONE executor
    /// (and, under rx-jit, one scan session) serving up to `cap` matches; per
    /// hit `sink` receives the match range plus the raw capture-group ranges
    /// and no `Match` is allocated. Returns true when the subject is
    /// exhausted (no match exists past the last emitted one), false when the
    /// scan stopped at `cap` hits. The input text is expected to be
    /// ascii-only, as for `find_from_ascii`. This legacy boolean form remains
    /// unmetered so resource exhaustion cannot masquerade as completion; a
    /// bounded caller must use `scan_ascii_with_limits`, whose result
    /// distinguishes all three outcomes.
    pub fn scan_ascii(
        &self,
        text: &str,
        start: usize,
        cap: usize,
        sink: &mut ScanSink<'_>,
    ) -> bool {
        #[cfg(not(feature = "bounded-backtracking"))]
        {
            #[cfg(feature = "std")]
            let stats_on = crate::classicalbacktrack::rxstats::enabled();
            #[cfg(not(feature = "std"))]
            let stats_on = false;
            if !stats_on && (self.cr.groups as usize) <= 8 {
                let mut caps: [Option<Range>; 8] = [const { None }; 8];
                let ngroups = self.cr.groups as usize;
                return self.for_each_ascii_caps_from(
                    text,
                    start,
                    cap,
                    &mut caps[..ngroups],
                    |mr, c| {
                        sink(mr, c);
                        true
                    },
                );
            }
        }
        crate::classicalbacktrack::scan_ascii_drain(&self.cr, text, start, cap, sink)
    }

    /// Drained ASCII scan with the same hard ceilings and meter report as the
    /// limited iterators.
    #[cfg(feature = "bounded-backtracking")]
    pub fn scan_ascii_with_limits(
        &self,
        text: &str,
        start: usize,
        cap: usize,
        limits: MatchLimits,
        sink: &mut ScanSink<'_>,
    ) -> LimitedScanResult {
        crate::classicalbacktrack::scan_ascii_drain_with_limits(
            &self.cr, text, start, cap, limits, sink,
        )
    }

    /// PATCH (see VENDORED.md): whether the pattern has named capture groups.
    /// (`scan_ascii`'s consumers cannot rebuild a named-groups object from
    /// bare ranges, so such patterns stay off the drained path.)
    #[inline]
    pub fn has_named_groups(&self) -> bool {
        self.cr.group_names.is_some()
    }

    /// Raw per-capture-group names in capture index order (empty string for
    /// unnamed groups), or `None` if the pattern has no named capture groups.
    #[inline]
    pub fn group_names(&self) -> Option<&[Box<str>]> {
        self.cr.group_names.as_deref()
    }

    /// Number of numbered capture groups in the compiled program. This is a
    /// structural property of the pattern and is used by allocation-free
    /// consumers to prove an indexed capture is an own result element before
    /// they start an otherwise non-replayable drain.
    #[inline]
    pub fn capture_count(&self) -> usize {
        self.cr.groups as usize
    }

    /// Check if this non-unicode regex can ONLY match pure ASCII bytes (`< 0x80`).
    ///
    /// By ES262 §22.2.2.8.2, in non-unicode mode (`!u && !v`), ASCII code units
    /// and non-ASCII code units never case-fold into each other. On a well-formed
    /// UTF-8 subject, every ASCII unit is a single byte `< 0x80` and every
    /// non-ASCII code point consists solely of bytes `>= 0x80`. Therefore, when
    /// every consuming instruction rejects all bytes `>= 0x80`, executing the
    /// byte-optimized ASCII twin directly on the UTF-8 byte slice yields the
    /// exact same matches (and ASCII slices) without decoding to UTF-16.
    ///
    /// Returns:
    /// - `None` if the regex can match non-ASCII characters (or uses `/u`/`/v`
    ///   or multiline anchors/lookarounds).
    /// - `Some(false)` if unconditionally ASCII-only on any well-formed UTF-8 subject.
    /// - `Some(true)` if ASCII-only provided the subject contains no non-ASCII
    ///   ECMAScript whitespace (`\u00A0`, `\u1680`, `\u2000..=\u200A`, `\u2028`,
    ///   `\u2029`, `\u202F`, `\u205F`, `\u3000`, `\uFEFF`).
    pub fn ascii_only_non_unicode(&self) -> Option<bool> {
        use crate::insn::Insn;
        if self.cr.flags.unicode_mode() {
            return None;
        }
        let is_non_ascii_es_ws = |cp: u32| {
            matches!(
                cp,
                0x00A0
                    | 0x1680
                    | 0x2000..=0x200A
                    | 0x2028
                    | 0x2029
                    | 0x202F
                    | 0x205F
                    | 0x3000
                    | 0xFEFF
            )
        };
        let mut needs_no_nonascii_ws = false;
        for insn in &self.cr.insns {
            match insn {
                Insn::Goal
                | Insn::JustFail
                | Insn::Jump { .. }
                | Insn::Alt { .. }
                | Insn::BeginCaptureGroup(_)
                | Insn::EndCaptureGroup(_)
                | Insn::ResetCaptureGroup(_)
                | Insn::Loop1CharBody { .. }
                | Insn::EnterLoop(_)
                | Insn::LoopAgain { .. }
                | Insn::BackRef { .. }
                | Insn::BackRefMulti { .. }
                | Insn::WordBoundary { .. }
                | Insn::AsciiBracket(_) => {}
                Insn::StartOfLine { multiline: false }
                | Insn::EndOfLine { multiline: false } => {}
                &Insn::Char(c) | &Insn::CharICase(c) => {
                    if c >= 0x80 {
                        return None;
                    }
                }
                Insn::CharSet(chars) => {
                    if chars.iter().any(|&c| c >= 0x80) {
                        return None;
                    }
                }
                Insn::ByteSeq(seq) => {
                    if !seq.bytes().is_ascii() {
                        return None;
                    }
                }
                Insn::ByteSet2(set) => {
                    if !set.0.is_ascii() {
                        return None;
                    }
                }
                Insn::ByteSet3(set) => {
                    if !set.0.is_ascii() {
                        return None;
                    }
                }
                Insn::ByteSet4(set) => {
                    if !set.0.is_ascii() {
                        return None;
                    }
                }
                &Insn::Bracket(idx) => {
                    let bc = &self.cr.brackets[idx];
                    if bc.invert {
                        return None;
                    }
                    for iv in bc.cps.intervals() {
                        if iv.last >= 0x80 {
                            let start = iv.first.max(0x80);
                            if iv.last - start > 16 {
                                return None;
                            }
                            for cp in start..=iv.last {
                                if !is_non_ascii_es_ws(cp) {
                                    return None;
                                }
                            }
                            needs_no_nonascii_ws = true;
                        }
                    }
                }
                _ => return None,
            }
        }
        // Reject patterns that can match the empty string (e.g. `/a*/`, `/\b/`),
        // because an empty match on UTF-8 bytes could fire at a multi-byte UTF-8
        // continuation byte (0x80..0xBF) that has no UTF-16 boundary equivalent.
        let insns = &self.cr.insns;
        let n = insns.len();
        if n == 0 || n > 512 {
            return None;
        }
        let mut visited = [false; 512];
        let mut stack = [0usize; 64];
        let mut sp = 1usize;
        stack[0] = 0;
        visited[0] = true;
        while sp > 0 {
            sp -= 1;
            let pc = stack[sp];
            let Some(insn) = insns.get(pc) else {
                return None;
            };
            let mut push = |target: usize| -> bool {
                if target >= n {
                    return false;
                }
                if !visited[target] {
                    if sp >= stack.len() {
                        return false;
                    }
                    visited[target] = true;
                    stack[sp] = target;
                    sp += 1;
                }
                true
            };
            match insn {
                Insn::Goal => return None,
                Insn::JustFail
                | Insn::Char(_)
                | Insn::CharICase(_)
                | Insn::CharSet(_)
                | Insn::ByteSeq(_)
                | Insn::ByteSet2(_)
                | Insn::ByteSet3(_)
                | Insn::ByteSet4(_)
                | Insn::Bracket(_)
                | Insn::AsciiBracket(_) => {}
                Insn::Loop1CharBody { min_iters, .. } => {
                    if *min_iters == 0 && !push(pc + 2) {
                        return None;
                    }
                }
                Insn::EnterLoop(lf) => {
                    if !push(pc + 1) {
                        return None;
                    }
                    if lf.min_iters == 0 && !push(lf.exit as usize) {
                        return None;
                    }
                }
                Insn::LoopAgain { begin } => {
                    if let Some(Insn::EnterLoop(lf)) = insns.get(*begin as usize) {
                        if !push(lf.exit as usize) {
                            return None;
                        }
                    } else {
                        return None;
                    }
                }
                Insn::Jump { target } => {
                    if !push(*target as usize) {
                        return None;
                    }
                }
                Insn::Alt { secondary } => {
                    if !push(pc + 1) || !push(*secondary as usize) {
                        return None;
                    }
                }
                Insn::BeginCaptureGroup(_)
                | Insn::EndCaptureGroup(_)
                | Insn::ResetCaptureGroup(_)
                | Insn::WordBoundary { .. }
                | Insn::StartOfLine { .. }
                | Insn::EndOfLine { .. }
                | Insn::BackRef { .. }
                | Insn::BackRefMulti { .. } => {
                    if !push(pc + 1) {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        Some(needs_no_nonascii_ws)
    }

    /// If this compiled regex matches one fixed, case-sensitive, surrogate-free
    /// literal string (no captures, loops, anchors, or assertions), returns
    /// that exact UTF-8 string.
    pub fn pure_literal(&self) -> Option<String> {
        if self.cr.flags.icase || self.cr.groups != 0 || self.cr.loops != 0 {
            return None;
        }
        let mut out = String::new();
        let mut saw_goal = false;
        for insn in &self.cr.insns {
            if saw_goal {
                return None;
            }
            match insn {
                &crate::insn::Insn::Char(c) => {
                    let ch = char::from_u32(c)?;
                    out.push(ch);
                }
                crate::insn::Insn::ByteSeq(seq) => {
                    let s = core::str::from_utf8(seq.bytes()).ok()?;
                    out.push_str(s);
                }
                crate::insn::Insn::Goal => saw_goal = true,
                _ => return None,
            }
        }
        saw_goal.then_some(out)
    }

    /// PATCH (test hook, see rxjit.rs): whether this regex's JIT slot holds
    /// compiled native code. Per-instance, so the differential harness can
    /// assert compile-threshold behavior without racing on global counters.
    #[cfg(all(feature = "rx-jit", target_arch = "x86_64"))]
    #[doc(hidden)]
    pub fn __rxjit_is_compiled(&self) -> bool {
        self.cr.rxjit.is_compiled()
    }

    /// Returns an iterator for matches found in 'text' starting at index `start`.
    #[cfg(feature = "utf16")]
    pub fn find_from_utf16<'r, 't>(
        &'r self,
        text: &'t [u16],
        start: usize,
    ) -> exec::Matches<super::classicalbacktrack::BacktrackExecutor<'r, indexing::Utf16Input<'t>>>
    {
        let input = Utf16Input::new(text, self.cr.flags.unicode_mode());
        exec::Matches::new(
            super::classicalbacktrack::BacktrackExecutor::new(
                input,
                MatchAttempter::new(&self.cr, input.left_end()),
            ),
            start,
        )
    }

    #[cfg(all(feature = "utf16", feature = "bounded-backtracking"))]
    pub fn find_from_utf16_with_limits<'r, 't>(
        &'r self,
        text: &'t [u16],
        start: usize,
        limits: MatchLimits,
    ) -> exec::Matches<super::classicalbacktrack::BacktrackExecutor<'r, indexing::Utf16Input<'t>>>
    {
        let input = Utf16Input::new(text, self.cr.flags.unicode_mode());
        exec::Matches::new(
            super::classicalbacktrack::BacktrackExecutor::new_with_limits(input, &self.cr, limits),
            start,
        )
    }

    /// Returns an iterator for matches found in 'text' starting at index `start`.
    #[cfg(feature = "utf16")]
    pub fn find_from_ucs2<'r, 't>(
        &'r self,
        text: &'t [u16],
        start: usize,
    ) -> exec::Matches<super::classicalbacktrack::BacktrackExecutor<'r, indexing::Ucs2Input<'t>>>
    {
        let input = Ucs2Input::from_code_units(text, self.cr.flags.unicode_mode());
        exec::Matches::new(
            super::classicalbacktrack::BacktrackExecutor::new(
                input,
                MatchAttempter::new(&self.cr, input.left_end()),
            ),
            start,
        )
    }

    #[cfg(all(feature = "utf16", feature = "bounded-backtracking"))]
    pub fn find_from_ucs2_with_limits<'r, 't>(
        &'r self,
        text: &'t [u16],
        start: usize,
        limits: MatchLimits,
    ) -> exec::Matches<super::classicalbacktrack::BacktrackExecutor<'r, indexing::Ucs2Input<'t>>>
    {
        let input = Ucs2Input::from_code_units(text, self.cr.flags.unicode_mode());
        exec::Matches::new(
            super::classicalbacktrack::BacktrackExecutor::new_with_limits(input, &self.cr, limits),
            start,
        )
    }

    /// PATCH (see startpredicate.rs `UnitFilter`): whether a match can begin
    /// at code unit `start`. A sticky lexer tries several patterns at each
    /// position and most fail on their first element; this answers those
    /// before an executor (and its loop, group and backtrack vectors) exists.
    /// A pattern with a filter consumes at least one element, so the end of
    /// the text answers no as well.
    #[cfg(feature = "utf16")]
    #[inline(always)]
    fn unit_may_start(&self, text: &[u16], start: usize) -> bool {
        match &self.cr.unit_start {
            Some(f) => text.get(start).is_some_and(|&u| f.contains(u)),
            None => true,
        }
    }

    /// PATCH (FORK.md B9): one match attempt anchored at code-unit index
    /// `start`, code-point elements — the sticky counterpart of
    /// [`Self::find_from_utf16`]. `start` should be a code-point boundary: the
    /// caller maps a `lastIndex` inside a surrogate pair to the pair's start.
    #[cfg(feature = "utf16")]
    pub fn match_at_utf16(&self, text: &[u16], start: usize) -> Option<Match> {
        if !self.unit_may_start(text, start) {
            return None;
        }
        let input = Utf16Input::new(text, self.cr.flags.unicode_mode());
        classicalbacktrack::BacktrackExecutor::new(
            input,
            MatchAttempter::new(&self.cr, input.left_end()),
        )
        .match_at(start)
    }

    #[cfg(all(feature = "utf16", feature = "bounded-backtracking"))]
    pub fn match_at_utf16_with_limits(
        &self,
        text: &[u16],
        start: usize,
        limits: MatchLimits,
    ) -> (Option<Match>, MatchUsage) {
        self.find_first_units_with_limits(text, start, true, true, limits)
    }

    /// One UTF-16 search, reusing bounded scratch between calls on
    /// this thread. Match offsets and the supplied start are code units.
    #[cfg(all(feature = "utf16", feature = "rx-jit"))]
    pub fn find_first_units(
        &self,
        text: &[u16],
        start: usize,
        unicode: bool,
        sticky: bool,
    ) -> Option<Match> {
        #[cfg(feature = "bounded-backtracking")]
        {
            self.find_first_units_with_limits(text, start, unicode, sticky, MatchLimits::SANDBOX).0
        }
        #[cfg(not(feature = "bounded-backtracking"))]
        {
            if sticky && !self.unit_may_start(text, start) {
                return None;
            }
            let mode = self.cr.flags.unicode_mode();
            if unicode {
                classicalbacktrack::first_units(Utf16Input::new(text, mode), &self.cr, start, sticky, None)
            } else {
                let input = Ucs2Input::from_code_units(text, mode);
                classicalbacktrack::first_units(input, &self.cr, start, sticky, None)
            }
        }
    }

    /// Like [`Self::find_first_units`], with UTF-16 capture ranges written to
    /// the first [`Self::capture_count`] slots of `caps`. Leaves the buffer
    /// untouched on a miss. Panics if it has too few slots.
    #[cfg(all(feature = "utf16", feature = "rx-jit"))]
    pub fn find_first_units_caps(
        &self,
        text: &[u16],
        start: usize,
        unicode: bool,
        sticky: bool,
        caps: &mut [Option<Range>],
    ) -> Option<Range> {
        let caps = &mut caps[..self.capture_count()];
        #[cfg(feature = "bounded-backtracking")]
        {
            // Preserve the sandbox's existing result-storage charges.
            let m = self.find_first_units(text, start, unicode, sticky)?;
            caps.clone_from_slice(&m.captures);
            Some(m.range)
        }
        #[cfg(not(feature = "bounded-backtracking"))]
        {
            if sticky && !self.unit_may_start(text, start) {
                return None;
            }
            let mode = self.cr.flags.unicode_mode();
            let m = if unicode {
                let input = Utf16Input::new(text, mode);
                classicalbacktrack::first_units(input, &self.cr, start, sticky, Some(caps))
            } else {
                let input = Ucs2Input::from_code_units(text, mode);
                classicalbacktrack::first_units(input, &self.cr, start, sticky, Some(caps))
            };
            m.map(|m| m.range)
        }
    }

    /// A single bounded search over UTF-16, treating surrogate pairs as
    /// one code point in Unicode mode and as separate units otherwise.
    #[cfg(all(feature = "bounded-backtracking", feature = "utf16"))]
    pub fn find_first_units_with_limits(
        &self,
        text: &[u16],
        start: usize,
        unicode: bool,
        sticky: bool,
        limits: MatchLimits,
    ) -> (Option<Match>, MatchUsage) {
        if sticky && !self.unit_may_start(text, start) {
            return (None, MatchUsage::UNMETERED);
        }
        let mode = self.cr.flags.unicode_mode();
        if unicode {
            let input = Utf16Input::new(text, mode);
            classicalbacktrack::BacktrackExecutor::new_with_limits(input, &self.cr, limits)
                .first_with_usage(start, sticky)
        } else {
            let input = Ucs2Input::from_code_units(text, mode);
            classicalbacktrack::BacktrackExecutor::new_with_limits(input, &self.cr, limits)
                .first_with_usage(start, sticky)
        }
    }

    /// PATCH (FORK.md B9): one match attempt anchored at code-unit index
    /// `start`, code-unit elements — the sticky counterpart of
    /// [`Self::find_from_ucs2`].
    #[cfg(feature = "utf16")]
    pub fn match_at_ucs2(&self, text: &[u16], start: usize) -> Option<Match> {
        if !self.unit_may_start(text, start) {
            return None;
        }
        let input = Ucs2Input::from_code_units(text, self.cr.flags.unicode_mode());
        classicalbacktrack::BacktrackExecutor::new(
            input,
            MatchAttempter::new(&self.cr, input.left_end()),
        )
        .match_at(start)
    }

    #[cfg(all(feature = "utf16", feature = "bounded-backtracking"))]
    pub fn match_at_ucs2_with_limits(
        &self,
        text: &[u16],
        start: usize,
        limits: MatchLimits,
    ) -> (Option<Match>, MatchUsage) {
        self.find_first_units_with_limits(text, start, false, true, limits)
    }

    /// Replaces the first match of the regex in `text` with the replacement string.
    ///
    /// The replacement string may contain capture group references in the form `$1`, `$2`, etc.,
    /// where `$1` refers to the first capture group, `$2` to the second, and so on.
    /// `$0` refers to the entire match. Use `$$` to insert a literal `$`.
    ///
    /// If no match is found, the original text is returned unchanged.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use regress::Regex;
    ///
    /// let re = Regex::new(r"(\w+)\s+(\w+)").unwrap();
    /// let result = re.replace("hello world", "$2 $1");
    /// assert_eq!(result, "world hello");
    ///
    /// let re = Regex::new(r"(\d{4})-(\d{2})-(\d{2})").unwrap();
    /// let result = re.replace("2023-12-25", "$2/$3/$1");
    /// assert_eq!(result, "12/25/2023");
    /// ```
    pub fn replace(&self, text: &str, replacement: &str) -> String {
        match self.find(text) {
            Some(m) => {
                let mut result = String::with_capacity(text.len());
                result.push_str(&text[..m.start()]);
                self.expand_replacement(&m, text, replacement, &mut result);
                result.push_str(&text[m.end()..]);
                result
            }
            None => text.to_string(),
        }
    }

    /// Replaces all matches of the regex in `text` with the replacement string.
    ///
    /// The replacement string may contain capture group references in the form `$1`, `$2`, etc.,
    /// where `$1` refers to the first capture group, `$2` to the second, and so on.
    /// `$0` refers to the entire match. Use `$$` to insert a literal `$`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use regress::Regex;
    ///
    /// let re = Regex::new(r"(\w+)\s+(\w+)").unwrap();
    /// let result = re.replace_all("hello world foo bar", "$2-$1");
    /// assert_eq!(result, "world-hello bar-foo");
    ///
    /// let re = Regex::new(r"\b(\w)(\w+)").unwrap();
    /// let result = re.replace_all("hello world", "$1.$2");
    /// assert_eq!(result, "h.ello w.orld");
    /// ```
    pub fn replace_all(&self, text: &str, replacement: &str) -> String {
        let mut result = String::with_capacity(text.len());
        let mut last_end = 0;

        for m in self.find_iter(text) {
            result.push_str(&text[last_end..m.start()]);
            self.expand_replacement(&m, text, replacement, &mut result);
            last_end = m.end();
        }

        result.push_str(&text[last_end..]);
        result
    }

    /// Replaces the first match of the regex in `text` using a closure.
    ///
    /// The closure receives a `&Match` and should return the replacement string.
    /// This is useful for dynamic replacements that depend on the match details.
    ///
    /// If no match is found, the original text is returned unchanged.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use regress::Regex;
    ///
    /// let re = Regex::new(r"\d+").unwrap();
    /// let text = "Price: $123";
    /// let result = re.replace_with(text, |m| {
    ///     let num: i32 = m.as_str(text).parse().unwrap();
    ///     format!("{}", num * 2)
    /// });
    /// assert_eq!(result, "Price: $246");
    /// ```
    pub fn replace_with<F>(&self, text: &str, replacement: F) -> String
    where
        F: FnOnce(&Match) -> String,
    {
        match self.find(text) {
            Some(m) => {
                let mut result = String::with_capacity(text.len());
                result.push_str(&text[..m.start()]);
                result.push_str(&replacement(&m));
                result.push_str(&text[m.end()..]);
                result
            }
            None => text.to_string(),
        }
    }

    /// Replaces all matches of the regex in `text` using a closure.
    ///
    /// The closure receives a `&Match` and should return the replacement string.
    /// This is useful for dynamic replacements that depend on the match details.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use regress::Regex;
    ///
    /// let re = Regex::new(r"\d+").unwrap();
    /// let text = "Items: 5, 10, 15";
    /// let result = re.replace_all_with(text, |m| {
    ///     let num: i32 = m.as_str(text).parse().unwrap();
    ///     format!("[{}]", num * 10)
    /// });
    /// assert_eq!(result, "Items: [50], [100], [150]");
    /// ```
    pub fn replace_all_with<F>(&self, text: &str, replacement: F) -> String
    where
        F: Fn(&Match) -> String,
    {
        let mut result = String::with_capacity(text.len());
        let mut last_end = 0;

        for m in self.find_iter(text) {
            result.push_str(&text[last_end..m.start()]);
            result.push_str(&replacement(&m));
            last_end = m.end();
        }

        result.push_str(&text[last_end..]);
        result
    }

    /// Helper method to expand replacement strings with capture group substitutions.
    fn expand_replacement(&self, m: &Match, text: &str, replacement: &str, output: &mut String) {
        let mut chars = replacement.chars().peekable();

        while let Some(ch) = chars.next() {
            if ch == '$' {
                match chars.peek() {
                    Some('$') => {
                        // $$ -> literal $
                        chars.next();
                        output.push('$');
                    }
                    Some(&digit) if digit.is_ascii_digit() => {
                        // Parse the group number
                        let mut group_num = 0;
                        while let Some(&digit) = chars.peek() {
                            if digit.is_ascii_digit() {
                                chars.next();
                                group_num = group_num * 10 + (digit as u32 - '0' as u32) as usize;
                                // Limit to reasonable group numbers to avoid overflow
                                if group_num > MAX_CAPTURE_GROUPS {
                                    break;
                                }
                            } else {
                                break;
                            }
                        }

                        // Get the matched text for this group
                        if let Some(range) = m.group(group_num) {
                            output.push_str(&text[range]);
                        }
                        // If group doesn't exist or didn't match, add nothing
                    }
                    Some('{') => {
                        // Handle ${name} syntax for named groups
                        chars.next(); // consume '{'
                        let mut name = String::new();
                        let mut found_closing_brace = false;

                        for ch in chars.by_ref() {
                            if ch == '}' {
                                found_closing_brace = true;
                                break;
                            }
                            name.push(ch);
                        }

                        if found_closing_brace {
                            if let Some(range) = m.named_group(&name) {
                                output.push_str(&text[range]);
                            }
                        } else {
                            // Malformed ${...}, treat as literal
                            output.push_str("${");
                            output.push_str(&name);
                        }
                    }
                    _ => {
                        // Just a $ at end or followed by non-digit
                        output.push('$');
                    }
                }
            } else {
                output.push(ch);
            }
        }
    }
}

impl FromStr for Regex {
    type Err = Error;

    /// Attempts to parse a string into a regular expression
    #[inline]
    fn from_str(s: &str) -> Result<Self, Error> {
        Self::new(s)
    }
}

// Pattern trait implementation for str::find, str::contains, etc.
#[cfg(feature = "pattern")]
mod pattern_impl {
    use super::*;
    use core::str::pattern::{Pattern, ReverseSearcher, SearchStep, Searcher};

    /// A searcher for a regex pattern.
    pub struct RegexSearcher<'r, 't> {
        haystack: &'t str,
        regex: &'r Regex,
        current_pos: usize,
        done: bool,
        // For reverse searching
        reverse_pos: usize,
        reverse_done: bool,
    }

    impl<'r, 't> RegexSearcher<'r, 't> {
        fn new(regex: &'r Regex, haystack: &'t str) -> Self {
            Self {
                haystack,
                regex,
                current_pos: 0,
                done: false,
                reverse_pos: haystack.len(),
                reverse_done: false,
            }
        }

        fn find_last_match_before(&self, pos: usize) -> Option<super::Match> {
            // Find all matches up to the given position and return the last one
            let mut last_match = None;
            for m in self.regex.find_from(self.haystack, 0) {
                if m.end() <= pos {
                    last_match = Some(m);
                } else {
                    break;
                }
            }
            last_match
        }
    }

    unsafe impl<'r, 't> Searcher<'t> for RegexSearcher<'r, 't> {
        fn haystack(&self) -> &'t str {
            self.haystack
        }

        fn next(&mut self) -> SearchStep {
            if self.done {
                return SearchStep::Done;
            }

            // Try to find the next match starting from current position
            if let Some(m) = self.regex.find_from(self.haystack, self.current_pos).next() {
                let match_start = m.start();
                let match_end = m.end();

                // Handle any gap between current position and match start
                if self.current_pos < match_start {
                    let reject_end = match_start;
                    let reject_start = self.current_pos;
                    self.current_pos = match_start;
                    return SearchStep::Reject(reject_start, reject_end);
                }

                // Return the match
                self.current_pos = match_end;

                // Handle zero-width matches to avoid infinite loops
                if match_start == match_end {
                    // For zero-width matches, we need to advance at least one byte
                    // to avoid infinite loops
                    if match_end < self.haystack.len() {
                        // Find the next character boundary
                        let mut next_pos = match_end + 1;
                        while next_pos < self.haystack.len()
                            && !self.haystack.is_char_boundary(next_pos)
                        {
                            next_pos += 1;
                        }
                        self.current_pos = next_pos;
                    } else {
                        // We're at the end of the string
                        self.done = true;
                    }
                }

                SearchStep::Match(match_start, match_end)
            } else {
                // No more matches, reject remaining text if any
                if self.current_pos < self.haystack.len() {
                    let reject_start = self.current_pos;
                    let reject_end = self.haystack.len();
                    self.current_pos = self.haystack.len();
                    self.done = true;
                    SearchStep::Reject(reject_start, reject_end)
                } else {
                    self.done = true;
                    SearchStep::Done
                }
            }
        }
    }

    unsafe impl<'r, 't> ReverseSearcher<'t> for RegexSearcher<'r, 't> {
        fn next_back(&mut self) -> SearchStep {
            if self.reverse_done {
                return SearchStep::Done;
            }

            // Try to find the last match before current reverse position
            if let Some(m) = self.find_last_match_before(self.reverse_pos) {
                let match_start = m.start();
                let match_end = m.end();

                // Handle any gap between match end and current reverse position
                if match_end < self.reverse_pos {
                    let reject_start = match_end;
                    let reject_end = self.reverse_pos;
                    self.reverse_pos = match_end;
                    return SearchStep::Reject(reject_start, reject_end);
                }

                // Return the match
                self.reverse_pos = match_start;

                // Handle zero-width matches
                if match_start == match_end {
                    // For zero-width matches, move back by one character
                    if match_start > 0 {
                        let mut prev_pos = match_start - 1;
                        while prev_pos > 0 && !self.haystack.is_char_boundary(prev_pos) {
                            prev_pos -= 1;
                        }
                        self.reverse_pos = prev_pos;
                    } else {
                        // We're at the beginning of the string
                        self.reverse_done = true;
                    }
                }

                SearchStep::Match(match_start, match_end)
            } else {
                // No more matches, reject remaining text if any
                if self.reverse_pos > 0 {
                    let reject_start = 0;
                    let reject_end = self.reverse_pos;
                    self.reverse_pos = 0;
                    self.reverse_done = true;
                    SearchStep::Reject(reject_start, reject_end)
                } else {
                    self.reverse_done = true;
                    SearchStep::Done
                }
            }
        }
    }

    impl<'r> Pattern for &'r Regex {
        type Searcher<'a> = RegexSearcher<'r, 'a>;

        fn into_searcher(self, haystack: &str) -> Self::Searcher<'_> {
            RegexSearcher::new(self, haystack)
        }
    }
}

#[cfg(feature = "pattern")]
pub use pattern_impl::*;

// Support for using regress with different regex backends.
// There is only the classical backtracking one.
#[doc(hidden)]
pub mod backends {
    use super::Regex;
    use super::exec;
    use super::indexing;
    pub use crate::emit::emit;
    pub use crate::optimizer::optimize;
    pub use crate::parse::try_parse;

    /// An Executor using the classical backtracking algorithm.
    pub type BacktrackExecutor<'r, 't> =
        super::classicalbacktrack::BacktrackExecutor<'r, indexing::Utf8Input<'t>>;

    /// An alias type to the default Executor.
    pub type DefaultExecutor<'r, 't> = BacktrackExecutor<'r, 't>;

    /// An alias type to the default executor's ASCII form.
    pub type DefaultAsciiExecutor<'r, 't> =
        <DefaultExecutor<'r, 't> as exec::Executor<'r, 't>>::AsAscii;

    /// Searches `text`, returning an iterator over non-overlapping matches.
    pub fn find<'r, 't, Executor: exec::Executor<'r, 't>>(
        re: &'r Regex,
        text: &'t str,
        start: usize,
    ) -> exec::Matches<Executor> {
        exec::Matches::new(Executor::new(&re.cr, text), start)
    }

    /// Searches `text`, returning an iterator over non-overlapping matches.
    /// This is a convenience method to avoid E0223.
    pub fn find_ascii<'r, 't, Executor: exec::Executor<'r, 't>>(
        re: &'r Regex,
        text: &'t str,
        start: usize,
    ) -> exec::Matches<Executor::AsAscii> {
        find::<Executor::AsAscii>(re, text, start)
    }
}

/// Escapes all special regex characters in a string to make it a literal match.
///
/// This function takes a string and returns a new string with all special
/// regex characters escaped with backslashes, so the resulting string can be
/// used as a literal pattern in a regular expression.
///
/// # Example
///
/// ```
/// use regress::escape;
///
/// let escaped = escape("Hello. How are you?");
/// assert_eq!(escaped, "Hello\\. How are you\\?");
///
/// let escaped = escape("$100 + tax (15%)");
/// assert_eq!(escaped, "\\$100 \\+ tax \\(15%\\)");
/// ```
pub fn escape(text: &str) -> String {
    let mut result = String::with_capacity(text.len());

    for c in text.chars() {
        match c {
            // Characters that have special meaning in regex and need escaping
            '\\' | '^' | '$' | '.' | '|' | '?' | '*' | '+' | '(' | ')' | '[' | ']' | '{' | '}' => {
                result.push('\\');
                result.push(c);
            }
            // All other characters are literal
            _ => result.push(c),
        }
    }

    result
}
