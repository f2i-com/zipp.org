#![cfg(feature = "rust")]

use zipp_vm::frontend::{compile_source, Frontend, RustMode};

fn run(src: &str) -> String {
    let mut compiled = compile_source(
        src,
        Frontend::Rust {
            mode: RustMode::Script,
        },
    )
    .expect("compile Rust collection example");
    compiled.state_mut().run_init().expect("run Rust example");
    String::from_utf8(compiled.state_mut().take_rust_output()).unwrap()
}

#[test]
fn queue_growth_wrapping_and_mutable_receivers_keep_fifo_order() {
    let out = run(r#"
        use std::collections::VecDeque;
        use std::panic::catch_unwind;
        fn drain(q: &mut VecDeque<i32>) -> i32 {
            let mut total = 0;
            while q.len() > 0 { total += q.pop_front().unwrap(); }
            total
        }
        fn main() {
            let mut q = VecDeque::new();
            let mut evicted = Vec::new();
            for i in 0..4096 {
                q.push_back(i);
                let limit = if i < 512 { 7 } else { 129 };
                if q.len() > limit { evicted.push(q.pop_front().unwrap()); }
            }
            for i in 0..evicted.len() { assert_eq!(evicted[i], i as i32); }
            println!("{} {} {}", evicted.len(), q.len(), drain(&mut q));
            let empty = catch_unwind(|| {
                let mut other = VecDeque::from([1]);
                for _ in 0..2 { other.pop_front().unwrap(); }
            });
            println!("{}", empty.is_err());
        }
    "#);
    assert_eq!(out, "3967 129 519999\ntrue\n");
}

#[test]
fn native_string_keys_avoid_collisions_with_serialized_keys() {
    let out = run(r#"
        use std::collections::HashMap;
        fn main() {
            let mut map = HashMap::new();
            for s in ["", "n:1", "\0n:1", "\0\0n:1", "s:", "🧭"] {
                let i = map.len();
                map.insert(s.to_string(), i);
                assert_eq!(map[s], i);
            }
            println!("{} {} {} {}", map.len(), map[""], map["\0n:1"], map["🧭"]);
        }
    "#);
    assert_eq!(out, "6 0 2 5\n");
}

#[test]
fn entry_counters_share_canonical_keys_with_index_and_get() {
    let out = run(r#"
        use std::collections::HashMap;
        use std::panic::catch_unwind;
        fn main() {
            let mut words = HashMap::new();
            for key in ["", "a", "\0a", "\0\0a", "a", "🍁", "\0a"] {
                *words.entry(key).or_insert(0) += 1;
            }
            println!("{} {} {} {} {}", words[""], words["a"], words["\0a"],
                     words["\0\0a"], words["🍁"]);
            let mut numbers = HashMap::new();
            for key in [-1i64, 4294967295i64, -1i64, 9007199254740993i64] {
                *numbers.entry(key).or_insert(0) += 1;
            }
            println!("{} {} {} {}", numbers[&-1i64], numbers[&4294967295i64],
                     numbers.get(&9007199254740993i64).unwrap(),
                     catch_unwind(|| numbers[&-2i64]).is_err());
        }
    "#);
    assert_eq!(out, "1 2 2 1 1\n2 1 1 true\n");
}

#[test]
fn entry_refs_and_typed_keys() {
    let out = run(r#"
        use std::collections::{HashMap, HashSet};
        use std::panic::catch_unwind;
        fn main() {
            let mut counts = HashMap::new();
            for i in 0..128 {
                *counts.entry(i & 3).or_insert(1) += 2;
            }
            *counts.get_mut(&1).unwrap() += 5;
            *counts.entry(2).and_modify(|n| *n += 3).or_insert(999) += 1;
            *counts.entry(-1).or_insert_with(|| 10) += 4;
            *counts.entry(-4).or_default() += 3;
            for (_, n) in counts.iter_mut() { *n += 1; }
            assert_eq!(counts.clone(), counts);
            println!("{} {} {} {} {} {}", counts[&0], counts[&1], counts[&2],
                     counts[&3], counts[&-1], counts[&-4]);
            println!("{} {}", counts.remove(&1).unwrap(), counts.get(&1).is_none());
            let mut units = HashMap::new();
            units.insert(0, ());
            let _ok = units[&0];
            println!("{} {}", units.get(&0).is_some(), catch_unwind(|| units[&8]).is_err());
            let mut pairs = HashMap::new();
            pairs.insert((1, 2), "a");
            pairs.insert((2, 1), "b");
            println!("{} {}", pairs[&(1, 2)], pairs[&(2, 1)]);
            let mut wide = HashMap::new();
            wide.insert(9007199254740992u64, 10);
            wide.insert(9007199254740993u64, 20);
            println!("{} {} {}", wide.len(), wide[&9007199254740992u64], wide[&9007199254740993u64]);
            let set = HashSet::from([13u64, 23u64, 13u64]);
            println!("{} {}", set.len(), set.contains(&(2u64 + 11u64)));
        }
    "#);
    assert_eq!(
        out,
        "66 71 70 66 15 4\n71 true\ntrue true\na b\n2 10 20\n2 true\n"
    );
}

#[test]
fn entry_updates_preserve_effects_and_numeric_types() {
    let out = run(r#"
        use std::collections::{HashMap, BTreeMap};
        fn step(cursor: &mut i32) -> i32 {
            *cursor += 1;
            *cursor
        }
        fn main() {
            let mut writes = 0;
            let mut lookup = HashMap::new();
            for _ in 0..6 {
                *lookup.entry(step(&mut writes) & 1).or_insert(20) += 3;
            }
            *lookup.entry(0).or_insert(step(&mut writes)) += 1;
            *lookup.entry(1).or_insert(99) += step(&mut writes);
            println!("{} {} {}", lookup[&0], lookup[&1], writes);
            let mut tree = BTreeMap::new();
            let r = &mut tree;
            for _ in 0..3 {
                *r.entry("USD").or_insert(0.5) += 1.5;
            }
            println!("{}", tree["USD"]);
            let mut wide = HashMap::new();
            for _ in 0..3 {
                *wide.entry(9007199254740993u64).or_insert(9007199254740993u128) += 2u128;
            }
            println!("{}", wide[&9007199254740993u64]);
        }
    "#);
    assert_eq!(out, "30 37 8\n5\n9007199254740999\n");
}

#[test]
fn custom_entry_update_preserves_mutable_receiver() {
    let out = run(r#"
        struct Custom { n: i32 }
        impl Custom {
            fn entry(&mut self, key: i32) -> &mut Self {
                self.n += key;
                self
            }
            fn or_insert(&mut self, value: i32) -> &mut i32 {
                self.n += value;
                &mut self.n
            }
        }
        fn main() {
            let mut user = Custom { n: 3 };
            *user.entry(1).or_insert(4) += 7;
            println!("{}", user.n);
        }
    "#);
    assert_eq!(out, "15\n");
}

#[test]
fn split_whitespace_uses_unicode_white_space_and_independent_iterators() {
    let out = run(r#"
        fn main() {
            let text = "\t hello\u{85}world\u{2003}\u{3000}\u{feff}ok\u{202f}🎉\r\n";
            let mut a = text.split_whitespace();
            let mut b = text.split_whitespace();
            println!("{} {}", a.next().unwrap(), b.next().unwrap());
            println!("{} {}", a.next().unwrap(), b.count());
            for word in a { println!("{}", word); }
            println!("{} {}", "".split_whitespace().count(),
                     "\u{85}\u{a0}\n\t".split_whitespace().count());
        }
    "#);
    assert_eq!(out, "hello hello\nworld 3\n\u{feff}ok\n🎉\n0 0\n");
}

#[test]
fn array_iterators_share_cursor_between_next_loops_and_adapters() {
    let out = run(r#"
        fn main() {
            let mut lines = "first\r\nsecond\n\nlast\n".lines();
            println!("{}", lines.next().unwrap());
            for value in &mut lines {
                println!("{}", value);
                break;
            }
            println!("{} end {}", lines.next().unwrap().len(), lines.next().unwrap());
            println!("{} {}", lines.next().is_none(), "".lines().count());
            let mut nums = vec![1, 2, 3, 4].into_iter();
            assert_eq!(nums.next(), Some(1));
            for n in &mut nums {
                if n == 2 { continue; }
                println!("{n}");
                break;
            }
            println!("{}", nums.next().unwrap());
            let mut words = "green gold silver".split_whitespace().peekable();
            println!("{}", words.peek().unwrap());
            for w in words { println!("{w}"); }
        }
    "#);
    assert_eq!(
        out,
        "first\nsecond\n0 end last\ntrue 0\n3\n4\ngreen\ngreen\ngold\nsilver\n"
    );
}

#[test]
fn scalar_calls_keep_bounds_and_user_dispatch() {
    let out = run(r#"
        use std::collections::VecDeque;
        use std::panic::catch_unwind;
        struct Custom { n: i32 }
        impl Custom {
            fn len(&self) -> i32 { self.n }
            fn insert(&mut self, key: i32, value: i32) { self.n = 10 * key + value; }
            fn push(&mut self, value: i32) { self.n += value; }
            fn entry(&self, key: i32) -> i32 { self.n + key }
            fn or_insert(&self, value: i32) -> i32 { self.n + value }
            fn unwrap(&self) -> i32 { self.n * 2 }
            fn get<T>(&self, value: T) -> T { value }
        }
        struct Exchange { n: i32 }
        impl Exchange {
            fn entry(&mut self, key: i32) -> Custom {
                self.n += key;
                Custom { n: self.n }
            }
            fn pop_front(&mut self) -> Custom {
                self.n += 1;
                Custom { n: self.n }
            }
        }
        fn mark(cursor: &mut i32) -> i32 {
            *cursor += 1;
            *cursor
        }
        fn main() {
            let mut c = Custom { n: 0 };
            let mut cursor = 0;
            c.insert(mark(&mut cursor), mark(&mut cursor));
            assert_eq!(cursor, 2);
            c.push(4);
            println!("{} {} {} {}", c.len(), c.entry(1), c.unwrap(), c.get::<i32>(22));
            let mut e = Exchange { n: 10 };
            let x = e.entry(1).or_insert(2);
            let y = e.entry(2).or_insert(e.n);
            println!("{} {} {}", x, y, e.pop_front().unwrap());
            let mut v = vec![2, 3, 4];
            v.push(5);
            v[1] += v[0];
            let r = &mut v;
            r[2] += r[1];
            r.push(7);
            println!("{} {} {:?} {}", r[1], r[2], &r[1..=2], r.len());
            println!("{} {} {}", v.get(0).unwrap(), v.get(v.len()).is_none(),
                     catch_unwind(|| v[v.len()]).is_err());
            let mut q = VecDeque::new();
            for i in 0..128 {
                q.push_back(i);
                if q.len() > 17 { assert_eq!(q.pop_front().unwrap(), i - 17); }
            }
            println!("{} {}", q.len(), q.pop_front().unwrap());
            assert_eq!(q.pop_front(), Some(112));
            println!("{}", catch_unwind(|| VecDeque::<i32>::new().pop_front().unwrap()).is_err());
        }
    "#);
    assert_eq!(
        out,
        "16 17 32 22\n13 26 28\n5 9 [5, 9] 5\n2 true true\n17 111\ntrue\n"
    );
}
