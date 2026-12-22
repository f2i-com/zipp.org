//! `#[derive(Error)]` of the `thiserror` crate, written out as the items it
//! stands for.

use super::Parser;
use crate::ast::*;
use crate::lexer::Lexer;
use crate::token::{Span, Token, TokenKind};
use crate::ParseError;

/// A struct, or one variant of an enum.
struct Shape<'t> {
    path: String,
    attrs: &'t [Attribute],
    /// The names that a pattern gives the fields, with their attributes.
    fields: Vec<(String, &'t [Attribute])>,
    named: bool,
}

impl<'t> Shape<'t> {
    fn new(path: String, attrs: &'t [Attribute], fields: &'t StructFields) -> Self {
        let named = matches!(fields, StructFields::Named(_));
        let fields = match fields {
            StructFields::Named(list) => list.iter().map(|f| (f.name.clone(), &f.attrs[..])).collect(),
            StructFields::Tuple(list) => list.iter().enumerate().map(|(i, f)| (format!("_{i}"), &f.attrs[..])).collect(),
            StructFields::Unit => Vec::new(),
        };
        Self { path, attrs, fields, named }
    }

    fn pattern(&self) -> String {
        let names: Vec<&str> = self.fields.iter().map(|(n, _)| n.as_str()).collect();
        match (self.named, names.is_empty()) {
            (true, _) => format!("{} {{ {} }}", self.path, names.join(", ")),
            (false, true) => self.path.clone(),
            (false, false) => format!("{}({})", self.path, names.join(", ")),
        }
    }

    /// The field that holds the error behind this one.
    fn source(&self) -> Option<&str> {
        let marked = |(name, attrs): &&(String, &[Attribute])| name == "source" || find(attrs, "from").or(find(attrs, "source")).is_some();
        self.fields.iter().find(marked).map(|(n, _)| n.as_str())
    }
}

fn find<'a>(attrs: &'a [Attribute], name: &str) -> Option<&'a Attribute> {
    attrs.iter().find(|a| a.path.len() == 1 && a.path[0] == name)
}

/// Name the fields that a format string refers to by number.
fn name_fields(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..=at]);
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix('{') {
            out.push('{');
            rest = after;
        } else if rest.starts_with(|c: char| c.is_ascii_digit()) {
            out.push('_');
        }
    }
    out + rest
}

