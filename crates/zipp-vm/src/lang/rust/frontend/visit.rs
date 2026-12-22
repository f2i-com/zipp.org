//! Generic traversal of the syntax tree, and the parsed form of macro calls.
//!
//! Type inference keys its results by node address, so every pass has to see
//! the same nodes. Macro arguments are therefore parsed once and kept.

use super::macros::{
    find_top_level_token, split_top_level_commas, tokens_to_source,
};
use super::scope::{extract_format_captures, CrateSymbols};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use zipp_rsparse::ast::*;
use zipp_rsparse::mbe::MacroScope;
use zipp_rsparse::token::{Token, TokenKind};
use zipp_rsparse::{parse_expr_tokens, Limits};

pub(super) enum Child<'a> {
    Expr(&'a Expr),
    Block(&'a Block),
}

/// Call `f` for the direct child expressions and blocks of `e`, in evaluation
/// order. Macro arguments are not visited, see `MacroTable`.
pub(super) fn children<'a>(e: &'a Expr, f: &mut dyn FnMut(Child<'a>)) {
    let cond = |c: &'a IfCond, f: &mut dyn FnMut(Child<'a>)| {
        fn go<'a>(c: &'a IfCond, f: &mut dyn FnMut(Child<'a>)) {
            match c {
                IfCond::Expr(e) | IfCond::Let { expr: e, .. } => f(Child::Expr(e)),
                IfCond::Chain(cs) => cs.iter().for_each(|c| go(c, f)),
            }
        }
        go(c, f)
    };
    match &e.kind {
        ExprKind::Literal(_)
        | ExprKind::Path(_)
        | ExprKind::QualifiedPath { .. }
        | ExprKind::Continue { .. }
        | ExprKind::MacroCall(_) => {}
        ExprKind::Tuple(es) | ExprKind::Array(es) => es.iter().for_each(|e| f(Child::Expr(e))),
        ExprKind::Repeat { elem: a, count: b }
        | ExprKind::Binary {
            left: a, right: b, ..
        }
        | ExprKind::Assign {
            left: a, right: b, ..
        }
        | ExprKind::Index {
            receiver: a,
            index: b,
        } => {
            f(Child::Expr(a));
            f(Child::Expr(b));
        }
        ExprKind::Struct { fields, rest, .. } => {
            fields.iter().for_each(|x| f(Child::Expr(&x.value)));
            if let Some(r) = rest {
                f(Child::Expr(r));
            }
        }
        ExprKind::Block(b)
        | ExprKind::UnsafeBlock(b)
        | ExprKind::AsyncBlock { block: b, .. }
        | ExprKind::Loop { body: b, .. } => f(Child::Block(b)),
        ExprKind::Unary { expr: a, .. }
        | ExprKind::Ref { expr: a, .. }
        | ExprKind::Cast { expr: a, .. }
        | ExprKind::Try(a)
        | ExprKind::Await(a)
        | ExprKind::Field { receiver: a, .. }
        | ExprKind::TupleIndex { receiver: a, .. }
        | ExprKind::Closure { body: a, .. } => f(Child::Expr(a)),
        ExprKind::Call { callee, args } => {
            f(Child::Expr(callee));
            args.iter().for_each(|a| f(Child::Expr(a)));
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            f(Child::Expr(receiver));
            args.iter().for_each(|a| f(Child::Expr(a)));
        }
        ExprKind::Range { start, end, .. } => {
            for e in [start, end].into_iter().flatten() {
                f(Child::Expr(e));
            }
        }
        ExprKind::If {
            cond: c,
            then_block,
            else_branch,
        } => {
            cond(c, f);
            f(Child::Block(then_block));
            if let Some(e) = else_branch {
                f(Child::Expr(e));
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            f(Child::Expr(scrutinee));
            for a in arms {
                if let Some(g) = &a.guard {
                    f(Child::Expr(g));
                }
                f(Child::Expr(&a.body));
            }
        }
        ExprKind::While { cond: c, body, .. } => {
            cond(c, f);
            f(Child::Block(body));
        }
        ExprKind::For { iter, body, .. } => {
            f(Child::Expr(iter));
            f(Child::Block(body));
        }
        ExprKind::Break { value: v, .. } | ExprKind::Return(v) => {
            if let Some(v) = v {
                f(Child::Expr(v));
            }
        }
    }
}

/// Direct child expressions and blocks of a block's statements, and its items.
pub(super) fn block_children<'a>(
    b: &'a Block,
    f: &mut dyn FnMut(Child<'a>),
    item: &mut dyn FnMut(&'a Item),
) {
    for s in &b.stmts {
        match &s.kind {
            StmtKind::Empty => {}
            StmtKind::Item(i) => item(i),
            StmtKind::Expr { expr, .. } => f(Child::Expr(expr)),
            StmtKind::Let {
                init, else_block, ..
            } => {
                if let Some(e) = init {
                    f(Child::Expr(e));
                }
                if let Some(b) = else_block {
                    f(Child::Block(b));
                }
            }
        }
    }
    if let Some(t) = &b.tail {
        f(Child::Expr(t));
    }
}

/// Visit `e` and every expression below it, macro arguments included.
pub(super) fn walk_expr(e: &Expr, macros: &MacroTable, f: &mut dyn FnMut(&Expr)) {
    f(e);
    if let ExprKind::MacroCall(mc) = &e.kind {
        if let Some(m) = macros.known(mc) {
            m.exprs().for_each(|e| walk_expr(e, macros, f));
        }
        return;
    }
    children(e, &mut |c| match c {
        Child::Expr(e) => walk_expr(e, macros, f),
        Child::Block(b) => walk_block(b, macros, f),
    });
}

pub(super) fn walk_block(b: &Block, macros: &MacroTable, f: &mut dyn FnMut(&Expr)) {
    let f = RefCell::new(f);
    block_children(
        b,
        &mut |c| match c {
            Child::Expr(e) => walk_expr(e, macros, &mut **f.borrow_mut()),
            Child::Block(b) => walk_block(b, macros, &mut **f.borrow_mut()),
        },
        &mut |_| {},
    );
}

pub(super) struct FormatArgs {
    pub template: Expr,
    pub literal: Option<String>,
    pub positional: Vec<Expr>,
    /// Explicit `name = value` arguments, then names captured by the template.
    pub named: Vec<(String, Expr)>,
}

/// A macro call with its arguments parsed.
pub(super) enum Mac {
    /// Replaced by this expression: `macro_rules!` and `matches!`.
    Expr(Expr),
    /// Arguments that are plain expressions.
    Args(Vec<Expr>),
    /// `vec![elem; count]`
    Repeat(Expr, Expr),
    /// `args, "template", ...`, with the leading arguments apart.
    Format(Vec<Expr>, Option<FormatArgs>),
    /// Fields of a `tracing` event and its message.
    Log(Vec<(String, Expr)>, Option<FormatArgs>),
    Json(Json),
    /// Anything with a syntax of its own. The emitter reads the tokens.
    Tokens,
}

/// Arguments of `json!`.
pub(super) enum Json {
    Null,
    Str(String),
    List(Vec<Json>),
    Object(Vec<(Json, Json)>),
    Expr(Expr),
}

impl Json {
    fn exprs<'a>(&'a self, out: &mut Vec<&'a Expr>) {
        match self {
            Self::Null | Self::Str(_) => {}
            Self::List(items) => items.iter().for_each(|i| i.exprs(out)),
            Self::Object(entries) => entries.iter().for_each(|(k, v)| {
                k.exprs(out);
                v.exprs(out);
            }),
            Self::Expr(e) => out.push(e),
        }
    }
}

impl FormatArgs {
    fn exprs(&self) -> impl Iterator<Item = &Expr> {
        std::iter::once(&self.template)
            .chain(&self.positional)
            .chain(self.named.iter().map(|(_, e)| e))
    }
}

impl Mac {
    pub fn exprs(&self) -> Box<dyn Iterator<Item = &Expr> + '_> {
        match self {
            Self::Expr(e) => Box::new(std::iter::once(e)),
            Self::Args(a) => Box::new(a.iter()),
            Self::Repeat(a, b) => Box::new([a, b].into_iter()),
            Self::Format(a, f) => Box::new(a.iter().chain(f.iter().flat_map(FormatArgs::exprs))),
            Self::Log(a, f) => Box::new(a.iter().map(|(_, e)| e).chain(f.iter().flat_map(FormatArgs::exprs))),
            Self::Json(j) => {
                let mut out = Vec::new();
                j.exprs(&mut out);
                Box::new(out.into_iter())
            }
            Self::Tokens => Box::new(std::iter::empty()),
        }
    }
}

