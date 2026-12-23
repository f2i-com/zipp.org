//! `zipp-rsparse` — ZIPP's pure-Rust (`#![forbid(unsafe_code)]`) Rust lexer and parser.

#![forbid(unsafe_code)]

pub mod ast;
pub mod lexer;
mod locals;
pub mod mbe;
pub mod parser;
pub mod token;

use mbe::MacroScope;
use std::fmt;
use token::Span;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_tokens: usize,
    pub max_depth: usize,
}

impl Limits {
    pub const DEFAULT: Self = Self {
        max_tokens: 1_000_000,
        max_depth: 128,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Debug, Clone)]
pub struct ParseError {
    pub message: String,
    pub span: Span,
}

impl ParseError {
    pub fn new(message: impl Into<String>, span: Span) -> Self {
        Self {
            message: message.into(),
            span,
        }
    }

    pub fn format_with_source(&self, source: &str, filename: &str) -> String {
        let off = (self.span.start as usize).min(source.len());
        let mut line = 1usize;
        let mut col = 1usize;
        for &b in &source.as_bytes()[..off] {
            if b == b'\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
        }
        format!("{filename}:{line}:{col}: parse error: {}", self.message)
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "parse error at byte {}: {}", self.span.start, self.message)
    }
}

impl std::error::Error for ParseError {}

/// Parse a Rust source file into an [`ast::Crate`].
pub fn parse(source: &str, limits: Limits) -> Result<ast::Crate, ParseError> {
    parse_in(source, limits, &mut MacroScope::default())
}

/// Parse a source file that can call the macros of `scope`, and add its own.
pub fn parse_in(source: &str, limits: Limits, scope: &mut MacroScope) -> Result<ast::Crate, ParseError> {
    let mut tokens = lexer::Lexer::new(source, limits.max_tokens).tokenize()?;
    locals::separate(&mut tokens);
    let mut p = parser::Parser::new(source, tokens, limits);
    p.macros = scope.clone();
    let krate = p.parse_crate()?;
    *scope = p.macros;
    Ok(krate)
}

/// Parse an expression from the arguments of a macro.
pub fn parse_expr_tokens(
    source: &str,
    tokens: Vec<token::Token>,
    limits: Limits,
    scope: &MacroScope,
) -> Result<ast::Expr, ParseError> {
    let mut p = parser::Parser::new(source, mbe::with_eof(&tokens), limits);
    p.macros = scope.clone();
    let expr = p.parse_expr()?;
    Ok(expr)
}
