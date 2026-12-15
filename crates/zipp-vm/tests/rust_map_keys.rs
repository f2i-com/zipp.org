#![cfg(feature = "rust")]

use zipp_vm::frontend::{compile_source, Frontend, RustMode};

fn run(src: &str) -> String {
    let mut script = compile_source(
        src,
        Frontend::Rust {
            mode: RustMode::Script,
        },
    )
    .expect("compile Rust key example");
    script.state_mut().run_init().expect("run Rust key example");
    String::from_utf8(script.state_mut().take_rust_output()).unwrap()
}

#[test]
fn nested_strings_and_underscore_fields_are_distinct_keys() {
    let output = run(r#"
        use std::collections::{HashMap, HashSet};
        #[derive(Debug, PartialEq, Eq, Hash)]
        struct Key { _id: i32, region: i32 }
        fn main() {
            let a = ("red,s:green", "blue");
            let b = ("red", "green,s:blue");
            let mut t = HashMap::new();
            t.insert(a, 7);
            t.insert(b, 11);
            println!("{} {} {}", t.len(), t[&a], t[&b]);
            let mut s = HashSet::new();
            s.insert(Key { _id: 1, region: 99 });
            s.insert(Key { _id: 2, region: 99 });
            s.insert(Key { region: 99, _id: 2 });
            let mut v = HashSet::new();
            v.insert(vec!["red,s:green", "blue"]);
            v.insert(vec!["red", "green,s:blue"]);
            println!("{} {}", s.len(), v.len());
        }
    "#);
    assert_eq!(output, "2 7 11\n2 2\n");
}

#[test]
fn wide_integer_key_comparison_is_exact_in_both_directions() {
    let output = run(r#"
        use std::collections::BTreeMap;
        fn main() {
            // The sum is exactly representable as a Number. Wide literals use BigInt.
            let a = 9007199254740991u64 + 1u64;
            let b = 9007199254740993u64;
            let c = 9007199254740992u64;
            println!("{} {} {} {} {} {}", a == b, b == a, a == c, c == a, a < b, b > a);
            let mut m = BTreeMap::new();
            m.insert(b, 6);
            m.insert(c, 7);
            m.insert(a, 5);
            println!("{} {} {}", m.len(), m[&a], m[&b]);
            for (key, value) in m { println!("{} {}", key, value); }

            // The shortest decimal text for 2^60 rounds the last digits.
            let wide = 1073741824u64 * 1073741824u64;
            let exact = 1152921504606846976u64;
            let rounded = 1152921504606847000u64;
            let mut keys = BTreeMap::new();
            keys.insert(wide, 1);
            assert!(keys.contains_key(&exact));
            assert!(!keys.contains_key(&rounded));
            let mut pairs = BTreeMap::new();
            pairs.insert((wide, 2), 1);
            assert!(pairs.contains_key(&(exact, 2)));
            assert!(!pairs.contains_key(&(rounded, 2)));
        }
    "#);
    assert_eq!(
        output,
        "false false true true true true\n2 5 6\n9007199254740992 5\n9007199254740993 6\n"
    );
}

#[test]
fn mixed_integer_operations_preserve_wide_map_values() {
    let output = run(r#"
        use std::collections::HashMap;
        fn main() {
            let big = 9007199254740993u64;
            println!("{} {} {}", big + 1u64, big - 1u64, 2u64 * big);
            let mut m = HashMap::new();
            m.insert(1, big);
            *m.entry(1).or_insert(0) += 1;
            println!("{}", m[&1]);
        }
    "#);
    assert_eq!(
        output,
        "9007199254740994 9007199254740992 18014398509481986\n9007199254740994\n"
    );
}

#[test]
fn typed_map_misses_match_the_none_unit_variant() {
    let output = run(r#"
        use std::collections::{HashMap, HashSet};
        struct Data { map: HashMap<i32, i32> }
        fn main() {
            let mut d = Data { map: HashMap::new() };
            let mut set = HashSet::new();
            set.insert(None::<&i32>);
            set.insert(d.map.get(&0));
            println!("{} {}", set.len(), d.map.get(&0) == None);
            assert_eq!(d.map.get_mut(&0), None);
            assert_eq!(d.map.remove(&0), None);
            println!("{} {:?}", d.map.remove(&0).unwrap_or_default(), d.map.get(&0));
        }
    "#);
    assert_eq!(output, "1 true\n0 None\n");
}

#[test]
fn time_and_address_keys_use_exact_values() {
    let output = run(r#"
        use std::collections::{HashMap, HashSet};
        use std::net::{IpAddr, SocketAddr};
        use std::time::{Duration, Instant};
        fn main() {
            let a = Duration::from_nanos(1);
            let b = Duration::from_nanos(2);
            let mut t = HashMap::new();
            t.insert(a, 7);
            t.insert(b, 11);
            println!("{} {} {}", t.len(), t[&a], t[&b]);
            let base = Instant::now();
            let mut s = HashSet::new();
            s.insert(base);
            s.insert(base + a);
            let mut ips = HashSet::new();
            ips.insert("127.0.0.1".parse::<IpAddr>().unwrap());
            ips.insert("127.0.0.2".parse::<IpAddr>().unwrap());
            let mut sockets = HashSet::new();
            sockets.insert("127.0.0.1:80".parse::<SocketAddr>().unwrap());
            sockets.insert("127.0.0.1:81".parse::<SocketAddr>().unwrap());
            println!("{} {} {}", s.len(), ips.len(), sockets.len());
        }
    "#);
    assert_eq!(output, "2 7 11\n2 2 2\n");
}
