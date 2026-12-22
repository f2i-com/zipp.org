//! Lua 5.4 tokens (reference manual §3.1). Source and strings are bytes.

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Eof,
    Name(String),
    Kw(&'static str),
    Str(Vec<u8>),
    Int(i64),
    Num(f64),
    Op(&'static str),
}

const KEYWORDS: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if", "in",
    "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while",
];

/// Longest first, so that `..` is never read as two dots.
const OPS: &[&str] = &[
    "...", "..", "==", "~=", "<=", ">=", "<<", ">>", "//", "::", "+", "-", "*", "/", "%", "^", "#",
    "&", "~", "|", "<", ">", "=", "(", ")", "{", "}", "[", "]", ";", ":", ",", ".",
];

pub struct Token {
    pub tok: Tok,
    pub line: u32,
    /// The bytes of the token, for error messages.
    pub start: usize,
    pub end: usize,
}

/// A syntax error and the line it is on.
pub struct LexError {
    pub line: u32,
    pub msg: String,
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// A token as messages show it.
pub fn token_text(src: &[u8], t: &Token) -> String {
    if t.tok == Tok::Eof {
        "<eof>".into()
    } else {
        format!("'{}'", text(&src[t.start..t.end]))
    }
}

fn utf8(out: &mut Vec<u8>, x: u32) {
    if x < 0x80 {
        out.push(x as u8);
        return;
    }
    // Lua takes code points up to 2^31, in up to six bytes.
    let mut rest = x;
    let mut tail = Vec::new();
    let mut max_first = 0x3f;
    loop {
        tail.push(0x80 | (rest & 0x3f) as u8);
        rest >>= 6;
        max_first >>= 1;
        if rest <= max_first {
            break;
        }
    }
    out.push(((!max_first << 1) as u8) | rest as u8);
    out.extend(tail.iter().rev());
}

struct Lexer<'a> {
    b: &'a [u8],
    i: usize,
    line: u32,
}