/// Parsed macro calls by the address of the call. Nothing is ever removed, so
/// neither a call nor an expression inside one can move or be freed.
#[derive(Default)]
pub(super) struct MacroTable {
    calls: RefCell<HashMap<*const MacroCall, Rc<Mac>>>,
}

impl MacroTable {
    pub fn known(&self, mc: &MacroCall) -> Option<Rc<Mac>> {
        self.calls.borrow().get(&(mc as *const _)).cloned()
    }

    pub fn get(&self, mc: &MacroCall, syms: &CrateSymbols, source: &str) -> Result<Rc<Mac>, String> {
        if let Some(m) = self.known(mc) {
            return Ok(m);
        }
        let m = Rc::new(parse_macro(mc, syms, source)?);
        self.calls.borrow_mut().insert(mc, m.clone());
        Ok(m)
    }
}

/// Number of arguments before the format template of `name!`.
fn format_prefix(name: &str) -> Option<usize> {
    Some(match name {
        "println" | "print" | "eprintln" | "eprint" | "format" | "format_args" | "panic" | "todo"
        | "unimplemented" | "unreachable" | "anyhow" | "bail" => 0,
        "write" | "writeln" | "assert" | "debug_assert" | "ensure" => 1,
        "assert_eq" | "assert_ne" | "debug_assert_eq" | "debug_assert_ne" => 2,
        _ => return None,
    })
}

