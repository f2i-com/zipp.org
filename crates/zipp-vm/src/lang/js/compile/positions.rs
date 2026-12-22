//! Source offsets to the `line:col` a stack frame reports (#78): 1-based,
//! with the column counted in UTF-16 code units, as V8 and browsers count it.

/// One source's line starts and non-ASCII characters, built once per compile
/// so that each call site's position costs two binary searches, however long
/// its line: a minified bundle is one line of megabytes.
pub(crate) struct SourceIndex {
    /// Byte offset of each line's first character; line 1 starts at 0.
    line_starts: Vec<u32>,
    /// For each non-ASCII character, its byte offset and the total by which
    /// the UTF-8 length of it and every earlier one exceeds their UTF-16
    /// length.
    wide: Vec<(u32, u32)>,
}

impl SourceIndex {
    pub(crate) fn new(src: &str) -> SourceIndex {
        let bytes = src.as_bytes();
        let mut line_starts = vec![0u32];
        let mut wide = Vec::new();
        let mut extra = 0u32;
        let mut i = 0usize;
        // Eight bytes with no line terminator and nothing beyond ASCII are
        // skipped as one word: a bundle is nearly all of that, and a byte at a
        // time cost ten instructions a byte (3% of loading a 2 MB bundle).
        const ONES: u64 = 0x0101_0101_0101_0101;
        const HIGH: u64 = 0x8080_8080_8080_8080;
        let has_zero = |x: u64| x.wrapping_sub(ONES) & !x & HIGH;
        while i < bytes.len() {
            if let Some(word) = bytes.get(i..i + 8) {
                let w = u64::from_le_bytes(word.try_into().expect("eight bytes"));
                let special = has_zero(w ^ (ONES * u64::from(b'\n')))
                    | has_zero(w ^ (ONES * u64::from(b'\r')))
                    | (w & HIGH);
                if special == 0 {
                    i += 8;
                    continue;
                }
                // A borrow in has_zero may flag later bytes, but never
                // precedes the first match in this little-endian word.
                i += (special.trailing_zeros() / 8) as usize;
            }
            let b = bytes[i];
            if b < 0x80 {
                // LineTerminator: LF, CR, and CR LF as one.
                if b == b'\n' || (b == b'\r' && bytes.get(i + 1) != Some(&b'\n')) {
                    line_starts.push(i as u32 + 1);
                }
                i += 1;
                continue;
            }
            // A lead byte: 2 and 3 byte forms are one UTF-16 unit, 4 bytes two.
            let (len, units): (u32, u32) = match b {
                0xF0..=0xFF => (4, 2),
                0xE0..=0xEF => (3, 1),
                _ => (2, 1),
            };
            extra += len - units;
            wide.push((i as u32, extra));
            // U+2028 LINE SEPARATOR and U+2029 PARAGRAPH SEPARATOR end lines.
            if b == 0xE2 && bytes.get(i + 1) == Some(&0x80) && matches!(bytes.get(i + 2), Some(0xA8 | 0xA9)) {
                line_starts.push(i as u32 + 3);
            }
            i += len as usize;
        }
        SourceIndex { line_starts, wide }
    }

    /// The UTF-8 bytes beyond UTF-16 units that the characters before byte
    /// `off` add up to.
    fn extra_before(&self, off: u32) -> u32 {
        match self.wide.partition_point(|&(o, _)| o < off) {
            0 => 0,
            n => self.wide[n - 1].1,
        }
    }

    /// The `(line, column)` of byte offset `off`.
    pub(crate) fn line_col(&self, off: u32) -> (u32, u32) {
        let line = self.line_starts.partition_point(|&s| s <= off).max(1);
        let start = self.line_starts[line - 1];
        let units = (off - start) - (self.extra_before(off) - self.extra_before(start));
        (line as u32, units + 1)
    }
}

/// Where the host's own text sits in what the compiler was handed, so that
/// positions count from it: an embedding preamble ahead of an initial script
/// (`compile_script_with_preamble`), or the expression wrapper an embedder's
/// `eval_wrapped_in_context` puts around an expression. Positions in `guest`
/// are reported as the host's script would number them, with the host's own
/// offsets (Node's `vm.Script` `lineOffset` and `columnOffset`) added; a
/// position outside it is plumbing ([`CallSite::PLUMBING`],
/// [`CallSite::HIDDEN`]).
///
/// [`CallSite::PLUMBING`]: crate::bytecode::CallSite::PLUMBING
/// [`CallSite::HIDDEN`]: crate::bytecode::CallSite::HIDDEN
#[derive(Clone, Debug)]
pub(crate) struct SourceOrigin {
    /// Byte range of the host's text in the compiled source.
    pub(crate) guest: std::ops::Range<u32>,
    /// Whether text before `guest` is a preamble, whose frames a stack names
    /// `zipp:preamble`, rather than a wrapper whose frames it leaves out.
    /// Text after `guest` is always a wrapper's.
    pub(crate) preamble: bool,
    /// Added to every line in `guest`.
    pub(crate) line_offset: i32,
    /// Added to the columns of `guest`'s first line.
    pub(crate) column_offset: i32,
    /// Where `guest`'s places came from, when it is JavaScript a compiler
    /// wrote from another language's text: positions are that text's.
    pub(crate) map: Option<std::sync::Arc<PositionMap>>,
}