impl Lexer<'_> {
    fn err<T>(&self, msg: impl Into<String>) -> Result<T, LexError> {
        Err(LexError { line: self.line, msg: msg.into() })
    }

    fn at(&self, k: usize) -> u8 {
        self.b.get(self.i + k).copied().unwrap_or(0)
    }

    /// `[`, `=`*, `[` at the cursor: the number of `=`.
    fn long_level(&self) -> Option<usize> {
        let mut k = 1;
        while self.at(k) == b'=' {
            k += 1;
        }
        (self.at(k) == b'[').then_some(k - 1)
    }

    /// One line break (`\n`, `\r`, or either pair), counted once.
    fn newline(&mut self) {
        let c = self.at(0);
        self.i += 1;
        if matches!(self.at(0), b'\n' | b'\r') && self.at(0) != c && self.i < self.b.len() {
            self.i += 1;
        }
        self.line += 1;
    }

    fn long_bracket(&mut self, level: usize, what: &str) -> Result<Vec<u8>, LexError> {
        let first = self.line;
        self.i += level + 2;
        if matches!(self.at(0), b'\n' | b'\r') {
            self.newline();
        }
        let mut out = Vec::new();
        while self.i < self.b.len() {
            match self.b[self.i] {
                b']' if (1..=level).all(|k| self.at(k) == b'=') && self.at(level + 1) == b']' => {
                    self.i += level + 2;
                    return Ok(out);
                }
                b'\n' | b'\r' => {
                    self.newline();
                    out.push(b'\n');
                }
                c => {
                    out.push(c);
                    self.i += 1;
                }
            }
        }
        self.err(format!("unfinished long {what} (starting at line {first}) near <eof>"))
    }

    fn quoted(&mut self) -> Result<Vec<u8>, LexError> {
        let start = self.i;
        let quote = self.b[self.i];
        self.i += 1;
        let mut out = Vec::new();
        loop {
            let near = |l: &Self| text(&l.b[start..(l.i + 1).min(l.b.len())]);
            if self.i >= self.b.len() {
                return self.err("unfinished string near <eof>");
            }
            let c = self.b[self.i];
            match c {
                b'\n' | b'\r' => {
                    let n = text(&self.b[start..self.i]);
                    return self.err(format!("unfinished string near '{n}'"));
                }
                b'\\' => {
                    self.i += 1;
                    let e = self.at(0);
                    let simple = match e {
                        b'a' => 7,
                        b'b' => 8,
                        b'f' => 12,
                        b'n' => 10,
                        b'r' => 13,
                        b't' => 9,
                        b'v' => 11,
                        b'\\' | b'"' | b'\'' => e,
                        b'\n' | b'\r' => {
                            self.newline();
                            out.push(b'\n');
                            continue;
                        }
                        b'x' => {
                            let mut v = 0u32;
                            for _ in 0..2 {
                                self.i += 1;
                                match (self.at(0) as char).to_digit(16) {
                                    Some(d) => v = v * 16 + d,
                                    None => {
                                        let n = near(self);
                                        return self.err(format!("hexadecimal digit expected near '{n}'"));
                                    }
                                }
                            }
                            v as u8
                        }
                        b'z' => {
                            self.i += 1;
                            while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() || self.at(0) == 11 {
                                if matches!(self.at(0), b'\n' | b'\r') {
                                    self.newline();
                                } else {
                                    self.i += 1;
                                }
                            }
                            continue;
                        }
                        b'u' => {
                            let mut v = 0u64;
                            self.i += 1;
                            if self.at(0) != b'{' {
                                let n = near(self);
                                return self.err(format!("missing '{{' in \\u{{xxxx}} near '{n}'"));
                            }
                            self.i += 1;
                            let digits = self.i;
                            while let Some(d) = (self.at(0) as char).to_digit(16) {
                                v = v * 16 + d as u64;
                                if v > 0x7fff_ffff {
                                    let n = near(self);
                                    return self.err(format!("UTF-8 value too large near '{n}'"));
                                }
                                self.i += 1;
                            }
                            if digits == self.i {
                                let n = near(self);
                                return self.err(format!("hexadecimal digit expected near '{n}'"));
                            }
                            if self.at(0) != b'}' {
                                let n = near(self);
                                return self.err(format!("missing '}}' in \\u{{xxxx}} near '{n}'"));
                            }
                            self.i += 1;
                            utf8(&mut out, v as u32);
                            continue;
                        }
                        b'0'..=b'9' => {
                            let mut v = 0u32;
                            let mut k = 0;
                            while k < 3 && self.at(0).is_ascii_digit() {
                                v = v * 10 + (self.at(0) - b'0') as u32;
                                self.i += 1;
                                k += 1;
                            }
                            if v > 255 {
                                let n = near(self);
                                return self.err(format!("decimal escape too large near '{n}'"));
                            }
                            out.push(v as u8);
                            continue;
                        }
                        _ => {
                            let n = near(self);
                            return self.err(format!("invalid escape sequence near '{n}'"));
                        }
                    };
                    out.push(simple);
                    self.i += 1;
                }
                _ => {
                    self.i += 1;
                    if c == quote {
                        return Ok(out);
                    }
                    out.push(c);
                }
            }
        }
    }

    fn number(&mut self) -> Result<Tok, LexError> {
        let start = self.i;
        let hex = self.at(0) == b'0' && matches!(self.at(1), b'x' | b'X');
        if hex {
            self.i += 2;
        }
        // As the reference lexer: everything that could belong to a numeral.
        loop {
            let c = self.at(0);
            let exp = if hex { matches!(c, b'p' | b'P') } else { matches!(c, b'e' | b'E') };
            if exp && matches!(self.at(1), b'+' | b'-') {
                self.i += 2;
            } else if c.is_ascii_alphanumeric() || c == b'.' || c == b'_' {
                self.i += 1;
            } else {
                break;
            }
        }
        let t = &self.b[start..self.i];
        match parse_number(t) {
            Some(n) => Ok(n),
            None => self.err(format!("malformed number near '{}'", text(t))),
        }
    }
}