fn parse_macro(mc: &MacroCall, syms: &CrateSymbols, source: &str) -> Result<Mac, String> {
    let name = mc.path.last_ident();
    let mut scope = mc.scope.clone();
    if syms.macros.keys().any(|k| !scope.contains_key(k)) {
        let mut all = (*syms.macros).clone();
        all.extend(scope.iter().map(|(k, v)| (k.clone(), v.clone())));
        scope = Rc::new(all);
    }
    let parse = |tokens: Vec<Token>| {
        parse_expr_tokens(source, tokens, Limits::DEFAULT, &scope)
            .map_err(|e| format!("Rust macro `{name}!` argument error: {e}"))
    };
    if scope.contains_key(name) {
        let mut call = vec![token(TokenKind::Ident(name.to_owned())), token(TokenKind::Bang), token(TokenKind::LParen)];
        call.extend_from_slice(&mc.tokens);
        call.push(token(TokenKind::RParen));
        return parse_expr_tokens(source, call, Limits::DEFAULT, &scope)
            .map(Mac::Expr)
            .map_err(|e| format!("Rust macro `{name}!` expansion error: {}", e.message));
    }
    if let Some(prefix) = format_prefix(name) {
        let mut chunks = split_top_level_commas(&mc.tokens);
        chunks.retain(|c| !c.is_empty());
        if chunks.len() < prefix {
            return Err(format!("{name}! requires {prefix} argument(s)"));
        }
        let rest = chunks.split_off(prefix);
        let args = chunks.into_iter().map(parse).collect::<Result<_, _>>()?;
        let fmt = match rest.is_empty() {
            true => None,
            false => Some(parse_format(name, rest, source, &scope)?),
        };
        return Ok(Mac::Format(args, fmt));
    }
    match name {
        "vec" => {
            if let Some(semi) = find_top_level_token(&mc.tokens, &TokenKind::Semi) {
                return Ok(Mac::Repeat(
                    parse(mc.tokens[..semi].to_vec())?,
                    parse(mc.tokens[semi + 1..].to_vec())?,
                ));
            }
        }
        "dbg" | "join" | "try_join" => {}
        "matches" => {
            let comma = find_top_level_token(&mc.tokens, &TokenKind::Comma)
                .ok_or("matches! requires (expr, pat)")?;
            let mut pat = &mc.tokens[comma + 1..];
            if let Some((last, rest)) = pat.split_last() {
                if last.kind == TokenKind::Comma {
                    pat = rest;
                }
            }
            let arms = [(pat, vec![token(TokenKind::True)]), (&wild()[..], vec![token(TokenKind::False)])];
            // The parentheses allow a struct literal as the matched value.
            let mut value = vec![token(TokenKind::LParen)];
            value.extend_from_slice(&mc.tokens[..comma]);
            value.push(token(TokenKind::RParen));
            return parse(match_tokens(&value, &arms)).map(Mac::Expr);
        }
        "json" => return parse_json(&mc.tokens, &parse).map(Mac::Json),
        "info" | "warn" | "error" | "debug" | "trace" => return parse_log(name, &mc.tokens, source, &parse, &scope),
        "select" => return parse_select(&mc.tokens, &parse).map(Mac::Args),
        _ => return Ok(Mac::Tokens),
    }
    split_top_level_commas(&mc.tokens)
        .into_iter()
        .filter(|c| !c.is_empty())
        .map(parse)
        .collect::<Result<_, _>>()
        .map(Mac::Args)
}

