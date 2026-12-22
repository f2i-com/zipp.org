//! `macro_rules!`: match a call against the rules of a macro and write out the
//! body of the first rule that fits.

use crate::ast::MacroRule;
use crate::parser::Parser;
use crate::token::{keyword_text, Token, TokenKind};
use crate::Limits;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// The macros that a place in the source can call.
pub type MacroScope = Rc<HashMap<String, Rc<Vec<MacroRule>>>>;

/// Position of parentheses that keep an expression together. They are not part
/// of the source, so `stringify!` leaves them out.
pub const GROUP: u32 = u32::MAX;

enum Tree {
    Token(Token),
    /// `$name` with its fragment kind, which a body does not have.
    Var(String, String),
    Repeat {
        body: Vec<Tree>,
        sep: Option<Token>,
        op: TokenKind,
    },
}

enum Bound {
    One(Vec<Token>),
    Many(Vec<Rc<Bound>>),
}

type Binds = HashMap<String, Rc<Bound>>;

/// The tokens that `input` expands to. `leaks` is set when the expansion
/// becomes part of a block, where its variables must not be seen by the code
/// that follows. `id` is a different number for every expansion.
pub(crate) fn expand(rules: &[MacroRule], input: &[Token], leaks: bool, id: usize) -> Result<Vec<Token>, String> {
    let input = with_eof(input);
    let mut m = Matcher {
        p: Parser::new("", input.clone(), Limits::DEFAULT),
        input,
    };
    for rule in rules {
        let mut binds = Binds::new();
        let pattern = trees(&rule.matcher, true)?;
        if m.sequence(&pattern, 0, &mut binds) == Some(m.input.len() - 1) {
            let mut w = Writer {
                renames: renames(&rule.body, &binds, leaks, id),
                braces: Vec::new(),
                out: Vec::new(),
            };
            w.write(&trees(&rule.body, false)?, &binds)?;
            return Ok(w.out);
        }
    }
    Err("no rule fits the arguments".into())
}

pub(crate) fn with_eof(tokens: &[Token]) -> Vec<Token> {
    let mut v = tokens.to_vec();
    if !matches!(v.last(), Some(t) if t.kind == TokenKind::Eof) {
        let end = v.last().map_or(0, |t| t.span.end);
        v.push(Token::new(TokenKind::Eof, end, end));
    }
    v
}

/// Position after the group that opens at `at`.
pub(crate) fn group_end(tokens: &[Token], at: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, t) in tokens.iter().enumerate().skip(at) {
        match t.kind {
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => depth = depth.checked_sub(1)?,
            _ => {}
        }
        if depth == 0 {
            return Some(i + 1);
        }
    }
    None
}

/// Keep `tokens` together as one operand.
pub(crate) fn grouped(mut tokens: Vec<Token>) -> Vec<Token> {
    let whole = matches!(tokens.first(), Some(t) if t.kind == TokenKind::LParen && t.span.start == GROUP)
        && group_end(&tokens, 0) == Some(tokens.len());
    if tokens.len() != 1 && !whole {
        tokens.insert(0, Token::new(TokenKind::LParen, GROUP, GROUP));
        tokens.push(Token::new(TokenKind::RParen, GROUP, GROUP));
    }
    tokens
}

fn word(kind: &TokenKind) -> Option<String> {
    match kind {
        TokenKind::Ident(s) => Some(s.clone()),
        k => keyword_text(k).map(str::to_owned),
    }
}

fn trees(tokens: &[Token], matcher: bool) -> Result<Vec<Tree>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(t) = tokens.get(i) {
        i += 1;
        let next = tokens.get(i).map(|t| &t.kind);
        match (&t.kind, next) {
            (TokenKind::Dollar, Some(TokenKind::LParen)) => {
                let end = group_end(tokens, i).ok_or("unbalanced `$(`")?;
                let body = trees(&tokens[i + 1..end - 1], matcher)?;
                i = end;
                let is_op = |t: Option<&Token>| {
                    matches!(t.map(|t| &t.kind), Some(TokenKind::Star | TokenKind::Plus | TokenKind::Question))
                };
                // `$(..)+*` repeats with `+` in between.
                let mut sep = None;
                if !is_op(tokens.get(i)) || is_op(tokens.get(i + 1)) && t_adjacent(tokens, i) {
                    sep = tokens.get(i).cloned();
                    i += 1;
                }
                if !is_op(tokens.get(i)) {
                    return Err("expected one of `*`, `+` and `?` after `$(...)`".into());
                }
                let op = tokens[i].kind.clone();
                i += 1;
                out.push(Tree::Repeat { body, sep, op });
            }
            (TokenKind::Dollar, Some(TokenKind::Crate)) => {
                out.push(Tree::Token(tokens[i].clone()));
                i += 1;
            }
            (TokenKind::Dollar, Some(k)) if word(k).is_some() => {
                let name = word(k).unwrap_or_default();
                i += 1;
                let mut kind = String::new();
                if matcher {
                    if let (Some(TokenKind::Colon), Some(TokenKind::Ident(k))) =
                        (tokens.get(i).map(|t| &t.kind), tokens.get(i + 1).map(|t| &t.kind))
                    {
                        kind = k.clone();
                        i += 2;
                    } else {
                        return Err(format!("missing fragment specifier of `${name}`"));
                    }
                }
                out.push(Tree::Var(name, kind));
            }
            _ => out.push(Tree::Token(t.clone())),
        }
    }
    Ok(out)
}