/// The mapped places of a generated text and the source places they came
/// from: a source map's `mappings`. All 1-based, as [`SourceIndex`] counts.
#[derive(Debug, Default)]
pub(crate) struct PositionMap {
    /// `[generated line, generated column, line, column]`, ascending.
    marks: Vec<[u32; 4]>,
}

#[cfg(not(feature = "wasm-no-fs-loader"))]
impl PositionMap {
    /// The map `mappings` (source map version 3) spells, all of its segments
    /// taken to be of one source. `None` when it is malformed.
    pub(crate) fn parse(mappings: &str) -> Option<PositionMap> {
        let mut marks = Vec::new();
        let place = |n: i64| u32::try_from(n).ok().filter(|&n| n > 0);
        // The generated column restarts on each line; the source's line and
        // column go on from the previous segment's.
        let (mut line, mut src_line, mut src_col) = (1u32, 1i64, 1i64);
        for generated in mappings.split(';') {
            let mut col = 1i64;
            for segment in generated.split(',').filter(|s| !s.is_empty()) {
                let mut fields = [0i64; 5];
                let mut n = 0;
                let (mut value, mut shift) = (0i64, 0u32);
                for c in segment.bytes() {
                    let digit = match c {
                        b'A'..=b'Z' => c - b'A',
                        b'a'..=b'z' => c - b'a' + 26,
                        b'0'..=b'9' => c - b'0' + 52,
                        b'+' => 62,
                        b'/' => 63,
                        _ => return None,
                    };
                    if shift > 30 || n == fields.len() {
                        return None;
                    }
                    value |= i64::from(digit & 31) << shift;
                    shift += 5;
                    if digit & 32 == 0 {
                        fields[n] = if value & 1 == 1 { -(value >> 1) } else { value >> 1 };
                        n += 1;
                        (value, shift) = (0, 0);
                    }
                }
                if shift != 0 {
                    return None;
                }
                col += fields[0];
                // One field alone is text with no source.
                if n >= 4 {
                    src_line += fields[2];
                    src_col += fields[3];
                    marks.push([line, place(col)?, place(src_line)?, place(src_col)?]);
                }
            }
            line += 1;
        }
        marks.sort_unstable();
        Some(PositionMap { marks })
    }
}

impl PositionMap {
    /// Where the text at generated `(line, col)` came from: the place of the
    /// last mark at or before it on its line.
    fn source(&self, line: u32, col: u32) -> Option<(u32, u32)> {
        let after = self.marks.partition_point(|m| (m[0], m[1]) <= (line, col));
        let mark = self.marks.get(after.checked_sub(1)?)?;
        (mark[0] == line).then_some((mark[2], mark[3]))
    }
}

impl SourceOrigin {
    /// The origin of a text at `guest`, inside code the engine put around it
    /// or all there is, whose places came from where `map` says.
    #[cfg(not(feature = "wasm-no-fs-loader"))]
    pub(crate) fn wrapped(
        guest: std::ops::Range<usize>,
        map: Option<std::sync::Arc<PositionMap>>,
    ) -> SourceOrigin {
        SourceOrigin {
            guest: guest.start as u32..guest.end as u32,
            preamble: false,
            line_offset: 0,
            column_offset: 0,
            map,
        }
    }

    /// The `(line, col)` a call site at byte `off` records, `idx` being the
    /// whole compiled source's index and `(line, col)` its position there: a
    /// host position, a plumbing marker, or `(0, 0)` for a host position the
    /// offsets moved before line 1 or column 1, which a stack reports
    /// without a position.
    pub(crate) fn place(&self, idx: &SourceIndex, off: u32, line: u32, col: u32) -> (u32, u32) {
        use crate::bytecode::CallSite;
        if off < self.guest.start {
            return if self.preamble { (line | CallSite::PLUMBING, col) } else { (CallSite::HIDDEN, 0) };
        }
        if off >= self.guest.end {
            return (CallSite::HIDDEN, 0);
        }
        self.host_position(idx, line, col)
    }

    /// The host's `(line, col)` for whole-source position `(line, col)` in
    /// `guest`, or `(0, 0)` (see [`SourceOrigin::place`]).
    fn host_position(&self, idx: &SourceIndex, line: u32, col: u32) -> (u32, u32) {
        let (first_line, first_col) = idx.line_col(self.guest.start);
        let line = (line - first_line + 1) as i64;
        let (line, col) = if line == 1 {
            (line + self.line_offset as i64, (col - (first_col - 1)) as i64 + self.column_offset as i64)
        } else {
            (line + self.line_offset as i64, col as i64)
        };
        if line < 1 || col < 1 || line >= crate::bytecode::CallSite::PLUMBING as i64 {
            return (0, 0);
        }
        match &self.map {
            // A call the compiler added has no place of its own.
            Some(map) => map.source(line as u32, col as u32).unwrap_or((0, 0)),
            None => (line as u32, col as u32),
        }
    }

