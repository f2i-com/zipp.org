use zipp_rsparse::ast::ItemKind;
use zipp_rsparse::{parse, Limits};

#[test]
fn parses_structs_enums_impls_traits_generics() {
    let src = r#"
        #![allow(dead_code)]
        use std::collections::{HashMap, HashSet as Set};
        use crate::models::*;

        #[derive(Debug, Clone, PartialEq)]
        pub struct User<T> {
            pub id: u64,
            pub name: String,
            pub meta: Option<Vec<T>>,
        }

        pub enum Command {
            Quit,
            Move { x: i32, y: i32 },
            Write(String),
        }

        pub trait Greet: Clone + Send {
            fn greet(&self) -> String {
                format!("hi")
            }
        }

        impl<T> User<T> {
            pub fn new(id: u64, name: String) -> Self {
                Self { id, name, meta: None }
            }
        }
    "#;
    let krate = parse(src, Limits::DEFAULT).expect("parse ok");
    assert_eq!(krate.inner_attrs.len(), 1);
    assert_eq!(krate.items.len(), 6);
}

#[test]
fn parses_control_flow_patterns_closures_async_macros() {
    let src = r##"#!/usr/bin/env rust-script
        macro_rules! say {
            ($x:expr) => { println!("{}", $x); };
        }

        async fn fetch_user(id: i64) -> Result<String, String> {
            let pair = ((1, 2), 3);
            let nested = pair.0.1;
            let raw = r#"hello "world""#;
            let ch = 'a';
            let byte_s = b"abc\x00";
            let mut sum = 0i64;
            'outer: for i in 0..=10 {
                if i == 5 { continue 'outer; }
                sum += i;
            }
            let x = match nested {
                0 | 1 => "small",
                n @ 2..=5 if n > 1 => "mid",
                _ => "big",
            };
            let v = vec![1, 2, 3].into_iter().map(|n| n * 2).collect::<Vec<i32>>();
            let _ = (raw, ch, byte_s, sum, x, v);
            let val = async { Ok::<String, String>(format!("user-{id}")) }.await?;
            Ok(val)
        }
    "##;
    let krate = parse(src, Limits::DEFAULT).expect("parse ok");
    assert_eq!(krate.items.len(), 2);
}

#[test]
fn parses_let_else_and_if_let_chains() {
    let src = r#"
        fn check(a: Option<i32>, b: Option<i32>) -> i32 {
            let Some(x) = a else { return 0; };
            if let Some(y) = b && y > 0 && x > 0 {
                x + y
            } else {
                x
            }
        }
    "#;
    let krate = parse(src, Limits::DEFAULT).expect("parse ok");
    assert_eq!(krate.items.len(), 1);
}

#[test]
fn parses_block_stmts_followed_by_deref_or_unary_or_tuple() {
    let src = r#"
        fn update(x: &mut i32, ok: bool) -> (i32, i32) {
            if !ok {
                return (0, 0);
            }
            *x = 10;
            match *x {
                10 => { *x += 1; }
                -1 => { *x = 0; }
                _ => {}
            }
            (*x, -1)
        }
    "#;
    let krate = parse(src, Limits::DEFAULT).expect("parse ok");
    assert_eq!(krate.items.len(), 1);
}

#[test]
fn macro_calls_expand_to_items_statements_types_and_patterns() {
    let src = r#"
        macro_rules! pair {
            ($name:ident { $($field:ident : $t:ty = $v:expr),* $(,)? }) => {
                struct $name { $($field: $t),* }
                impl $name { fn new() -> Self { $name { $($field: $v),* } } }
            };
        }
        pair!(P { a: Vec<Vec<u8>> = Vec::new(), b: i32 = 1 << 2 });
        macro_rules! ty { () => { Option<i32> } }
        macro_rules! first { ($a:expr, $b:expr) => { $a + $b } }
        macro_rules! some { ($p:pat) => { Some($p) } }
        fn main() {
            let v: ty!() = Some(1);
            if let some!(1 | 2) = v { }
            println!("{}", first!(((1, (2, 3)).1.0 + 1), pair.1.0.1));
        }
    "#;
    let krate = parse(src, Limits::DEFAULT).expect("parse ok");
    // The struct and its impl take the place of the call.
    let kinds = krate.items.iter().filter(|i| matches!(i.kind, ItemKind::Struct(..) | ItemKind::Impl(..)));
    assert_eq!(kinds.count(), 2);
}

#[test]
fn macros_without_a_matching_rule_are_errors() {
    let src = "macro_rules! one { ($a:ident) => { 1 } } fn main() { one!(2 + 2); }";
    let e = parse(src, Limits::DEFAULT).expect_err("no rule matches");
    assert!(e.message.contains("one!"), "{}", e.message);
}

#[test]
fn endless_macro_recursion_is_an_error() {
    let src = "macro_rules! m { ($($t:tt)*) => { m!($($t)* x) } } fn main() { m!(); }";
    assert!(parse(src, Limits::DEFAULT).is_err());
}

#[test]
fn const_generic_arguments_and_labeled_blocks() {
    let src = r#"
        fn main() {
            let a = f::<3, { 1 + 2 }, -4>();
            let b = 'done: { if a > 1 { break 'done 1; } 2 };
            let (mut x, mut y) = (1, 2);
            (x, y) = (y, x);
            [x, .., y] = [1, 2, 3];
            for i in 0.. { if i > b { break; } }
            let c = a < b as i32 && x < (y) as i32;
        }
    "#;
    parse(src, Limits::DEFAULT).expect("parse ok");
}

#[test]
fn casts_bind_tighter_than_products() {
    let src = "fn main() { let x = a * b as i32 / -c as i32; }";
    let krate = parse(src, Limits::DEFAULT).expect("parse ok");
    let tree = format!("{krate:?}").replace(' ', "");
    // `(a * (b as i32)) / ((-c) as i32)`
    let order: Vec<_> = ["op:Div", "op:Mul", "Cast{", "Cast{", "op:Neg"]
        .iter()
        .scan(0, |from, part| {
            let at = tree[*from..].find(part)? + *from;
            *from = at + part.len();
            Some(at)
        })
        .collect();
    assert_eq!(order.len(), 5, "{tree}");
}