/// Whether the token after `at` belongs to the same repetition operator.
fn t_adjacent(tokens: &[Token], at: usize) -> bool {
    tokens[at].span.end == tokens[at + 1].span.start
}

fn variables(trees: &[Tree], out: &mut Vec<String>) {
    for t in trees {
        match t {
            Tree::Token(_) => {}
            Tree::Var(n, _) => out.push(n.clone()),
            Tree::Repeat { body, .. } => variables(body, out),
        }
    }
}

struct Matcher {
    input: Vec<Token>,
    /// A parser for the same tokens. It splits `>>` in place.
    p: Parser<'static>,
}

impl Matcher {
    fn kind(&self, at: usize) -> &TokenKind {
        &self.p.tokens[at.min(self.p.tokens.len() - 1)].kind
    }

    /// Match `pattern` at `at` and return the position after it.
    fn sequence(&mut self, pattern: &[Tree], mut at: usize, binds: &mut Binds) -> Option<usize> {
        for t in pattern {
            match t {
                Tree::Token(t) => {
                    if *self.kind(at) != t.kind {
                        return None;
                    }
                    at += 1;
                }
                Tree::Var(name, kind) => {
                    let end = self.fragment(kind, at)?;
                    let mut tokens = self.input[at..end].to_vec();
                    if self.p.tokens[end].kind != self.input[end].kind {
                        tokens.push(Token::new(TokenKind::Gt, 0, 0));
                    }
                    if kind.starts_with("expr") {
                        tokens = grouped(tokens);
                    }
                    binds.insert(name.clone(), Rc::new(Bound::One(tokens)));
                    at = end;
                }
                Tree::Repeat { body, sep, op } => {
                    let mut names = Vec::new();
                    variables(body, &mut names);
                    let mut lists: HashMap<String, Vec<Rc<Bound>>> =
                        names.into_iter().map(|n| (n, Vec::new())).collect();
                    let mut n = 0usize;
                    loop {
                        let mut from = at;
                        if let (Some(s), true) = (sep, n > 0) {
                            if *self.kind(from) != s.kind {
                                break;
                            }
                            from += 1;
                        }
                        let mut one = Binds::new();
                        let Some(end) = self.sequence(body, from, &mut one) else { break };
                        if end == from {
                            break;
                        }
                        for (k, v) in one {
                            lists.entry(k).or_default().push(v);
                        }
                        at = end;
                        n += 1;
                        if *op == TokenKind::Question {
                            break;
                        }
                    }
                    if *op == TokenKind::Plus && n == 0 {
                        return None;
                    }
                    binds.extend(lists.into_iter().map(|(k, v)| (k, Rc::new(Bound::Many(v)))));
                }
            }
        }
        Some(at)
    }

