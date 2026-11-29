//! Clean recursive-descent Lua 5.4 subset compiler targeting ZIPP's VM + JIT.

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Number(String),
    Str(String),
    // Keywords
    And,
    Break,
    Do,
    Else,
    ElseIf,
    End,
    False,
    For,
    Function,
    If,
    In,
    Local,
    Nil,
    Not,
    Or,
    Repeat,
    Return,
    Then,
    True,
    Until,
    While,
    // Operators & punctuation
    Plus,
    Minus,
    Star,
    Slash,
    SlashSlash,
    Percent,
    Caret,
    Hash,
    EqEq,
    TildeEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Eq,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semi,
    Colon,
    Comma,
    Dot,
    DotDot,
    DotDotDot,
    Eof,
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let n = b.len();
    let mut out = Vec::new();
    // Skip optional shebang
    if n >= 2 && b[0] == b'#' && b[1] == b'!' {
        while i < n && b[i] != b'\n' {
            i += 1;
        }
    }
    while i < n {
        match b[i] {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'-' if i + 1 < n && b[i + 1] == b'-' => {
                i += 2;
                if i + 1 < n && b[i] == b'[' && b[i + 1] == b'[' {
                    i += 2;
                    while i + 1 < n && !(b[i] == b']' && b[i + 1] == b']') {
                        i += 1;
                    }
                    i = (i + 2).min(n);
                } else {
                    while i < n && b[i] != b'\n' {
                        i += 1;
                    }
                }
            }
            b'"' | b'\'' => {
                let q = b[i];
                i += 1;
                let mut s = String::new();
                while i < n && b[i] != q {
                    if b[i] == b'\\' && i + 1 < n {
                        i += 1;
                        match b[i] {
                            b'n' => s.push('\n'),
                            b'r' => s.push('\r'),
                            b't' => s.push('\t'),
                            b'\\' => s.push('\\'),
                            b'"' => s.push('"'),
                            b'\'' => s.push('\''),
                            other => s.push(other as char),
                        }
                        i += 1;
                    } else {
                        let ch = src[i..].chars().next().unwrap();
                        s.push(ch);
                        i += ch.len_utf8();
                    }
                }
                if i >= n {
                    return Err("unterminated string".into());
                }
                i += 1;
                out.push(Tok::Str(s));
            }
            b'0'..=b'9' => {
                let start = i;
                if b[i] == b'0' && i + 1 < n && (b[i + 1] == b'x' || b[i + 1] == b'X') {
                    i += 2;
                    while i < n && b[i].is_ascii_hexdigit() {
                        i += 1;
                    }
                } else {
                    while i < n && b[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i < n && b[i] == b'.' && (i + 1 >= n || b[i + 1] != b'.') {
                        i += 1;
                        while i < n && b[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                    if i < n && (b[i] == b'e' || b[i] == b'E') {
                        i += 1;
                        if i < n && (b[i] == b'+' || b[i] == b'-') {
                            i += 1;
                        }
                        while i < n && b[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                }
                out.push(Tok::Number(src[start..i].to_owned()));
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let word = &src[start..i];
                out.push(match word {
                    "and" => Tok::And,
                    "break" => Tok::Break,
                    "do" => Tok::Do,
                    "else" => Tok::Else,
                    "elseif" => Tok::ElseIf,
                    "end" => Tok::End,
                    "false" => Tok::False,
                    "for" => Tok::For,
                    "function" => Tok::Function,
                    "if" => Tok::If,
                    "in" => Tok::In,
                    "local" => Tok::Local,
                    "nil" => Tok::Nil,
                    "not" => Tok::Not,
                    "or" => Tok::Or,
                    "repeat" => Tok::Repeat,
                    "return" => Tok::Return,
                    "then" => Tok::Then,
                    "true" => Tok::True,
                    "until" => Tok::Until,
                    "while" => Tok::While,
                    _ => Tok::Ident(word.to_owned()),
                });
            }
            b'+' => {
                i += 1;
                out.push(Tok::Plus);
            }
            b'-' => {
                i += 1;
                out.push(Tok::Minus);
            }
            b'*' => {
                i += 1;
                out.push(Tok::Star);
            }
            b'/' => {
                if i + 1 < n && b[i + 1] == b'/' {
                    i += 2;
                    out.push(Tok::SlashSlash);
                } else {
                    i += 1;
                    out.push(Tok::Slash);
                }
            }
            b'%' => {
                i += 1;
                out.push(Tok::Percent);
            }
            b'^' => {
                i += 1;
                out.push(Tok::Caret);
            }
            b'#' => {
                i += 1;
                out.push(Tok::Hash);
            }
            b'=' => {
                if i + 1 < n && b[i + 1] == b'=' {
                    i += 2;
                    out.push(Tok::EqEq);
                } else {
                    i += 1;
                    out.push(Tok::Eq);
                }
            }
            b'~' => {
                if i + 1 < n && b[i + 1] == b'=' {
                    i += 2;
                    out.push(Tok::TildeEq);
                } else {
                    return Err("unexpected `~`".into());
                }
            }
            b'<' => {
                if i + 1 < n && b[i + 1] == b'=' {
                    i += 2;
                    out.push(Tok::LtEq);
                } else {
                    i += 1;
                    out.push(Tok::Lt);
                }
            }
            b'>' => {
                if i + 1 < n && b[i + 1] == b'=' {
                    i += 2;
                    out.push(Tok::GtEq);
                } else {
                    i += 1;
                    out.push(Tok::Gt);
                }
            }
            b'(' => {
                i += 1;
                out.push(Tok::LParen);
            }
            b')' => {
                i += 1;
                out.push(Tok::RParen);
            }
            b'{' => {
                i += 1;
                out.push(Tok::LBrace);
            }
            b'}' => {
                i += 1;
                out.push(Tok::RBrace);
            }
            b'[' => {
                i += 1;
                out.push(Tok::LBracket);
            }
            b']' => {
                i += 1;
                out.push(Tok::RBracket);
            }
            b';' => {
                i += 1;
                out.push(Tok::Semi);
            }
            b':' => {
                i += 1;
                out.push(Tok::Colon);
            }
            b',' => {
                i += 1;
                out.push(Tok::Comma);
            }
            b'.' => {
                if i + 2 < n && b[i + 1] == b'.' && b[i + 2] == b'.' {
                    i += 3;
                    out.push(Tok::DotDotDot);
                } else if i + 1 < n && b[i + 1] == b'.' {
                    i += 2;
                    out.push(Tok::DotDot);
                } else {
                    i += 1;
                    out.push(Tok::Dot);
                }
            }
            other => return Err(format!("unexpected character `{}`", other as char)),
        }
    }
    out.push(Tok::Eof);
    Ok(out)
}

const LUA_PRELUDE: &str = r#"
const __L_truthy = (v) => v !== false && v !== null && v !== undefined;
const __L_len = (v) => {
  if (typeof v === "string") return v.length;
  if (v && typeof v === "object") {
    let n = 0;
    while (v[n + 1] !== undefined && v[n + 1] !== null) n++;
    return n;
  }
  return 0;
};
const __L_tbl = (seq, map) => {
  const t = {};
  for (let i = 0; i < seq.length; i++) t[i + 1] = seq[i];
  if (map) for (let i = 0; i < map.length; i += 2) t[map[i]] = map[i + 1];
  return t;
};
const __L_fmt = (v) => (v === null || v === undefined) ? "nil" : String(v);
const print = (...args) => { console.log(args.map(__L_fmt).join("\t")); };
const tostring = (v) => __L_fmt(v);
const tonumber = (v) => { const n = Number(v); return Number.isNaN(n) ? null : n; };
const type = (v) => (v === null || v === undefined) ? "nil" : typeof v === "object" ? "table" : typeof v;
const ipairs = (t) => {
  const out = [];
  let i = 1;
  while (t[i] !== undefined && t[i] !== null) { out.push([i, t[i]]); i++; }
  return out;
};
const pairs = (t) => Object.keys(t).map((k) => [k, t[k]]);
const math = {
  abs: Math.abs, floor: Math.floor, ceil: Math.ceil, sqrt: Math.sqrt,
  sin: Math.sin, cos: Math.cos, tan: Math.tan, exp: Math.exp, log: Math.log,
  min: Math.min, max: Math.max, pi: Math.PI, huge: Infinity,
  fmod: (a, b) => a % b,
};
const string = {
  len: (s) => String(s).length,
  upper: (s) => String(s).toUpperCase(),
  lower: (s) => String(s).toLowerCase(),
  rep: (s, n) => String(s).repeat(n | 0),
  reverse: (s) => String(s).split("").reverse().join(""),
  sub: (s, i, j) => {
    s = String(s);
    const len = s.length;
    let a = i < 0 ? len + i : i - 1;
    let b = j === undefined || j === null ? len : (j < 0 ? len + j + 1 : j);
    return s.slice(Math.max(0, a), Math.max(0, b));
  },
  format: (fmt, ...args) => {
    let idx = 0;
    return String(fmt).replace(/%([0-9.\-]*[dfsx%])/g, (_, spec) => {
      if (spec === "%") return "%";
      const val = args[idx++];
      if (spec.endsWith("d")) return String(Math.trunc(Number(val)));
      if (spec.endsWith("x")) return (Number(val) >>> 0).toString(16);
      if (spec.endsWith("f")) {
        const m = /\.(\d+)f$/.exec(spec);
        return Number(val).toFixed(m ? Number(m[1]) : 6);
      }
      return __L_fmt(val);
    });
  },
};
const table = {
  insert: (t, pos, val) => {
    const len = __L_len(t);
    if (val === undefined) { t[len + 1] = pos; }
    else {
      for (let i = len; i >= pos; i--) t[i + 1] = t[i];
      t[pos] = val;
    }
  },
  remove: (t, pos) => {
    const len = __L_len(t);
    const p = pos === undefined ? len : pos;
    const v = t[p];
    for (let i = p; i < len; i++) t[i] = t[i + 1];
    delete t[len];
    return v;
  },
  concat: (t, sep = "") => {
    const parts = [];
    const len = __L_len(t);
    for (let i = 1; i <= len; i++) parts.push(__L_fmt(t[i]));
    return parts.join(sep);
  },
};
"#;

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    out: String,
    tmp: usize,
}

impl Parser {
    fn peek(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or(&Tok::Eof)
    }

    fn peek2(&self) -> &Tok {
        self.toks.get(self.pos + 1).unwrap_or(&Tok::Eof)
    }

    fn bump(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn expect(&mut self, want: &Tok) -> Result<(), String> {
        if self.peek() == want {
            self.bump();
            Ok(())
        } else {
            Err(format!("expected {want:?}, found {:?}", self.peek()))
        }
    }

    fn expect_ident(&mut self) -> Result<String, String> {
        match self.bump() {
            Tok::Ident(s) => Ok(s),
            other => Err(format!("expected identifier, found {other:?}")),
        }
    }

    fn fresh(&mut self) -> String {
        self.tmp += 1;
        format!("__lt{}", self.tmp)
    }

    fn parse_block(&mut self) -> Result<(), String> {
        while !matches!(
            self.peek(),
            Tok::Eof | Tok::End | Tok::Else | Tok::ElseIf | Tok::Until
        ) {
            self.parse_stmt()?;
            while *self.peek() == Tok::Semi {
                self.bump();
            }
        }
        Ok(())
    }

    fn parse_stmt(&mut self) -> Result<(), String> {
        match self.peek().clone() {
            Tok::Local => {
                self.bump();
                if *self.peek() == Tok::Function {
                    self.bump();
                    let name = self.expect_ident()?;
                    let (params, body) = self.parse_fn_body()?;
                    self.out.push_str(&format!(
                        "let {name} = function({params}) {{\n{body}\n}};\n"
                    ));
                } else {
                    let mut names = vec![self.expect_ident()?];
                    while *self.peek() == Tok::Comma {
                        self.bump();
                        names.push(self.expect_ident()?);
                    }
                    if *self.peek() == Tok::Eq {
                        self.bump();
                        let vals = self.parse_expr_list()?;
                        for (idx, name) in names.iter().enumerate() {
                            let v = vals.get(idx).map(String::as_str).unwrap_or("null");
                            self.out.push_str(&format!("let {name} = {v};\n"));
                        }
                    } else {
                        for name in names {
                            self.out.push_str(&format!("let {name} = null;\n"));
                        }
                    }
                }
            }
            Tok::Function => {
                self.bump();
                let mut target = self.expect_ident()?;
                let mut is_method = false;
                while *self.peek() == Tok::Dot {
                    self.bump();
                    let field = self.expect_ident()?;
                    target.push('.');
                    target.push_str(&field);
                }
                if *self.peek() == Tok::Colon {
                    self.bump();
                    let m = self.expect_ident()?;
                    target.push('.');
                    target.push_str(&m);
                    is_method = true;
                }
                let (mut params, body) = self.parse_fn_body()?;
                if is_method {
                    params = if params.is_empty() {
                        "self".to_owned()
                    } else {
                        format!("self, {params}")
                    };
                }
                if target.contains('.') {
                    self.out.push_str(&format!(
                        "{target} = function({params}) {{\n{body}\n}};\n"
                    ));
                } else {
                    self.out.push_str(&format!(
                        "var {target} = function({params}) {{\n{body}\n}};\n"
                    ));
                }
            }
            Tok::If => {
                self.bump();
                let cond = self.parse_expr()?;
                self.expect(&Tok::Then)?;
                self.out
                    .push_str(&format!("if (__L_truthy({cond})) {{\n"));
                self.parse_block()?;
                while *self.peek() == Tok::ElseIf {
                    self.bump();
                    let c = self.parse_expr()?;
                    self.expect(&Tok::Then)?;
                    self.out
                        .push_str(&format!("}} else if (__L_truthy({c})) {{\n"));
                    self.parse_block()?;
                }
                if *self.peek() == Tok::Else {
                    self.bump();
                    self.out.push_str("} else {\n");
                    self.parse_block()?;
                }
                self.expect(&Tok::End)?;
                self.out.push_str("}\n");
            }
            Tok::While => {
                self.bump();
                let cond = self.parse_expr()?;
                self.expect(&Tok::Do)?;
                self.out
                    .push_str(&format!("while (__L_truthy({cond})) {{\n"));
                self.parse_block()?;
                self.expect(&Tok::End)?;
                self.out.push_str("}\n");
            }
            Tok::Repeat => {
                self.bump();
                self.out.push_str("do {\n");
                self.parse_block()?;
                self.expect(&Tok::Until)?;
                let cond = self.parse_expr()?;
                self.out
                    .push_str(&format!("}} while (!__L_truthy({cond}));\n"));
            }
            Tok::For => {
                self.bump();
                let var = self.expect_ident()?;
                if *self.peek() == Tok::Eq {
                    self.bump();
                    let start = self.parse_expr()?;
                    self.expect(&Tok::Comma)?;
                    let limit = self.parse_expr()?;
                    let step = if *self.peek() == Tok::Comma {
                        self.bump();
                        self.parse_expr()?
                    } else {
                        "1".to_owned()
                    };
                    self.expect(&Tok::Do)?;
                    let lim_t = self.fresh();
                    let step_t = self.fresh();
                    self.out.push_str(&format!(
                        "for (let {var} = ({start}), {lim_t} = ({limit}), {step_t} = ({step}); ({step_t} >= 0 ? {var} <= {lim_t} : {var} >= {lim_t}); {var} += {step_t}) {{\n"
                    ));
                    self.parse_block()?;
                    self.expect(&Tok::End)?;
                    self.out.push_str("}\n");
                } else {
                    let mut vars = vec![var];
                    while *self.peek() == Tok::Comma {
                        self.bump();
                        vars.push(self.expect_ident()?);
                    }
                    self.expect(&Tok::In)?;
                    let iter = self.parse_expr()?;
                    self.expect(&Tok::Do)?;
                    let pair = self.fresh();
                    self.out.push_str(&format!("for (const {pair} of ({iter})) {{\n"));
                    for (idx, v) in vars.iter().enumerate() {
                        self.out
                            .push_str(&format!("  let {v} = {pair}[{idx}];\n"));
                    }
                    self.parse_block()?;
                    self.expect(&Tok::End)?;
                    self.out.push_str("}\n");
                }
            }
            Tok::Do => {
                self.bump();
                self.out.push_str("{\n");
                self.parse_block()?;
                self.expect(&Tok::End)?;
                self.out.push_str("}\n");
            }
            Tok::Break => {
                self.bump();
                self.out.push_str("break;\n");
            }
            Tok::Return => {
                self.bump();
                if matches!(
                    self.peek(),
                    Tok::Eof | Tok::End | Tok::Else | Tok::ElseIf | Tok::Until | Tok::Semi
                ) {
                    self.out.push_str("return null;\n");
                } else {
                    let vals = self.parse_expr_list()?;
                    if vals.len() == 1 {
                        self.out.push_str(&format!("return {};\n", vals[0]));
                    } else {
                        self.out
                            .push_str(&format!("return [{}];\n", vals.join(", ")));
                    }
                }
            }
            _ => {
                let first = self.parse_prefix_expr()?;
                if *self.peek() == Tok::Eq || *self.peek() == Tok::Comma {
                    let mut lhs = vec![first];
                    while *self.peek() == Tok::Comma {
                        self.bump();
                        lhs.push(self.parse_prefix_expr()?);
                    }
                    self.expect(&Tok::Eq)?;
                    let rhs = self.parse_expr_list()?;
                    if lhs.len() == 1 {
                        let v = rhs.first().map(String::as_str).unwrap_or("null");
                        self.out.push_str(&format!("{} = {};\n", lhs[0], v));
                    } else {
                        let tmps: Vec<String> = (0..lhs.len()).map(|_| self.fresh()).collect();
                        for (i, t) in tmps.iter().enumerate() {
                            let v = rhs.get(i).map(String::as_str).unwrap_or("null");
                            self.out.push_str(&format!("const {t} = {v};\n"));
                        }
                        for (l, t) in lhs.iter().zip(tmps.iter()) {
                            self.out.push_str(&format!("{l} = {t};\n"));
                        }
                    }
                } else {
                    self.out.push_str(&format!("{first};\n"));
                }
            }
        }
        Ok(())
    }

    fn parse_fn_body(&mut self) -> Result<(String, String), String> {
        self.expect(&Tok::LParen)?;
        let mut params = Vec::new();
        while *self.peek() != Tok::RParen {
            if *self.peek() == Tok::DotDotDot {
                self.bump();
                params.push("...__varargs".to_owned());
                break;
            }
            params.push(self.expect_ident()?);
            if *self.peek() == Tok::Comma {
                self.bump();
            } else {
                break;
            }
        }
        self.expect(&Tok::RParen)?;
        let saved = std::mem::take(&mut self.out);
        self.parse_block()?;
        self.expect(&Tok::End)?;
        let body = std::mem::replace(&mut self.out, saved);
        Ok((params.join(", "), body))
    }

    fn parse_expr_list(&mut self) -> Result<Vec<String>, String> {
        let mut list = vec![self.parse_expr()?];
        while *self.peek() == Tok::Comma {
            self.bump();
            list.push(self.parse_expr()?);
        }
        Ok(list)
    }

    fn parse_expr(&mut self) -> Result<String, String> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<String, String> {
        let mut left = self.parse_and()?;
        while *self.peek() == Tok::Or {
            self.bump();
            let right = self.parse_and()?;
            let t = self.fresh();
            left = format!("((({t}) => __L_truthy({t}) ? {t} : ({right}))({left}))");
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<String, String> {
        let mut left = self.parse_cmp()?;
        while *self.peek() == Tok::And {
            self.bump();
            let right = self.parse_cmp()?;
            let t = self.fresh();
            left = format!("((({t}) => __L_truthy({t}) ? ({right}) : {t})({left}))");
        }
        Ok(left)
    }

    fn parse_cmp(&mut self) -> Result<String, String> {
        let mut left = self.parse_concat()?;
        loop {
            let op = match self.peek() {
                Tok::EqEq => "===",
                Tok::TildeEq => "!==",
                Tok::Lt => "<",
                Tok::LtEq => "<=",
                Tok::Gt => ">",
                Tok::GtEq => ">=",
                _ => break,
            };
            self.bump();
            let right = self.parse_concat()?;
            left = format!("({left} {op} {right})");
        }
        Ok(left)
    }

    fn parse_concat(&mut self) -> Result<String, String> {
        let left = self.parse_add()?;
        if *self.peek() == Tok::DotDot {
            self.bump();
            let right = self.parse_concat()?;
            Ok(format!("(String({left}) + String({right}))"))
        } else {
            Ok(left)
        }
    }

    fn parse_add(&mut self) -> Result<String, String> {
        let mut left = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => "+",
                Tok::Minus => "-",
                _ => break,
            };
            self.bump();
            let right = self.parse_mul()?;
            left = format!("({left} {op} {right})");
        }
        Ok(left)
    }

    fn parse_mul(&mut self) -> Result<String, String> {
        let mut left = self.parse_unary()?;
        loop {
            match self.peek() {
                Tok::Star => {
                    self.bump();
                    let r = self.parse_unary()?;
                    left = format!("({left} * {r})");
                }
                Tok::Slash => {
                    self.bump();
                    let r = self.parse_unary()?;
                    left = format!("({left} / {r})");
                }
                Tok::SlashSlash => {
                    self.bump();
                    let r = self.parse_unary()?;
                    left = format!("Math.floor({left} / {r})");
                }
                Tok::Percent => {
                    self.bump();
                    let r = self.parse_unary()?;
                    left = format!("(((({left}) % ({r})) + ({r})) % ({r}))");
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<String, String> {
        match self.peek() {
            Tok::Not => {
                self.bump();
                let e = self.parse_unary()?;
                Ok(format!("(!__L_truthy({e}))"))
            }
            Tok::Minus => {
                self.bump();
                let e = self.parse_unary()?;
                Ok(format!("(-({e}))"))
            }
            Tok::Hash => {
                self.bump();
                let e = self.parse_unary()?;
                Ok(format!("__L_len({e})"))
            }
            _ => self.parse_pow(),
        }
    }

    fn parse_pow(&mut self) -> Result<String, String> {
        let base = self.parse_primary()?;
        if *self.peek() == Tok::Caret {
            self.bump();
            let exp = self.parse_unary()?;
            Ok(format!("Math.pow({base}, {exp})"))
        } else {
            Ok(base)
        }
    }

    fn parse_primary(&mut self) -> Result<String, String> {
        match self.peek().clone() {
            Tok::Nil => {
                self.bump();
                Ok("null".into())
            }
            Tok::True => {
                self.bump();
                Ok("true".into())
            }
            Tok::False => {
                self.bump();
                Ok("false".into())
            }
            Tok::Number(n) => {
                self.bump();
                Ok(n)
            }
            Tok::Str(s) => {
                self.bump();
                Ok(js_quote(&s))
            }
            Tok::Function => {
                self.bump();
                let (params, body) = self.parse_fn_body()?;
                Ok(format!("(function({params}) {{\n{body}\n}})"))
            }
            Tok::LBrace => self.parse_table(),
            _ => self.parse_prefix_expr(),
        }
    }

    fn parse_table(&mut self) -> Result<String, String> {
        self.expect(&Tok::LBrace)?;
        let mut seq = Vec::new();
        let mut map = Vec::new();
        while *self.peek() != Tok::RBrace {
            if *self.peek() == Tok::LBracket {
                self.bump();
                let k = self.parse_expr()?;
                self.expect(&Tok::RBracket)?;
                self.expect(&Tok::Eq)?;
                let v = self.parse_expr()?;
                map.push(k);
                map.push(v);
            } else if matches!(self.peek(), Tok::Ident(_)) && *self.peek2() == Tok::Eq {
                let k = self.expect_ident()?;
                self.expect(&Tok::Eq)?;
                let v = self.parse_expr()?;
                map.push(js_quote(&k));
                map.push(v);
            } else {
                seq.push(self.parse_expr()?);
            }
            if matches!(self.peek(), Tok::Comma | Tok::Semi) {
                self.bump();
            } else {
                break;
            }
        }
        self.expect(&Tok::RBrace)?;
        if map.is_empty() {
            Ok(format!("__L_tbl([{}])", seq.join(", ")))
        } else {
            Ok(format!(
                "__L_tbl([{}], [{}])",
                seq.join(", "),
                map.join(", ")
            ))
        }
    }

    fn parse_prefix_expr(&mut self) -> Result<String, String> {
        let mut expr = match self.peek().clone() {
            Tok::Ident(name) => {
                self.bump();
                name
            }
            Tok::LParen => {
                self.bump();
                let inner = self.parse_expr()?;
                self.expect(&Tok::RParen)?;
                format!("({inner})")
            }
            other => return Err(format!("unexpected token {other:?}")),
        };
        loop {
            match self.peek().clone() {
                Tok::Dot => {
                    self.bump();
                    let f = self.expect_ident()?;
                    expr = format!("{expr}.{f}");
                }
                Tok::LBracket => {
                    self.bump();
                    let k = self.parse_expr()?;
                    self.expect(&Tok::RBracket)?;
                    expr = format!("{expr}[{k}]");
                }
                Tok::Colon => {
                    self.bump();
                    let m = self.expect_ident()?;
                    let args = self.parse_call_args()?;
                    let t = self.fresh();
                    let arg_list = if args.is_empty() {
                        t.clone()
                    } else {
                        format!("{t}, {}", args.join(", "))
                    };
                    expr = format!("((({t}) => {t}.{m}({arg_list}))({expr}))");
                }
                Tok::LParen | Tok::Str(_) | Tok::LBrace => {
                    let args = self.parse_call_args()?;
                    expr = format!("{expr}({})", args.join(", "));
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_call_args(&mut self) -> Result<Vec<String>, String> {
        match self.peek().clone() {
            Tok::LParen => {
                self.bump();
                let args = if *self.peek() == Tok::RParen {
                    Vec::new()
                } else {
                    self.parse_expr_list()?
                };
                self.expect(&Tok::RParen)?;
                Ok(args)
            }
            Tok::Str(s) => {
                self.bump();
                Ok(vec![js_quote(&s)])
            }
            Tok::LBrace => Ok(vec![self.parse_table()?]),
            other => Err(format!("expected call arguments, found {other:?}")),
        }
    }
}

fn js_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn compile_lua_to_js(src: &str) -> Result<String, String> {
    let toks = lex(src)?;
    let mut p = Parser {
        toks,
        pos: 0,
        out: String::with_capacity(LUA_PRELUDE.len() + src.len() * 2),
        tmp: 0,
    };
    p.out.push_str(LUA_PRELUDE);
    p.out.push_str("\n(function(){\n");
    p.parse_block()?;
    if *p.peek() != Tok::Eof {
        return Err(format!("unexpected trailing token {:?}", p.peek()));
    }
    p.out.push_str("\n})();\n");
    Ok(p.out)
}