/// A numeral without sign or surrounding space (§3.1): an integer when it is
/// written as one and fits, a float otherwise. Hexadecimal integers wrap.
pub fn parse_number(t: &[u8]) -> Option<Tok> {
    if t.len() > 2 && t[0] == b'0' && matches!(t[1], b'x' | b'X') {
        let (mut mant, mut exp, mut seen, mut dot) = (0u64, 0i64, false, false);
        let mut fmant = 0f64;
        let mut i = 2;
        while i < t.len() {
            if t[i] == b'.' && !dot {
                dot = true;
            } else if let Some(d) = (t[i] as char).to_digit(16) {
                seen = true;
                mant = mant.wrapping_mul(16).wrapping_add(d as u64);
                if fmant < 1.1e30 {
                    fmant = fmant * 16.0 + d as f64;
                    exp -= if dot { 4 } else { 0 };
                } else if !dot {
                    exp += 4;
                }
            } else {
                break;
            }
            i += 1;
        }
        if !seen {
            return None;
        }
        if i == t.len() && !dot {
            return Some(Tok::Int(mant as i64));
        }
        if i < t.len() {
            if !matches!(t[i], b'p' | b'P') {
                return None;
            }
            let e: i64 = std::str::from_utf8(&t[i + 1..]).ok()?.parse().ok()?;
            exp = exp.checked_add(e)?;
        }
        // Two steps, so that a subnormal result is not lost on the way.
        let e = exp.clamp(-4000, 4000) as i32;
        return Some(Tok::Num(fmant * 2f64.powi(e / 2) * 2f64.powi(e - e / 2)));
    }
    let (mut digits, mut i) = (0, 0);
    let mut int = true;
    while i < t.len() {
        match t[i] {
            b'0'..=b'9' => digits += 1,
            b'.' if int => int = false,
            b'e' | b'E' if digits > 0 => {
                int = false;
                let r = &t[i + 1..];
                let r = r.strip_prefix(b"+").or_else(|| r.strip_prefix(b"-")).unwrap_or(r);
                if r.is_empty() || !r.iter().all(u8::is_ascii_digit) {
                    return None;
                }
                break;
            }
            _ => return None,
        }
        i += 1;
    }
    if digits == 0 {
        return None;
    }
    let s = std::str::from_utf8(t).ok()?;
    if int {
        if let Ok(v) = s.parse::<i64>() {
            return Some(Tok::Int(v));
        }
    }
    s.parse::<f64>().ok().map(Tok::Num)
}

pub fn lex(src: &[u8]) -> Result<Vec<Token>, LexError> {
    let mut l = Lexer { b: src, i: 0, line: 1 };
    let mut out: Vec<Token> = Vec::new();
    if src.starts_with(b"\xef\xbb\xbf") {
        l.i = 3;
    }
    while l.i < src.len() {
        let c = src[l.i];
        if matches!(c, b'\n' | b'\r') {
            l.newline();
            continue;
        }
        if c == b' ' || (9..=13).contains(&c) {
            l.i += 1;
            continue;
        }
        if c == b'-' && l.at(1) == b'-' {
            l.i += 2;
            if l.at(0) == b'[' {
                if let Some(level) = l.long_level() {
                    l.long_bracket(level, "comment")?;
                    continue;
                }
            }
            while l.i < src.len() && !matches!(src[l.i], b'\n' | b'\r') {
                l.i += 1;
            }
            continue;
        }
        let (start, line) = (l.i, l.line);
        let tok = if c.is_ascii_alphabetic() || c == b'_' {
            while l.at(0).is_ascii_alphanumeric() || l.at(0) == b'_' {
                l.i += 1;
            }
            let word = std::str::from_utf8(&src[start..l.i]).unwrap_or("");
            match KEYWORDS.iter().find(|k| **k == word) {
                Some(k) => Tok::Kw(k),
                None => Tok::Name(word.to_owned()),
            }
        } else if c.is_ascii_digit() || (c == b'.' && l.at(1).is_ascii_digit()) {
            l.number()?
        } else if c == b'"' || c == b'\'' {
            Tok::Str(l.quoted()?)
        } else if let Some(level) = (c == b'[').then(|| l.long_level()).flatten() {
            Tok::Str(l.long_bracket(level, "string")?)
        } else if let Some(op) = OPS.iter().find(|o| src[l.i..].starts_with(o.as_bytes())) {
            l.i += op.len();
            Tok::Op(op)
        } else {
            let shown = if c.is_ascii_graphic() { (c as char).to_string() } else { format!("<\\{c}>") };
            return l.err(format!("unexpected symbol near '{shown}'"));
        };
        // A token is on the line it ends on, as the reference lexer counts.
        let line = if matches!(tok, Tok::Str(_)) { l.line } else { line };
        out.push(Token { tok, line, start, end: l.i });
    }
    out.push(Token { tok: Tok::Eof, line: l.line, start: l.i, end: l.i });
    Ok(out)
}