fn token(kind: TokenKind) -> Token {
    Token::new(kind, 0, 0)
}

fn wild() -> [Token; 1] {
    [token(TokenKind::Ident("_".into()))]
}

/// `match scrutinee { pat => body, ... }`
fn match_tokens(scrutinee: &[Token], arms: &[(&[Token], Vec<Token>)]) -> Vec<Token> {
    let mut out = vec![token(TokenKind::Match)];
    out.extend_from_slice(scrutinee);
    out.push(token(TokenKind::LBrace));
    for (pat, body) in arms {
        out.extend_from_slice(pat);
        out.push(token(TokenKind::FatArrow));
        out.extend(body.iter().cloned());
        out.push(token(TokenKind::Comma));
    }
    out.push(token(TokenKind::RBrace));
    out
}

fn parse_format(
    name: &str,
    chunks: Vec<Vec<Token>>,
    source: &str,
    scope: &MacroScope,
) -> Result<FormatArgs, String> {
    let parse = |tokens: Vec<Token>, what: &str| {
        parse_expr_tokens(source, tokens, Limits::DEFAULT, scope)
            .map_err(|e| format!("{name}! {what} error: {e}"))
    };
    let mut chunks = chunks.into_iter();
    let template = parse(chunks.next().unwrap_or_default(), "template")?;
    let literal = match &template.kind {
        ExprKind::Literal(Literal::Str(s)) => Some(s.clone()),
        _ => None,
    };
    let mut positional = Vec::new();
    let mut named: Vec<(String, Expr)> = Vec::new();
    for chunk in chunks {
        match (&chunk[0].kind, chunk.get(1).map(|t| &t.kind)) {
            (TokenKind::Ident(k), Some(TokenKind::Eq)) => {
                let k = k.clone();
                named.push((k, parse(chunk[2..].to_vec(), "named argument")?));
            }
            _ => positional.push(parse(chunk, "argument")?),
        }
    }
    for cap in literal.iter().flat_map(|s| extract_format_captures(s)) {
        if !named.iter().any(|(k, _)| *k == cap) {
            let e = Expr {
                kind: ExprKind::Path(Path::simple(cap.clone(), template.span)),
                span: template.span,
            };
            named.push((cap, e));
        }
    }
    Ok(FormatArgs {
        template,
        literal,
        positional,
        named,
    })
}

type Parse<'a> = &'a dyn Fn(Vec<Token>) -> Result<Expr, String>;

fn parse_json(tokens: &[Token], parse: Parse) -> Result<Json, String> {
    let (first, last) = match tokens {
        [] => return Ok(Json::Null),
        [t] => match &t.kind {
            TokenKind::Ident(s) if s == "null" => return Ok(Json::Null),
            TokenKind::Str(s) => return Ok(Json::Str(s.clone())),
            _ => return parse(tokens.to_vec()).map(Json::Expr),
        },
        [a, .., b] => (&a.kind, &b.kind),
    };
    let entries = || {
        let mut parts = split_top_level_commas(&tokens[1..tokens.len() - 1]);
        parts.retain(|p| !p.is_empty());
        parts
    };
    match (first, last) {
        (TokenKind::LBrace, TokenKind::RBrace) => entries()
            .iter()
            .map(|e| {
                let colon = find_top_level_token(e, &TokenKind::Colon).ok_or("json! object entry missing `:`")?;
                Ok((parse_json(&e[..colon], parse)?, parse_json(&e[colon + 1..], parse)?))
            })
            .collect::<Result<_, String>>()
            .map(Json::Object),
        (TokenKind::LBracket, TokenKind::RBracket) => entries()
            .iter()
            .map(|e| parse_json(e, parse))
            .collect::<Result<_, _>>()
            .map(Json::List),
        _ => parse(tokens.to_vec()).map(Json::Expr),
    }
}