    /// Position after the fragment that starts at `at`.
    fn fragment(&mut self, kind: &str, at: usize) -> Option<usize> {
        let first = self.kind(at).clone();
        let closes = matches!(
            first,
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace | TokenKind::Eof
        );
        if closes && kind != "vis" {
            return None;
        }
        let opens = matches!(first, TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace);
        match kind {
            "ident" => return (word(&first)? != "_").then_some(at + 1),
            "lifetime" => return matches!(first, TokenKind::Lifetime(_)).then_some(at + 1),
            "tt" if !opens => return Some(at + 1),
            "tt" => return group_end(&self.p.tokens, at),
            "block" => {
                return if first == TokenKind::LBrace {
                    group_end(&self.p.tokens, at)
                } else {
                    None
                }
            }
            "literal" => {
                let at = at + usize::from(first == TokenKind::Minus);
                return matches!(
                    self.kind(at),
                    TokenKind::Int(..)
                        | TokenKind::Float(..)
                        | TokenKind::Char(_)
                        | TokenKind::Byte(_)
                        | TokenKind::Str(_)
                        | TokenKind::ByteStr(_)
                        | TokenKind::True
                        | TokenKind::False
                )
                .then_some(at + 1);
            }
            "stmt" => {
                // Up to the semicolon.
                let mut end = at;
                while !matches!(self.kind(end), TokenKind::Semi | TokenKind::Eof) {
                    end = match self.kind(end) {
                        TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => group_end(&self.p.tokens, end)?,
                        TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => return None,
                        _ => end + 1,
                    };
                }
                return (end > at).then_some(end);
            }
            _ => {}
        }
        let p = &mut self.p;
        p.pos = at;
        p.depth = 0;
        let ok = match kind {
            "expr" | "expr_2021" => p.parse_expr().is_ok(),
            "ty" => p.parse_type_no_bounds().is_ok(),
            "pat" => p.parse_pat().is_ok(),
            "pat_param" => p.parse_pat_no_or().is_ok(),
            "path" => p.parse_path(true).is_ok(),
            "item" => p.parse_item().is_ok(),
            "vis" => p.parse_visibility().is_ok(),
            "meta" => {
                p.parse_path(false).is_ok()
                    && match p.peek_kind() {
                        TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => p.parse_delimited_tokens().is_ok(),
                        TokenKind::Eq => {
                            p.bump();
                            p.parse_expr().is_ok()
                        }
                        _ => true,
                    }
            }
            _ => false,
        };
        let end = p.pos.min(self.input.len() - 1);
        let whole = if ok { end } else { end + 1 };
        p.tokens[at..whole].clone_from_slice(&self.input[at..whole]);
        ok.then_some(end)
    }
}

struct Writer {
    renames: HashMap<String, String>,
    /// For each open brace, whether it holds the fields of a struct.
    braces: Vec<bool>,
    out: Vec<Token>,
}

