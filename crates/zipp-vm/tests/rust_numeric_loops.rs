#![cfg(feature = "rust")]

use zipp_vm::frontend::{compile_source, Frontend, RustMode};

fn run(src: &str) -> Result<String, String> {
    let mut script = compile_source(
        src,
        Frontend::Rust {
            mode: RustMode::Script,
        },
    )?;
    script.state_mut().run_init()?;
    Ok(String::from_utf8(script.state_mut().take_rust_output()).unwrap())
}

#[test]
fn local_operands_preserve_snapshots_and_short_circuit_effects() {
    let output = run(r#"
        fn main() {
            let mut x = 3;
            let before = x + { x = 7; x };
            let after = { x = 11; x } + x;
            let mut checks = 0;
            while x < 20 && { checks += 1; x <= 17 } {
                x += 2;
            }
            if x <= 18 && { checks += 100; true } { x = 0; }
            let unit = x += 1;
            println!("{} {} {} {} {:?}", before, after, checks, x, unit);
        }
    "#)
    .unwrap();
    assert_eq!(output, "10 22 5 20 ()\n");
}

#[test]
fn initializer_slots_preserve_independent_bindings_and_captures() {
    let output = run(r#"
        fn dec(n: i32) -> i32 { n - 3 }
        fn main() {
            let mut x = 5;
            let y = x;
            let mut saved = || { x += 1; x };
            let z = dec(saved()) + dec(y);
            let (a, b) = (z * 4, z - 9);
            let z = if a < b { a } else { b };
            let wide = 9007199254740993u128 - 1u128;
            println!("{} {} {} {} {} {}", saved(), y, a, b, z, wide);
        }
    "#)
    .unwrap();
    assert_eq!(output, "7 5 20 -4 -4 9007199254740992\n");
}

#[test]
fn wide_operations_preserve_integer_bits_and_mixed_operands() {
    let output = run(r#"
        fn update(mut x: u64, y: u64) -> u64 {
            x >>= 4;
            x |= y;
            x
        }
        fn same(a: u64, b: u64) -> bool { a == b }
        fn main() {
            println!("{} {}", update(34359738368u64, 3), -34359738368i64 >> 4);
            println!("{} {} {}", 1u64 << 48, !0u64, 9223372036854775808u64 << 1);
            let exact = 1073741824u64 * 1073741824u64;
            println!("{} {}", same(exact, 1152921504606846976u64),
                     same(exact, 1152921504606846977u64));
            let mut v: u64 = 9007199254740993u64;
            v += 1;
            println!("{} {}", v, v - 1);
        }
    "#)
    .unwrap();
    assert_eq!(
        output,
        "2147483651 -2147483648\n281474976710656 18446744073709551615 0\ntrue false\n9007199254740994 9007199254740993\n"
    );
}

#[test]
fn call_and_array_operands_preserve_order_across_nested_calls() {
    let output = run(r#"
        fn value() -> i32 { 4 }
        fn twice(x: i32) -> i32 { x * 2 }
        fn digits(a: i32, b: i32, c: i32) -> i32 { a * 100 + b * 10 + c }
        fn main() {
            let a = digits(1, 2, 3);
            let b = digits(1, twice(value()), 3);
            let v = [a, twice(a), b];
            println!("{} {} {}", v[0], v[1], v[2]);
        }
    "#)
    .unwrap();
    assert_eq!(output, "123 246 183\n");
}

#[test]
fn block_function_shadows_global_during_arguments_and_recursion() {
    let output = run(r#"
        fn value(n: i32) -> i32 { n + 100 }
        fn main() {
            let nested = value({
                fn value(n: i32) -> i32 { n + 2 }
                value(10)
            });
            let saved = {
                fn value(n: i32) -> i32 {
                    if n < 2 { 1 } else { n * value(n - 1) }
                }
                move |n| value(n)
            };
            println!("{} {} {}", nested, saved(5), value(10));
        }
    "#)
    .unwrap();
    assert_eq!(output, "112 120 110\n");
}

#[test]
fn local_functions_resolve_forward_and_mutual_calls_without_capturing_variables() {
    let output = run(r#"
        fn f() -> i32 { 1 }
        fn main() {
            {
                println!("{} {} {}", f(), g(), crate::f());
                fn g() -> i32 { f() }
                fn f() -> i32 { 2 }
                let f = || 3;
                println!("{} {}", f(), g());
            }
            fn even(n: i32) -> bool { if n == 0 { true } else { odd(n - 1) } }
            fn odd(n: i32) -> bool { if n == 0 { false } else { even(n - 1) } }
            println!("{} {} {}", f(), odd(9), even(9));
        }
    "#)
    .unwrap();
    assert_eq!(output, "2 2 1\n3 2\n1 true false\n");
}

#[test]
fn range_counters_preserve_bound_evaluation_and_mutable_bindings() {
    let output = run(r#"
        fn main() {
            let mut end = 5;
            let mut count = 0;
            for _ in 1..=end {
                end = 0;
                count += 1;
                if count == 2 { continue; }
            }
            for _ in 2..2 { count += 10; }
            for _ in 1..=0 { count += 100; }
            let mut sum = 0;
            for mut i in 0..6 {
                i += 10;
                sum += i;
            }
            println!("{count} {sum} {end}");
        }
    "#)
    .unwrap();
    assert_eq!(output, "5 75 0\n");
}

#[test]
fn range_counters_preserve_bigints_and_cross_the_safe_number_limit() {
    let output = run(r#"
        fn count(start: u64, end: u64) -> i32 {
            let mut n = 0;
            for _ in start..=end {
                n += 1;
                if n > 10 { break; }
            }
            n
        }
        fn count_indices(start: usize, end: usize) -> i32 {
            let mut count = 0;
            for _ in start..end {
                count += 1;
                if count > 10 { break; }
            }
            count
        }
        fn main() {
            assert_eq!(count_indices(9007199254740991usize, 9007199254740996usize), 5);
            let start = 5 as u128;
            let end = 8 as u128;
            let mut visits = 0;
            for _ in start..end { visits += 1; }
            for i in start..end { println!("{}", i); }
            println!("{} {} {}", visits,
                     count(9007199254740992u64, 9007199254740995u64),
                     count(9007199254740991u64, 9007199254740995u64));
        }
    "#)
    .unwrap();
    assert_eq!(output, "5\n6\n7\n3 4 5\n");
}

#[test]
fn division_and_remainder_truncate_toward_zero_without_narrowing() {
    let output = run(r#"
        fn check(x: i64, y: i64) {
            let mut q = x;
            let mut r = x;
            q /= y;
            r %= y;
            println!("{} {} {q} {r}", x / y, x % y);
        }
        fn main() {
            check(-13, 5);
            check(13, -5);
            check(-1, 5);
            check(-12, 3);
            check(40_000_000_000, 3);
            println!("{} {} {}", -1 / 5, -12 % 3, -1.0 / 5.0);
        }
    "#)
    .unwrap();
    assert_eq!(
        output,
        "-2 -3 -2 -3\n-2 3 -2 3\n0 -1 0 -1\n-4 0 -4 0\n13333333333 1 13333333333 1\n0 0 -0.2\n"
    );
}

#[test]
fn division_by_zero_preserves_rust_panics() {
    for (expr, message) in [
        ("x / y", "divide by zero"),
        ("x /= y", "divide by zero"),
        ("x % y", "remainder with a divisor of zero"),
        ("x %= y", "remainder with a divisor of zero"),
        ("x % 0", "remainder with a divisor of zero"),
    ] {
        let src =
            format!("fn check(mut x: i32, y: i32) {{ {expr}; }} fn main() {{ check(5, 0); }}");
        let err = run(&src).unwrap_err();
        assert!(err.contains(message), "{expr}: {err}");
    }
}

#[test]
fn bitwise_assignments_and_non_number_operands() {
    let output = run(r#"
        fn bits(mut a: i32, b: i32) -> i32 {
            a ^= b;
            a &= 255;
            a |= 1024;
            a <<= 2;
            a >>= 3;
            a
        }
        fn big(mut a: u128, b: u128) {
            let q = a / b;
            let r = a % b;
            a ^= b;
            println!("{q} {r} {a}");
        }
        fn main() {
            println!("{}", bits(91, 30));
            big(9007199254740993u128, 3u128);
            let a: i32 = 7;
            let x: &i32 = &a;
            println!("{} {}", x / 3, x % 3);
        }
    "#)
    .unwrap();
    assert_eq!(output, "546\n3002399751580331 0 9007199254740994\n2 1\n");
}