/// `tracing` events: structured fields (`target: "..."`, `key = %val`,
/// `key = ?val`, `key = val`, `%val`, `?val`, bare `ident`) before an optional
/// format message.
fn parse_log(name: &str, tokens: &[Token], source: &str, parse: Parse, scope: &MacroScope) -> Result<Mac, String> {
    let mut chunks = split_top_level_commas(tokens);
    chunks.retain(|c| !c.is_empty());
    let mut fields = Vec::new();
    let sigil = |t: Option<&Token>| matches!(t.map(|t| &t.kind), Some(TokenKind::Percent | TokenKind::Question));
    for (i, ch) in chunks.iter().enumerate() {
        let is_ident = matches!(ch[0].kind, TokenKind::Ident(_));
        // `target: expr` and `parent: expr` are not part of the message.
        if is_ident && matches!(ch.get(1).map(|t| &t.kind), Some(TokenKind::Colon)) {
            continue;
        }
        let eq = find_top_level_token(ch, &TokenKind::Eq);
        let (key, val) = match eq {
            Some(eq) if !matches!(ch[0].kind, TokenKind::Str(_)) => (&ch[..eq], &ch[eq + 1..]),
            _ if sigil(ch.first()) => (&ch[1..], &ch[..]),
            _ if is_ident && ch.len() == 1 => (&ch[..], &ch[..]),
            _ => {
                let fmt = parse_format(name, chunks[i..].to_vec(), source, scope)?;
                return Ok(Mac::Log(fields, Some(fmt)));
            }
        };
        let val = if sigil(val.first()) { &val[1..] } else { val };
        if !val.is_empty() {
            fields.push((tokens_to_source(source, key), parse(val.to_vec())?));
        }
    }
    Ok(Mac::Log(fields, None))
}

/// Each `pat = future => body` as `match (future).await { pat => body, _ => {} }`.
fn parse_select(tokens: &[Token], parse: Parse) -> Result<Vec<Expr>, String> {
    let mut arms = Vec::new();
    let mut rest = tokens;
    loop {
        while let [Token { kind: TokenKind::Comma | TokenKind::Semi, .. }, tail @ ..] = rest {
            rest = tail;
        }
        match rest {
            [] => return Ok(arms),
            [Token { kind: TokenKind::Ident(s), .. }, Token { kind: TokenKind::Semi, .. }, tail @ ..] if s == "biased" => {
                rest = tail;
                continue;
            }
            _ => {}
        }
        let eq = find_top_level_token(rest, &TokenKind::Eq).ok_or("select! arm missing `=`")?;
        let arrow = find_top_level_token(rest, &TokenKind::FatArrow).ok_or("select! arm missing `=>`")?;
        if arrow < eq {
            return Err("select! arm missing `=`".into());
        }
        let (pat, future, tail) = (&rest[..eq], &rest[eq + 1..arrow], &rest[arrow + 1..]);
        // A body is a block, or an expression up to the next comma.
        let end = if matches!(tail.first().map(|t| &t.kind), Some(TokenKind::LBrace)) {
            let mut depth = 0usize;
            tail.iter()
                .position(|t| {
                    match t.kind {
                        TokenKind::LBrace => depth += 1,
                        TokenKind::RBrace => depth -= 1,
                        _ => {}
                    }
                    depth == 0
                })
                .map_or(tail.len(), |i| i + 1)
        } else {
            find_top_level_token(tail, &TokenKind::Comma).unwrap_or(tail.len())
        };
        if end == 0 {
            return Err("select! arm missing body".into());
        }
        let mut awaited = vec![token(TokenKind::LParen)];
        awaited.extend_from_slice(future);
        awaited.extend([token(TokenKind::RParen), token(TokenKind::Dot), token(TokenKind::Await)]);
        let unit = vec![token(TokenKind::LBrace), token(TokenKind::RBrace)];
        let list = [(pat, tail[..end].to_vec()), (&wild()[..], unit)];
        arms.push(parse(match_tokens(&awaited, &list))?);
        rest = &tail[end..];
    }
}