impl Writer {
    fn write(&mut self, body: &[Tree], binds: &Binds) -> Result<(), String> {
        for (i, t) in body.iter().enumerate() {
            match t {
                Tree::Token(t) => self.token(t, body.get(i + 1)),
                Tree::Var(name, _) => match binds.get(name).map(|b| &**b) {
                    Some(Bound::One(tokens)) => self.out.extend_from_slice(tokens),
                    Some(Bound::Many(_)) => return Err(format!("variable `{name}` is still repeating at this depth")),
                    // It can belong to a macro that the body defines.
                    None => {
                        self.out.push(Token::new(TokenKind::Dollar, 0, 0));
                        self.out.push(Token::new(TokenKind::Ident(name.clone()), 0, 0));
                    }
                },
                Tree::Repeat { body, sep, .. } => {
                    let mut names = Vec::new();
                    variables(body, &mut names);
                    let mut n = None;
                    let mut lists = Vec::new();
                    for name in names {
                        let Some(b) = binds.get(&name) else { continue };
                        let Bound::Many(list) = &**b else { continue };
                        if *n.get_or_insert(list.len()) != list.len() {
                            return Err(format!("variable `{name}` repeats a different number of times"));
                        }
                        lists.push((name, b.clone()));
                    }
                    let n = n.ok_or("a repetition contains no variable that repeats")?;
                    let mut inner: Binds = binds.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                    for i in 0..n {
                        if let (Some(s), true) = (sep, i > 0) {
                            self.out.push(s.clone());
                        }
                        for (name, b) in &lists {
                            if let Bound::Many(list) = &**b {
                                inner.insert(name.clone(), list[i].clone());
                            }
                        }
                        self.write(body, &inner)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn token(&mut self, t: &Token, next: Option<&Tree>) {
        let next = match next {
            Some(Tree::Token(t)) => Some(&t.kind),
            _ => None,
        };
        let last = self.out.last().map(|t| &t.kind);
        match &t.kind {
            TokenKind::LBrace => {
                let fields = match last {
                    Some(TokenKind::Ident(s)) => s.starts_with(char::is_uppercase),
                    Some(TokenKind::SelfUpper) => true,
                    _ => false,
                };
                self.braces.push(fields);
            }
            TokenKind::RBrace => {
                self.braces.pop();
            }
            TokenKind::Ident(s) => {
                let member = last == Some(&TokenKind::Dot)
                    || matches!(next, Some(TokenKind::ColonColon | TokenKind::Bang))
                    || last == Some(&TokenKind::ColonColon);
                let in_fields = self.braces.last() == Some(&true)
                    && matches!(last, Some(TokenKind::LBrace | TokenKind::Comma));
                if let (Some(new), false) = (self.renames.get(s), member) {
                    if !(in_fields && next == Some(&TokenKind::Colon)) {
                        let new = Token::new(TokenKind::Ident(new.clone()), t.span.start, t.span.end);
                        // `S { x }` is short for `S { x: x }`.
                        if in_fields && matches!(next, Some(TokenKind::Comma | TokenKind::RBrace)) {
                            self.out.push(t.clone());
                            self.out.push(Token::new(TokenKind::Colon, t.span.end, t.span.end));
                        }
                        self.out.push(new);
                        return;
                    }
                }
            }
            // A format string can name the variables too.
            TokenKind::Str(s) if s.contains('{') && !self.renames.is_empty() => {
                let mut text = s.clone();
                for (old, new) in &self.renames {
                    for end in ["}", ":"] {
                        text = text.replace(&format!("{{{old}{end}"), &format!("{{{new}{end}"));
                    }
                }
                self.out.push(Token::new(TokenKind::Str(text), t.span.start, t.span.end));
                return;
            }
            _ => {}
        }
        self.out.push(t.clone());
    }
}

/// New names for the variables that the body of a macro declares itself. The
/// arguments of the call cannot refer to them, and neither can the code after
/// the call.
fn renames(body: &[Token], binds: &Binds, leaks: bool, id: usize) -> HashMap<String, String> {
    fn names(b: &Bound, out: &mut HashSet<String>) {
        match b {
            Bound::One(tokens) => out.extend(tokens.iter().filter_map(|t| match &t.kind {
                TokenKind::Ident(s) => Some(s.clone()),
                _ => None,
            })),
            Bound::Many(list) => list.iter().for_each(|b| names(b, out)),
        }
    }
    let mut used = HashSet::new();
    binds.values().for_each(|b| names(b, &mut used));
    let mut own = Vec::new();
    for (i, t) in body.iter().enumerate() {
        let from = i + 1;
        match t.kind {
            TokenKind::Let => declared(body, from, &[TokenKind::Eq, TokenKind::Semi], leaks, &mut own),
            TokenKind::For => declared(body, from, &[TokenKind::In, TokenKind::LBrace], false, &mut own),
            TokenKind::Pipe => {
                let starts = i == 0
                    || matches!(
                        body[i - 1].kind,
                        TokenKind::LParen
                            | TokenKind::Comma
                            | TokenKind::Eq
                            | TokenKind::LBrace
                            | TokenKind::Semi
                            | TokenKind::Move
                            | TokenKind::FatArrow
                    );
                if starts {
                    declared(body, from, &[TokenKind::Pipe], false, &mut own);
                }
            }
            TokenKind::FatArrow => {
                let mut start = i;
                let mut depth = 0usize;
                while start > 0 {
                    match body[start - 1].kind {
                        TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace if depth > 0 || start == i => depth += 1,
                        TokenKind::RParen | TokenKind::RBracket => depth += 1,
                        TokenKind::LParen | TokenKind::LBracket if depth > 0 => depth -= 1,
                        TokenKind::LBrace if depth > 0 => depth -= 1,
                        TokenKind::Comma | TokenKind::LBrace | TokenKind::RBrace if depth == 0 => break,
                        _ => {}
                    }
                    start -= 1;
                }
                declared(body, start, &[TokenKind::If, TokenKind::FatArrow], false, &mut own);
            }
            _ => {}
        }
    }
    own.into_iter()
        .filter(|(name, always)| *always || used.contains(name))
        .map(|(name, _)| {
            let new = format!("{name}__{id}");
            (name, new)
        })
        .collect()
}

/// Collect the variables of the pattern that starts at `at`.
fn declared(body: &[Token], mut at: usize, stop: &[TokenKind], always: bool, out: &mut Vec<(String, bool)>) {
    let mut depth = 0usize;
    let mut in_type = false;
    while let Some(t) = body.get(at) {
        if depth == 0 && stop.contains(&t.kind) {
            return;
        }
        let next = body.get(at + 1).map(|t| &t.kind);
        let after = at > 0 && matches!(body[at - 1].kind, TokenKind::Dollar | TokenKind::ColonColon | TokenKind::Dot);
        match &t.kind {
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace if depth == 0 => return,
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => depth -= 1,
            // The type of a variable or of a closure parameter.
            TokenKind::Colon if depth == 0 => in_type = true,
            TokenKind::Comma if depth == 0 => in_type = false,
            TokenKind::Ident(s)
                if !in_type
                    && !after
                    && s != "_"
                    && s.starts_with(|c: char| c.is_lowercase() || c == '_')
                    && !matches!(
                        next,
                        Some(TokenKind::LParen | TokenKind::LBrace | TokenKind::ColonColon | TokenKind::Bang)
                    )
                    && !(depth > 0 && next == Some(&TokenKind::Colon)) =>
            {
                out.push((s.clone(), always));
            }
            _ => {}
        }
        at += 1;
    }
}
