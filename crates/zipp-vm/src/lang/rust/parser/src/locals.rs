//! Types that are declared inside of a function.
//!
//! The compiler keeps all types of a module in one list. A struct, enum or
//! trait in a block whose name is also used elsewhere in the file, such as the
//! `struct V;` of several functions, gets a name of its own in that block
//! before the file is parsed. Only what follows its last `::` is ever shown,
//! which is the name as written.

use crate::token::{Token, TokenKind as T};
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq)]
enum Group {
    /// A file, `mod`, `impl` or `trait`.
    Items,
    Enum,
    /// The body of a function, or any other expression in braces.
    Block,
    /// `(..)` and `[..]`
    Inner,
}

struct Open {
    group: Group,
    /// Index of the first token inside.
    start: usize,
    /// Where the current item or statement starts.
    statement: usize,
    declared: Vec<String>,
}

/// What the braces are that end an item or statement starting with `head`.
fn braces_of(head: &[Token]) -> Group {
    let mut i = 0;
    while let Some(t) = head.get(i) {
        match &t.kind {
            // An attribute, or `pub(crate)`.
            T::Pound | T::Pub => {
                let open = head[i + 1..].iter().take(2).position(|t| matches!(t.kind, T::LBracket | T::LParen));
                let mut depth = 0;
                let Some(open) = open.filter(|&n| t.kind == T::Pound || n == 0) else {
                    i += 1;
                    continue;
                };
                i += open + 1;
                while let Some(t) = head.get(i) {
                    match t.kind {
                        T::LBracket | T::LParen => depth += 1,
                        T::RBracket | T::RParen => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            T::Unsafe => i += 1,
            T::Impl | T::Trait | T::Mod | T::Struct | T::Extern => return Group::Items,
            T::Enum => return Group::Enum,
            _ => return Group::Block,
        }
    }
    Group::Block
}

pub(crate) fn separate(tokens: &mut [Token]) {
    let mut stack = vec![Open { group: Group::Items, start: 0, statement: 0, declared: Vec::new() }];
    // How often a name is declared or imported, the types of each block with
    // the end of it, and the variants of enums.
    let mut names: HashMap<String, usize> = HashMap::new();
    let mut local: Vec<(String, usize, usize)> = Vec::new();
    let mut variants: Vec<usize> = Vec::new();
    let mut in_use = false;
    for i in 0..tokens.len() {
        let open = stack.last_mut().expect("the file is always open");
        match &tokens[i].kind {
            T::LBrace | T::LParen | T::LBracket => {
                let group = match tokens[i].kind {
                    T::LBrace => braces_of(&tokens[open.statement..i]),
                    _ => Group::Inner,
                };
                stack.push(Open { group, start: i + 1, statement: i + 1, declared: Vec::new() });
            }
            T::RBrace | T::RParen | T::RBracket => {
                if stack.len() > 1 {
                    let done = stack.pop().expect("more than one is open");
                    local.extend(done.declared.into_iter().map(|n| (n, done.start, i)));
                }
                if tokens[i].kind == T::RBrace && !in_use {
                    stack.last_mut().expect("the file is always open").statement = i + 1;
                }
            }
            T::Semi => {
                open.statement = i + 1;
                in_use = false;
            }
            T::Use => in_use = true,
            T::Struct | T::Enum | T::Trait => {
                if let Some(T::Ident(name)) = tokens.get(i + 1).map(|t| &t.kind) {
                    *names.entry(name.clone()).or_default() += 1;
                    if open.group == Group::Block {
                        open.declared.push(name.clone());
                    }
                }
            }
            T::Ident(name) => {
                if in_use {
                    *names.entry(name.clone()).or_default() += 1;
                }
                if open.group == Group::Enum && matches!(tokens[i - 1].kind, T::LBrace | T::Comma | T::RBracket) {
                    variants.push(i);
                }
            }
            _ => {}
        }
    }
    // Inner blocks come first, so that their names stay out of outer ones.
    let clashing = local.into_iter().filter(|(name, ..)| names[name] > 1 && name.starts_with(char::is_uppercase));
    for (n, (name, start, end)) in clashing.enumerate() {
        let own = format!("{name}#{n}::{name}");
        for i in start..end {
            let after = tokens[i - 1].kind == T::ColonColon || tokens[i - 1].kind == T::Dot;
            if matches!(&tokens[i].kind, T::Ident(id) if *id == name) && !after && variants.binary_search(&i).is_err() {
                tokens[i].kind = T::Ident(own.clone());
            }
        }
    }
}