impl Parser<'_> {
    /// Put the implementations that `#[derive(Error)]` makes for a type after
    /// the type.
    pub(super) fn derive_error(&mut self, attrs: &[Attribute], kind: &ItemKind, span: Span) -> Result<(), ParseError> {
        let derived = attrs.iter().any(|a| {
            matches!(&a.args, AttrArgs::Delimited(toks) if a.path.last().is_some_and(|p| p == "derive")
                && toks.iter().any(|t| matches!(&t.kind, TokenKind::Ident(s) if s == "Error")))
        });
        let (name, generics, shapes) = match kind {
            _ if !derived => return Ok(()),
            ItemKind::Struct(s) => (&s.name, &s.generics, vec![Shape::new(s.name.clone(), attrs, &s.fields)]),
            ItemKind::Enum(e) => {
                let shape = |v| -> Shape { let v: &EnumVariant = v; Shape::new(format!("{}::{}", e.name, v.name), &v.attrs, &v.fields) };
                (&e.name, &e.generics, e.variants.iter().map(shape).collect())
            }
            _ => return Ok(()),
        };
        let names: Vec<&str> = generics.params.iter().map(|p| p.name.as_str()).collect();
        let (bounds, params) = match names.is_empty() {
            true => (String::new(), String::new()),
            false => (
                format!("<{}>", names.iter().map(|n| format!("{n}: ::std::fmt::Display + ::std::fmt::Debug")).collect::<Vec<_>>().join(", ")),
                format!("<{}>", names.join(", ")),
            ),
        };
        let mut new = Vec::new();
        let code = |out: &mut Vec<Token>, text: &str| -> Result<(), ParseError> {
            let mut toks = Lexer::new(text, self.limits.max_tokens).tokenize()?;
            toks.pop();
            out.extend(toks);
            Ok(())
        };
        if shapes.iter().any(|s| find(s.attrs, "error").is_some()) {
            code(&mut new, &format!(
                "impl{bounds} ::std::fmt::Display for {name}{params} {{ fn fmt(&self, __f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {{ match self {{"
            ))?;
            for s in &shapes {
                let Some(attr) = find(s.attrs, "error").or(find(attrs, "error")) else {
                    return Err(ParseError::new(format!("missing #[error(\"...\")] display attribute of `{}`", s.path), span));
                };
                let AttrArgs::Delimited(args) = &attr.args else {
                    return Err(ParseError::new("expected attribute arguments in parentheses: #[error(...)]", attr.span));
                };
                code(&mut new, &format!("{} => ", s.pattern()))?;
                match args.first().map(|t| &t.kind) {
                    Some(TokenKind::Str(text)) => {
                        code(&mut new, "write!(__f,")?;
                        new.push(Token { kind: TokenKind::Str(name_fields(text)), span: args[0].span });
                        new.extend(field_args(&args[1..]));
                        code(&mut new, "),")?;
                    }
                    Some(TokenKind::Ident(word)) if word == "transparent" && !s.fields.is_empty() => {
                        code(&mut new, &format!("::std::fmt::Display::fmt({}, __f),", s.source().unwrap_or(&s.fields[0].0)))?;
                    }
                    Some(TokenKind::Ident(word)) if word == "fmt" && args.len() > 2 => {
                        new.extend_from_slice(&args[2..]);
                        let list: String = s.fields.iter().map(|(n, _)| format!("{n}, ")).collect();
                        code(&mut new, &format!("({list}__f),"))?;
                    }
                    _ => return Err(ParseError::new("ZIPP does not support this form of #[error(...)]", attr.span)),
                }
            }
            if shapes.is_empty() {
                code(&mut new, "_ => Ok(())")?;
            }
            code(&mut new, "} } }")?;
        }
        if shapes.iter().any(|s| s.source().is_some()) {
            code(&mut new, &format!(
                "impl{bounds} ::std::error::Error for {name}{params} {{ fn source(&self) -> Option<&(dyn ::std::error::Error + 'static)> {{ match self {{"
            ))?;
            for s in &shapes {
                let through = find(s.attrs, "error").is_some_and(
                    |a| matches!(&a.args, AttrArgs::Delimited(t) if matches!(t.first().map(|t| &t.kind), Some(TokenKind::Ident(w)) if w == "transparent")),
                );
                let value = match s.source() {
                    Some(f) if through => format!("{f}.source()"),
                    Some(f) => format!("Some({f})"),
                    None => "None".to_owned(),
                };
                code(&mut new, &format!("{} => {value},", s.pattern()))?;
            }
            code(&mut new, "} } }")?;
        }
        for t in &mut new {
            t.span = span;
        }
        self.tokens.splice(self.pos..self.pos, new);
        Ok(())
    }
}

/// The arguments after the format string. `.0` and `.name` are fields there.
fn field_args(args: &[Token]) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::with_capacity(args.len());
    let mut at = 0;
    while at < args.len() {
        let t = &args[at];
        // A dot that has no value before it.
        let bare = t.kind == TokenKind::Dot
            && !matches!(
                at.checked_sub(1).map(|i| &args[i].kind),
                Some(TokenKind::Ident(_) | TokenKind::Int(..) | TokenKind::Str(_) | TokenKind::SelfLower)
                    | Some(TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace | TokenKind::Question)
            );
        match args.get(at + 1).map(|n| &n.kind) {
            Some(TokenKind::Int(n, _)) if bare => out.push(Token { kind: TokenKind::Ident(format!("_{n}")), span: t.span }),
            Some(TokenKind::Ident(n)) if bare => out.push(Token { kind: TokenKind::Ident(n.clone()), span: t.span }),
            _ => {
                out.push(t.clone());
                at += 1;
                continue;
            }
        }
        at += 2;
    }
    out
}