    /// Where a syntax error at byte `pos` of `src`, the whole compiled
    /// source, sits in the host's text; an error at the end of the input is
    /// at the end of `guest`. `None` when the offsets moved it before line 1.
    pub(crate) fn locate(&self, src: &str, pos: u32) -> Option<(u32, u32)> {
        let idx = SourceIndex::new(src);
        let pos = pos.clamp(self.guest.start, self.guest.end.min(src.len() as u32));
        let (line, col) = idx.line_col(pos);
        match self.host_position(&idx, line, col) {
            (0, _) => None,
            located => Some(located),
        }
    }
}

/// `message` with the position of byte `pos` of `src` appended as a stack
/// frame: `SyntaxError: ...\n    at name:line:col`. `origin` maps it into the
/// host's text when the source was not the host's alone; without it the
/// position is `src`'s own. An error in an embedding preamble is the
/// preamble's, at its line there (`zipp:preamble:line:col`, as a stack names
/// the preamble's frames).
pub(crate) fn locate_message(
    message: &str,
    src: &str,
    pos: u32,
    name: Option<&str>,
    origin: Option<&SourceOrigin>,
) -> String {
    if origin.is_some_and(|o| o.preamble && pos < o.guest.start) {
        let (line, col) = SourceIndex::new(src).line_col(pos);
        return format!("{message}\n    at zipp:preamble:{line}:{col}");
    }
    let at = match origin {
        Some(origin) => origin.locate(src, pos),
        None => Some(SourceIndex::new(src).line_col(pos.min(src.len() as u32))),
    };
    match at {
        Some((line, col)) => format!("{message}\n    at {}:{line}:{col}", name.unwrap_or("<anonymous>")),
        None => message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{PositionMap, SourceIndex};

    #[test]
    fn a_source_map_places_the_marks_of_each_line() {
        // Line 1: column 1 is 1:1, column 5 is 3:9. Line 2 has none. Line 3:
        // column 3 is 2:2, and column 4 has no source.
        let map = PositionMap::parse("AAAA,IAEQ;;EADP,C").unwrap();
        assert_eq!(map.source(1, 1), Some((1, 1)));
        assert_eq!(map.source(1, 4), Some((1, 1)));
        assert_eq!(map.source(1, 90), Some((3, 9)));
        assert_eq!((map.source(2, 1), map.source(3, 2)), (None, None));
        assert_eq!(map.source(3, 3), Some((2, 2)));
        assert!(PositionMap::parse("").unwrap().marks.is_empty());
        for malformed in ["A!AA", "g", "ggggggggA", "AADA", "AAAAAA"] {
            assert!(PositionMap::parse(malformed).is_none(), "{malformed}");
        }
    }

    #[test]
    fn lines_and_utf16_columns() {
        let src = "ab\ncd\r\nef\rgh\u{2028}ij\n\u{e9}\u{1F600}x";
        let idx = SourceIndex::new(src);
        let at = |needle: &str| idx.line_col(src.find(needle).unwrap() as u32);
        assert_eq!(at("a"), (1, 1));
        assert_eq!(at("b"), (1, 2));
        assert_eq!(at("c"), (2, 1));
        assert_eq!(at("e"), (3, 1));
        assert_eq!(at("g"), (4, 1));
        assert_eq!(at("i"), (5, 1));
        // é is one UTF-16 unit, the emoji two: x is the fourth unit.
        assert_eq!(at("x"), (6, 4));
    }

    /// The index skips eight plain bytes at a time: a line terminator or a
    /// non-ASCII character at every offset from a word boundary, in runs long
    /// enough to be skipped, must place every character as a byte-at-a-time
    /// count does.
    #[test]
    fn word_skips_place_every_character() {
        let pieces = ["\n", "\r\n", "\r", "\u{2028}", "\u{e9}", "\u{1F600}", "\u{4e2d}"];
        for piece in pieces {
            for lead in 0..17 {
                for tail in [0, 3, 8, 13] {
                    let src = format!("{}{piece}{}{piece}{}", "a".repeat(lead), "b".repeat(9 + tail), "c".repeat(tail));
                    let idx = SourceIndex::new(&src);
                    let (mut line, mut col) = (1u32, 1u32);
                    let mut chars = src.char_indices().peekable();
                    while let Some((off, ch)) = chars.next() {
                        assert_eq!(idx.line_col(off as u32), (line, col), "{src:?} at {off}");
                        let crlf = ch == '\r' && chars.peek().is_some_and(|&(_, n)| n == '\n');
                        if matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}') && !crlf {
                            line += 1;
                            col = 1;
                        } else {
                            col += ch.len_utf16() as u32;
                        }
                    }
                }
            }
        }
    }
}
