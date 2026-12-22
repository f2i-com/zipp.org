//! Programs whose output was taken from rustc: integer widths, floats, copies,
//! slices, drops, ordering, formatting and macros. Debug build, edition 2021.
#![cfg(feature = "rust")]

use zipp_vm::frontend::{compile_source, Frontend, RustMode};

const SCRIPT: Frontend = Frontend::Rust {
    mode: RustMode::Script,
};

#[track_caller]
fn same_as_rustc(src: &str, expected: &str) {
    let mut compiled = compile_source(src, SCRIPT).expect("rust compile");
    let run = compiled.state_mut().run_init().map(|_| ());
    let out = String::from_utf8(compiled.state_mut().take_rust_output()).expect("utf8 output");
    for (i, (a, b)) in out.lines().zip(expected.lines()).enumerate() {
        assert_eq!(a, b, "line {}", i + 1);
    }
    assert_eq!(out, expected);
    run.expect("rust run");
}

#[track_caller]
fn compile_error(src: &str) -> String {
    match compile_source(src, SCRIPT) {
        Ok(_) => panic!("compiled"),
        Err(e) => format!("{e:?}"),
    }
}

#[test]
fn arithmetic_errors_panic() {
    same_as_rustc(
        r#"
use std::panic::{catch_unwind, UnwindSafe};

fn message(f: impl FnOnce() -> i64 + UnwindSafe) -> String {
    match catch_unwind(f) {
        Ok(v) => format!("no panic: {v}"),
        Err(e) => match e.downcast_ref::<String>() {
            Some(s) => s.clone(),
            None => e.downcast_ref::<&str>().map_or("?".to_string(), |s| s.to_string()),
        },
    }
}

struct Counter {
    small: u8,
    wide: i64,
}

fn main() {
    let one = std::hint::black_box(1i32);
    let zero = one - 1;
    let max = std::hint::black_box(i32::MAX);
    println!("{}", message(move || (max + one) as i64));
    println!("{}", message(move || (i32::MIN + zero - one) as i64));
    println!("{}", message(move || (max * 2 * one) as i64));
    println!("{}", message(move || (one / zero) as i64));
    println!("{}", message(move || (one % zero) as i64));
    println!("{}", message(move || ((i32::MIN + zero) / -one) as i64));
    println!("{}", message(move || -(i32::MIN + zero) as i64));
    println!("{}", message(move || (1u8 << (one + 7)) as i64));
    println!("{}", message(move || (zero as usize - one as usize) as i64));
    println!("{}", message(move || (i32::MIN + zero).abs() as i64));
    println!("{}", message(move || 3i32.pow((one + 29) as u32) as i64));
    println!("{}", message(|| vec![i64::MAX, 1].iter().sum::<i64>()));
    println!("{}", message(|| {
        let mut c = Counter { small: 250, wide: 0 };
        for _ in 0..10 {
            c.small += 1;
            c.wide += 1;
        }
        c.small as i64 + c.wide
    }));
    println!("{}", message(|| {
        let mut c = Counter { small: 0, wide: i64::MAX - 2 };
        for _ in 0..5 {
            c.wide += 1;
        }
        c.wide + c.small as i64
    }));
    println!("{}", message(move || [1i64, 2][(one + 1) as usize]));
    println!("{}", message(|| "é"[..1].len() as i64));
}
"#,
        r"attempt to add with overflow
attempt to subtract with overflow
attempt to multiply with overflow
attempt to divide by zero
attempt to calculate the remainder with a divisor of zero
attempt to divide with overflow
attempt to negate with overflow
attempt to shift left with overflow
attempt to subtract with overflow
attempt to negate with overflow
attempt to multiply with overflow
attempt to add with overflow
attempt to add with overflow
attempt to add with overflow
index out of bounds: the len is 2 but the index is 2
byte index 1 is not a char boundary; it is inside 'é' (bytes 0..2) of `é`
",
    );
}

#[test]
fn array_conversions() {
    same_as_rustc(
        r#"
use std::convert::TryInto;
fn main() { let v = vec![1u8, 2, 3, 4, 5]; let a: [u8; 4] = v[0..4].try_into().unwrap(); println!("{a:?} {}", u32::from_le_bytes(a)); println!("{}", u32::from_be_bytes(v[1..5].try_into().unwrap())); let r: Result<[u8; 2], _> = v[..3].try_into(); println!("{:?} {}", r.is_err(), r.unwrap_err()); let b: [u8; 5] = v.clone().try_into().unwrap(); println!("{b:?}"); let e: Result<[u8; 2], Vec<u8>> = v.clone().try_into(); println!("{e:?}"); let c = <[u8; 2]>::try_from(&v[3..]).unwrap(); println!("{c:?}"); let mut d: [u8; 5] = v[..].try_into().unwrap(); d[0] = 9; println!("{v:?} {d:?}"); let n: u8 = 300i32.try_into().unwrap_or(255); println!("{n}"); if let Ok(x) = <[i32; 1]>::try_from(vec![7]) { println!("{x:?}"); } let r: Result<&[u8; 5], _> = v.as_slice().try_into(); println!("{}", r.unwrap()[4]); println!("{}", u16::from_le_bytes([v[0], v[1]])); println!("{}", f32::from_bits(u32::from_be_bytes(*b"\x3f\x80\0\0"))); }
"#,
        r"[1, 2, 3, 4] 67305985
33752069
true could not convert slice to array
[1, 2, 3, 4, 5]
Err([1, 2, 3, 4, 5])
[4, 5]
[1, 2, 3, 4, 5] [9, 2, 3, 4, 5]
255
[7]
5
513
1
",
    );
}

#[test]
fn array_lengths() {
    same_as_rustc(
        r#"
const N: usize = 3;
struct G { cells: [[u8; N]; 2] }
fn main() { let a: [usize; 3] = std::array::from_fn(|i| i * 2); println!("{a:?}"); let b: [i32; N] = std::array::from_fn(|i| i as i32); println!("{b:?}"); let c: [i32; 4] = Default::default(); println!("{c:?}"); let g = G { cells: std::array::from_fn(|i| [i as u8; N]) }; println!("{:?}", g.cells); let v = vec![1u8, 2, 3]; let d: [u8; N] = v.try_into().unwrap(); println!("{d:?}"); println!("{}", <[u8; 2]>::default().len()); }
"#,
        r"[0, 2, 4]
[0, 1, 2]
[0, 0, 0, 0]
[[0, 0, 0], [1, 1, 1]]
[1, 2, 3]
2
",
    );
}

#[test]
fn boxed_slices() {
    same_as_rustc(
        r#"
use std::rc::Rc; use std::sync::Arc;
fn main() { let v = vec![1, 2, 3]; let mut a: Box<[i32]> = v[..].into(); a[0] = 9; let mut b: Box<[i32]> = Box::from(&v[1..]); b[0] = 9; let mut c: Box<[i32]> = v.clone().into_boxed_slice(); c[0] = 9; let d: Rc<[i32]> = Rc::from(&v[..]); let e: Arc<[i32]> = v.as_slice().into(); let mut f: Vec<i32> = v[..].into(); f[1] = 9; let mut g: Vec<i32> = Vec::from(&v[..]); g[2] = 9; let mut h = v.as_slice().to_vec(); h[0] = 7; println!("{v:?} {a:?} {b:?} {c:?} {d:?} {e:?} {f:?} {g:?} {h:?}"); let s: Box<str> = "abc".into(); let r: Rc<str> = Rc::from("x"); println!("{s} {r} {}", s.len()); let arr = [1u8, 2]; let mut k: Vec<u8> = arr.into(); k.push(3); let mut l = Vec::from(arr); l[0] = 0; let mut m = arr.to_vec(); m[1] = 0; println!("{arr:?} {k:?} {l:?} {m:?}"); let mut o: Box<[u8]> = Box::new(arr); o[0] = 77; let x = a.into_vec(); println!("{arr:?} {o:?} {x:?}"); }
"#,
        r"[1, 2, 3] [9, 2, 3] [9, 3] [9, 2, 3] [1, 2, 3] [1, 2, 3] [1, 9, 3] [1, 2, 9] [7, 2, 3]
abc x 3
[1, 2] [1, 2, 3] [0, 2] [1, 0]
[1, 2] [77, 2] [9, 2, 3]
",
    );
}

#[test]
fn bytes_cells_and_entries() {
    same_as_rustc(
        r#"
use std::cell::{Cell, RefCell};
use std::collections::*;
use std::rc::Rc;
struct C { n: Cell<u32>, f: Cell<f64>, b: Cell<bool>, r: Rc<Cell<i32>> }
fn key(n: &mut i32) -> i32 { *n += 1; print!("<k{n}>"); *n }
fn val(n: &mut i32) -> i32 { *n += 1; print!("<v{n}>"); *n * 10 }
fn main() {
    let s = String::from("héllo wörld"); let t = "abc"; let mut n = 0u32; for i in 0..s.len() { n = n * 31 % 65537 + s.as_bytes()[i] as u32; } println!("{n}");
    let mut own = t.as_bytes().to_vec(); own[0] = b'X'; own.push(1); let mut o2 = Vec::from(t.as_bytes()); o2[1] = 0; let mut o3: Vec<u8> = t.as_bytes().into(); o3.clear(); let mut o4 = t.as_bytes().to_owned(); o4.reverse(); let mut o5 = t.to_string().into_bytes(); o5[2] = 9; let mut o6: Vec<u8> = t.as_bytes().iter().copied().collect(); o6.pop(); let mut o7: Box<[u8]> = t.as_bytes().into(); o7[0] = 7; let mut o8 = [0u8; 3]; o8.copy_from_slice(t.as_bytes()); o8[1] = 1; let mut o9 = Vec::new(); o9.extend_from_slice(t.as_bytes()); o9.insert(0, 3); let mut oa: [u8; 3] = t.as_bytes().try_into().unwrap(); oa[0] = 5; println!("{own:?} {o2:?} {o3:?} {o4:?} {o5:?} {o6:?} {o7:?} {o8:?} {o9:?} {oa:?} {:?}", t.as_bytes());
    let mut ob = t.as_bytes().chunks(2).map(|c| c.to_vec()).collect::<Vec<_>>(); ob[0][0] = 0; let st = t.as_bytes(); let (a, b) = st.split_at(1); println!("{ob:?} {a:?} {b:?} {:?} {:?}", &st[1..], st.first()); let mut w = st; while let [x, rest @ ..] = w { print!("{x} "); w = rest; } println!("{:?}", t.as_bytes());
    for b in t.bytes() { print!("{} ", b + 1); } for (i, b) in s.bytes().enumerate().skip(1).take(3) { print!("{i}:{b:x} "); } println!("{} {:?} {:?}", s.bytes().rev().filter(|b| *b == b'l').count(), t.bytes().map(|b| (b - b'a') as char).collect::<Vec<_>>(), s.bytes().position(|b| b == b'w')); println!("{}", t.bytes().fold(0u8, |a, b| a.wrapping_mul(3).wrapping_add(b))); println!("{:?} {:?}", t.bytes().max(), "12x".bytes().all(|b| b.is_ascii_digit())); let mut it = t.bytes(); it.next(); println!("{:?}", it.collect::<Vec<u8>>()); println!("{:?}", String::from_utf8(s.bytes().collect()));
    let c = C { n: Cell::new(1), f: Cell::new(0.5), b: Cell::new(false), r: Rc::new(Cell::new(-1)) }; c.n.set(c.n.get() + 41); c.f.set(c.f.get() / 2.0); c.b.set(!c.b.get()); let r2 = c.r.clone(); r2.set(r2.get() * 5); println!("{} {} {} {} {}", c.n.get(), c.f.get(), c.b.get(), c.r.get(), c.n.replace(7)); let cs = [Cell::new(1u8), Cell::new(2)]; for x in &cs { x.set(x.get() + 1); } cs[0].swap(&cs[1]); println!("{} {} {}", cs[0].get(), cs[1].get(), c.n.take()); let oc = Cell::new(Some(3)); println!("{:?} {:?}", oc.take(), oc.get()); let mut mc = Cell::new(1); *mc.get_mut() += 5; let inc = || mc.set(mc.get() + 1); inc(); inc(); println!("{}", mc.get());
    let mut m: HashMap<i32, i32> = HashMap::new(); let (mut a, mut z) = (0, 0); *m.entry(key(&mut a)).or_insert(100) += val(&mut z); *m.entry(1).or_insert(0) += m2(&mut z); println!("{m:?}"); let mut wm: BTreeMap<String, f64> = BTreeMap::new(); for (i, w) in ["a", "b", "a"].iter().enumerate() { *wm.entry(w.to_string()).or_insert(0.5) += i as f64 / 4.0; } println!("{wm:?}"); let mut um: HashMap<char, usize> = HashMap::new(); for (i, ch) in "hello".chars().enumerate() { *um.entry(ch).or_insert(0) += i; } println!("{} {}", um[&'l'], um[&'o']); let mut x = 1u8; let mut bm: HashMap<u8, u8> = HashMap::new(); *bm.entry(x).or_insert(1) += { x += 1; x }; println!("{bm:?} {x}"); let k = 5; let mut big: HashMap<u64, u64> = HashMap::new(); *big.entry(k).or_insert(1) += u64::MAX - 1; println!("{big:?}");
    println!("{} {} {} {}", m.contains_key(&1), m.contains_key(&3), wm.contains_key("a"), wm.contains_key(&"z".to_string())); let hs: HashSet<(i32, char)> = [(1, 'a')].into(); println!("{} {}", hs.contains(&(1, 'a')), hs.contains(&(1, 'b'))); let bs: BTreeSet<&str> = ["q"].into(); println!("{} {}", bs.contains("q"), bs.contains("r")); let rs = RefCell::new(HashSet::new()); rs.borrow_mut().insert(4u8); println!("{} {}", rs.borrow().contains(&4), rs.borrow().contains(&5)); let r = std::panic::catch_unwind(|| { let mut m: HashMap<u8, u8> = HashMap::new(); for i in 0..3u8 { *m.entry(0).or_insert(200) += i * 30; } m }); println!("{}", r.is_err());
}
fn m2(n: &mut i32) -> i32 { val(n) + 1 }
"#,
        r#"44152
[88, 98, 99, 1] [97, 0, 99] [] [99, 98, 97] [97, 98, 9] [97, 98] [7, 98, 99] [97, 1, 99] [3, 97, 98, 99] [5, 98, 99] [97, 98, 99]
[[0, 98], [99]] [97] [98, 99] [98, 99] Some(97)
97 98 99 [97, 98, 99]
98 99 100 1:c3 2:a9 3:6c 3 ['\0', '\u{1}', '\u{2}'] Some(7)
242
Some(99) false
[98, 99]
Ok("héllo wörld")
42 0.25 true -5 42
3 2 7
Some(3) None
8
<v1><k1><v2>{1: 131}
{"a": 1.0, "b": 0.75}
5 4
{2: 3} 2
{5: 18446744073709551615}
true false true false
true false
true false
true false
true
"#,
    );
}

#[test]
fn casts_and_tuple_fields_parse_like_rust() {
    same_as_rustc(
        r#"
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn unit(&mut self) -> f64 { (self.next() >> 11) as f64 / (1u64 << 53) as f64 }
}
macro_rules! add { ($a:expr, $b:expr) => { $a + $b } }
fn main() {
    let (a, b, k) = (3i32, 2.7f64, 9);
    println!("{} {} {}", a * b as i32, 100 / b as i32 * 2, 7 % b as i32);
    println!("{} {}", 300 * 300i32 as u8 as i32, -1i32 as u8);
    println!("{} {}", b * (k / 2) as f64 - 1.0, 10.0 / (k / 2) as f64);
    let mut r = Rng(0x2545F4914F6CDD1D);
    println!("{} {}", r.unit(), r.next());
    println!("{} {}", 1u64 << 53, (1u64 << 63) as f32);
    let p = (1, (2, (3, 4.5)));
    println!("{} {} {}", add!(p.1.0, p.0), p.1.1.1, add!((p.1.1.0), 1));
    let mut v = vec![((1i32, 2i32), 0.1f32)];
    v[0].0.1 += 5;
    v[0].1 *= 3.0;
    println!("{:?} {}", v, v[0].0.0.pow(2));
    let mut buf = [0u8; 4];
    println!("{} {:?}", 'é'.encode_utf8(&mut buf).len(), buf);
}
"#,
        r"6 100 1
13200 255
9.8 2.5
0.4977440861790998 16460966181113277408
9007199254740992 9223372000000000000
3 4.5 4
[((1, 7), 0.3)] 1
2 [195, 169, 0, 0]
",
    );
}

#[test]
fn casts_convert_like_rust() {
    same_as_rustc(
        r#"
fn main() {
    println!("{} {} {}", -1i32 as u32, -1i64 as u64, -1i8 as u8 as char as u32);
    println!("{} {} {}", 300i32 as u8, 200u8 as i8, 0x1_2345_6789u64 as i32);
    println!("{} {} {}", 300.7f64 as u8, -5.5f64 as u32, f64::NAN as i32);
    println!("{} {}", 1e20 as i64, f32::INFINITY as u16);
    println!("{} {}", u64::MAX as f64, i64::MAX as f32);
    println!("{} {} {}", 'a' as u8 + 1, 98u8 as char, true as i32 + 1);
    let shares: Vec<u8> = vec![255, 1];
    println!("{}", shares.iter().map(|&b| b as i8 as i32).sum::<i32>());
}
"#,
        r"4294967295 18446744073709551615 255
44 -56 591751049
255 0 0
9223372036854775807 65535
18446744073709552000 9223372000000000000
98 b 2
0
",
    );
}

#[test]
fn collections_iterate_in_place() {
    same_as_rustc(
        r#"
use std::collections::*;
#[derive(Debug, Clone, Copy, PartialEq)] struct P { x: i32 }
fn inc<T: Clone + std::ops::AddAssign>(v: &mut Vec<T>, by: T) { for x in v.iter_mut() { *x += by.clone(); } for x in v { *x += by.clone(); } }
fn total<'a, I: IntoIterator<Item = &'a i32>>(it: I) -> i32 { it.into_iter().sum() }
fn main() {
    let mut m: BTreeMap<String, i32> = BTreeMap::new(); for (i, w) in "b a c a b a".split(' ').enumerate() { *m.entry(w.to_string()).or_insert(0) += i as i32; }
    for (k, v) in &m { print!("{k}={v} "); } for (k, v) in &mut m { *v *= 2; if k == "c" { *v += 100; } } for (_, v) in m.iter_mut() { let r = v; *r += 1; } for v in m.values_mut() { *v -= 1; } println!("{m:?}");
    println!("{:?} {:?}", m.keys().collect::<Vec<_>>(), m.values().sum::<i32>()); println!("{:?}", m.iter().rev().map(|(k, v)| format!("{k}{v}")).collect::<Vec<_>>()); println!("{:?}", m.iter().max_by_key(|(_, v)| **v)); println!("{:?}", m.iter().filter(|(k, &v)| v > 10 && k.as_str() != "c").map(|(k, _)| k.clone()).collect::<Vec<String>>()); println!("{:?}", m.iter().find(|(_, v)| **v > 5)); println!("{:?}", m.keys().rev().map(|k| k.len()).sum::<usize>());
    let mut hp: HashMap<u8, P> = HashMap::new(); hp.insert(1, P { x: 1 }); for (_, p) in &mut hp { p.x = 5; } for p in hp.values_mut() { p.x += 1; *p = P { x: p.x * 2 }; } println!("{hp:?}"); for (k, mut p) in hp.clone() { p.x = 0; print!("{k} {} ", p.x); } println!("{hp:?}"); let mut hv: HashMap<&str, Vec<i32>> = HashMap::new(); hv.entry("a").or_default().push(1); for (_, v) in hv.iter_mut() { v.push(2); } for v in hv.values() { println!("{v:?}"); } for (k, v) in hv { println!("{k} {}", v.len()); }
    let s: BTreeSet<i32> = [5, 1, 3].into_iter().collect(); for x in &s { print!("{x} "); } println!("{} {:?} {:?}", s.iter().sum::<i32>(), s.iter().rev().collect::<Vec<_>>(), s.iter().map(|x| x * 2).collect::<BTreeSet<_>>()); let mut d: VecDeque<i32> = (1..=4).collect(); d.rotate_left(1); d.push_front(9); for x in &d { print!("{x} "); } for x in d.iter_mut() { *x += 1; } for x in &mut d { *x += 1; } println!("{d:?} {} {:?}", d.iter().rev().enumerate().map(|(i, x)| i as i32 * x).sum::<i32>(), d.iter().position(|x| *x == 11)); println!("{} {} {}", total(&vec![1, 2]), total(&s), total(d.iter()));
    let mut f = vec![1.5, 2.5]; inc(&mut f, 1.0); let mut g = vec![1u8, 2]; inc(&mut g, 3); let mut st = vec![P { x: 1 }]; for p in &mut st { *p = P { x: p.x + 1 }; } println!("{f:?} {g:?} {st:?}"); let mut nested = vec![vec![1, 2], vec![3]]; for r in nested.iter_mut() { for x in r.iter_mut() { *x *= 10; } r.push(0); } for r in &mut nested { *r = r.iter().rev().copied().collect(); } println!("{nested:?}"); let mut names = vec![String::from("a"), String::from("b")]; for n in names.iter_mut() { n.push('!'); *n = n.to_uppercase(); } println!("{names:?}"); let mut os = vec![Some(1), None]; for o in os.iter_mut() { if let Some(x) = o { *x += 1; } else { *o = Some(7); } } println!("{os:?}"); let mut tu = vec![(1, 'a'), (2, 'b')]; for (n, c) in tu.iter_mut() { *n += 1; *c = 'z'; } for t in &mut tu { t.0 *= 2; } println!("{tu:?}"); let mut bs = [true, false]; for b in bs.iter_mut() { *b = !*b; } let mut cs = ['a', 'b']; for c in &mut cs { *c = c.to_ascii_uppercase(); } println!("{bs:?} {cs:?}");
    let o = Some(4); let n: Option<i32> = None; println!("{:?} {:?} {} {} {}", o.map(|x| x * 2), n.map(|x| x + 1), o.unwrap_or(1), n.unwrap_or(1), n.unwrap_or_else(|| 3 * 3)); println!("{} {} {:?} {:?}", o.map_or(0, |x| x + 1), n.map_or(-1, |x| x + 1), o.and_then(|x| if x > 3 { Some(x.to_string()) } else { None }), o.filter(|x| *x > 5)); println!("{} {}", o.is_some_and(|x| x == 4), n.is_some_and(|x| x == 4)); let sm = Some("ab".to_string()); println!("{:?} {:?} {}", sm.as_ref().map(|s| s.len()), sm.as_deref().unwrap_or("none"), sm.clone().unwrap_or_default()); println!("{:?}", sm.map(|mut s| { s.push('c'); s })); let v = vec![3, 1]; println!("{:?} {:?} {:?}", v.first().copied().unwrap_or(0), v.get(5).copied().unwrap_or(-1), v.iter().max().cloned()); let mut cnt = 0; let r = o.map(|x| { cnt += x; cnt }).map(|y| y as f64 / 3.0).unwrap_or(0.5); println!("{r} {cnt}"); let p = Some(P { x: 1 }); let q = p.map(|mut p| { p.x = 9; p }); println!("{p:?} {q:?}"); let q2 = p.unwrap_or(P { x: 0 }); println!("{q2:?}"); let mut mo = Some(3); if let Some(x) = mo.as_mut() { *x += 1; } println!("{:?} {:?}", mo.take().map(|x| x + 1), mo); println!("{}", Some(5).map(|x: i32| x.pow(2)).filter(|x| x % 2 == 1).map_or("none".to_string(), |x| format!("<{x}>"))); let div = |a: i32, b: i32| if b == 0 { None } else { Some(a / b) }; println!("{:?} {:?}", div(6, 3).and_then(|x| div(x, 0)), div(6, 3).unwrap_or_else(|| panic!("no")));
    fn ord(n: i32) -> i32 { print!("<{n}>"); n } println!("{}", Some(ord(1)).unwrap_or(ord(2))); println!("{}", (ord(1)..ord(4)).fold(ord(9), |a, b| a * b)); println!("{:?}", (ord(0)..ord(9)).step_by(ord(4) as usize).take(ord(2) as usize).collect::<Vec<_>>());
}
"#,
        r#"a=9 b=4 c=2 {"a": 18, "b": 8, "c": 104}
["a", "b", "c"] 130
["c104", "b8", "a18"]
Some(("c", 104))
["a"]
Some(("a", 18))
3
{1: P { x: 12 }}
1 0 {1: P { x: 12 }}
[1, 2]
a 2
1 3 5 9 [5, 3, 1] {2, 6, 10}
9 2 3 4 1 [11, 4, 5, 6, 3] 72 Some(0)
3 9 29
[3.5, 4.5] [7, 8] [P { x: 2 }]
[[0, 20, 10], [0, 30]]
["A!", "B!"]
[Some(2), Some(7)]
[(4, 'z'), (6, 'z')]
[false, true] ['A', 'B']
Some(8) None 4 1 9
5 -1 Some("4") None
true false
Some(2) "ab" ab
Some("abc")
3 -1 Some(3)
1.3333333333333333 4
Some(P { x: 1 }) Some(P { x: 9 })
P { x: 1 }
Some(5) None
<25>
None 2
<1><2>1
<1><4><9>54
<0><9><4><2>[0, 4]
"#,
    );
}

#[test]
fn constant_shifts_keep_every_bit() {
    same_as_rustc(
        r#"
fn main() { println!("{}", (1u128 & 9u128) << 127u32); println!("{}", 1u128 << 127); let k = 127; println!("{}", 1u128 << k); let a = 3u128; println!("{}", a << k); println!("{}", 1i128 << 127); println!("{}", 1u64 << 63); println!("{}", 3u128 << 126u8); println!("{}", 5u128 << 126); println!("{}", u128::MAX << 1); println!("{}", 1i64 << 63); println!("{}", 255u8 << 7); println!("{} {}", !0u128, !(1u128 << 127)); println!("{}", (1u128 << 127) + ((1u128 << 127) - 1)); println!("{}", (1u128 << 127) / 3 * 2 % 1000); }
"#,
        r"170141183460469231731687303715884105728
170141183460469231731687303715884105728
170141183460469231731687303715884105728
170141183460469231731687303715884105728
-170141183460469231731687303715884105728
9223372036854775808
255211775190703847597530955573826158592
85070591730234615865843651857942052864
340282366920938463463374607431768211454
-9223372036854775808
128
340282366920938463463374607431768211455 170141183460469231731687303715884105727
340282366920938463463374607431768211455
484
",
    );
}

#[test]
fn copies_do_not_share_state() {
    same_as_rustc(
        r#"
#[derive(Debug, Clone, Copy, PartialEq)]
struct Point {
    x: i32,
    y: i32,
}

#[derive(Debug, Clone, Copy)]
struct Line {
    from: Point,
    to: Point,
}

fn moved(mut p: Point) -> Point {
    p.x += 100;
    p
}

fn main() {
    let a = Point { x: 1, y: 2 };
    let mut b = a;
    b.x = 9;
    println!("{a:?} {b:?} {:?}", moved(a));
    let mut line = Line { from: a, to: a };
    line.to.y = 7;
    let from = line.from;
    line.from.x = -1;
    println!("{line:?} {from:?} {a:?}");
    let mut points = [a; 3];
    points[0].x = 5;
    let mut first = points[0];
    first.y = 0;
    println!("{points:?} {first:?}");
    let grid = [[0u8; 2]; 2];
    let mut other = grid;
    other[1][0] = 3;
    println!("{grid:?} {other:?}");
    let mut pair = (a, 1);
    let copy = pair;
    pair.0.x = 77;
    pair.1 = 2;
    println!("{pair:?} {copy:?}");
    for mut p in points {
        p.x = 0;
    }
    let again = || a;
    let mut c = again();
    c.x = 50;
    println!("{points:?} {:?}", again());
}
"#,
        r"Point { x: 1, y: 2 } Point { x: 9, y: 2 } Point { x: 101, y: 2 }
Line { from: Point { x: -1, y: 2 }, to: Point { x: 1, y: 7 } } Point { x: 1, y: 2 } Point { x: 1, y: 2 }
[Point { x: 5, y: 2 }, Point { x: 1, y: 2 }, Point { x: 1, y: 2 }] Point { x: 5, y: 0 }
[[0, 0], [0, 0]] [[0, 0], [3, 0]]
(Point { x: 77, y: 2 }, 2) (Point { x: 1, y: 2 }, 1)
[Point { x: 5, y: 2 }, Point { x: 1, y: 2 }, Point { x: 1, y: 2 }] Point { x: 1, y: 2 }
",
    );
}

#[test]
fn destructuring_and_blocks() {
    same_as_rustc(
        r#"
struct Config {
    name: String,
    size: (u32, u32),
}

fn fib(n: u32) -> u32 {
    let (mut a, mut b) = (0, 1);
    for _ in 0..n {
        (a, b) = (b, a + b);
    }
    a
}

fn classify(n: i32) -> &'static str {
    const LIMIT: i32 = 10;
    fn is_even(n: i32) -> bool {
        n == 0 || is_odd(n - 1)
    }
    fn is_odd(n: i32) -> bool {
        n != 0 && is_even(n - 1)
    }
    fn is_big(n: i32) -> bool {
        n > LIMIT
    }
    match n {
        n if is_big(n) => "big",
        n if is_even(n) => "even",
        _ => "odd",
    }
}

fn main() {
    println!("{} {} {} {}", fib(30), classify(4), classify(7), classify(11));
    let (mut x, mut y, rest);
    [x, y] = [1, 2];
    (x, _, rest) = (y, 5, "rest");
    y += x;
    println!("{x} {y} {rest}");
    let config = Config { name: "main".into(), size: (3, 4) };
    let name;
    let width;
    Config { name, size: (width, _) } = config;
    println!("{name} {width}");
    let found = 'search: {
        for i in 1..100 {
            if i * i > 50 {
                break 'search Some(i);
            }
        }
        None
    };
    println!("{found:?}");
    let (ref mut p, q) = (1, 2);
    *p += q;
    println!("{p}");
    let numbers = [1, 2, 3, 4];
    if let [first, .., last] = numbers {
        println!("{first} {last}");
    }
}
"#,
        r"832040 even odd big
2 4 rest
main 3
Some(8)
3
1 4
",
    );
}

#[test]
fn division_follows_the_types() {
    same_as_rustc(
        r#"
struct Stats {
    total: f64,
    items: u32,
}

impl Stats {
    fn total(&self) -> f64 {
        self.total
    }
    fn mean(&self) -> f64 {
        self.total / self.items as f64
    }
}

fn ratio<T: Into<f64>>(a: T, b: T) -> f64 {
    a.into() / b.into()
}

fn main() {
    let s = Stats { total: 7.0, items: 2 };
    println!("{} {} {}", s.total / 2.0, s.mean(), s.items / 4);
    println!("{}", s.total() / 4.0);
    let values = [7.0, 8.0];
    let pair = (7.0, 7);
    println!("{} {} {}", values[0] / 2.0, pair.0 / 2.0, pair.1 / 2);
    let half = |x: f64| x / 2.0;
    let halve = |x: i32| x / 2;
    println!("{} {}", half(7.0), halve(7));
    println!("{}", values.iter().map(|v| v / 2.0).sum::<f64>());
    println!("{} {}", ratio(7, 2), ratio(1.0, 4.0));
    let total: f64 = vec![1.0, 2.0, 4.0].iter().sum();
    println!("{:.3} {}", total / 3.0, (total / 3.0).floor());
    println!("{} {}", 7 / 2 * 2, 7.0 / 2.0 * 2.0);
}
"#,
        r"3.5 3.5 0
1.75
3.5 3.5 3
3.5 3
7.5
3.5 0.25
2.333 2
6 7
",
    );
}

#[test]
fn format_macros_match_std() {
    same_as_rustc(
        r#"
use std::fmt; use std::fmt::Write as _;
struct P { x: i32 } impl fmt::Display for P { fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result { write!(f, "<{}>", self.x)?; writeln!(f)?; write!(f, "{{{}}}", self.x * 2) } }
struct W(Vec<P>); impl fmt::Display for W { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { for (i, p) in self.0.iter().enumerate() { if i > 0 { write!(f, ", ")?; } write!(f, "{p}")?; } f.write_str(".") } }
enum E { A, B(f64) } impl fmt::Display for E { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { match self { E::A => f.pad("A"), E::B(x) => write!(f, "B{x}") } } }
fn show<T: fmt::Display>(t: T) -> String { format!("[{t}] {}", t) }
fn main() {
    let (i, n, b, c, s, st) = (5, -3i64, true, 'q', "str", String::from("own"));
    println!("{}{}", i, n); println!("{} {i} {0} {n:?} {b} {b:?} {c} {s} {st}", i); println!("{{}} {{{i}}} }}{{"); println!(); print!("a"); print!("{}\n", 1.0); println!("{} {} {} {}", 1.0, 1e21, 1.5e-9, f64::NAN); println!("{} {}", -0.0f64, 0.1f32); println!("{:.2} {:.0} {:.0} {:.1}", 1.005, 2.5, 3.5f32, f64::INFINITY);
    println!("{} {}", u64::MAX, i128::MIN); println!("{} {} {}", &&i, &mut 7, &&st); println!("{}", P { x: 1 }); println!("{}|{}", W(vec![P { x: 1 }, P { x: 2 }]), E::B(2.0)); println!("{:>3}|{}", E::A, E::A); println!("{}", show(1.0)); println!("{} {}", show("x"), show(String::from("y"))); println!("{} {}", show(P { x: 3 }), show('c'));
    let mut o = String::new(); write!(o, "{}-{}", i, s).unwrap(); writeln!(o, "{st}").unwrap(); writeln!(o).unwrap(); write!(&mut o, "z").unwrap(); println!("{o:?}"); let r = &mut o; write!(r, "{}", 9).unwrap(); println!("{r}");
    let bx: Box<i32> = Box::new(4); let rc = std::rc::Rc::new(String::from("rc")); let cow: std::borrow::Cow<str> = "cow".into(); println!("{bx} {rc} {cow} {}", rc.len()); let w = 5; println!("{i:w$}|{i:>1$}|{:?}", s, 4); let cr = &c; let br = &&b; println!("{cr} {br} {}", *cr); let mut m = 3; { let mm = &mut m; *mm += 1; println!("{mm} {}", *mm); } println!("{}", format!("{}{}", format!("{i}"), "é{}")); println!("{}", format_args!("{} {}", 1, 2)); let e: Result<i32, _> = "x".parse::<i32>(); println!("{} {}", e.clone().unwrap_err(), e.is_err()); eprintln!("{i}"); let u = (1, 2.0); println!("{} {}", u.0, u.1); println!("{0} {0} {1}", 2.0, 3); assert_eq!(format!("{}", u.1 as f32), "2"); let v = [1.5, 2.0]; for x in &v { print!("{x} "); } for x in v.iter() { print!("{} ", x); } println!("{}", std::path::Path::new("a/b").display());
}
"#,
        r#"5-3
5 5 5 -3 true true q str own
{} {5} }{

a1
1 1000000000000000000000 0.0000000015 NaN
-0 0.1
1.00 2 4 inf
18446744073709551615 -170141183460469231731687303715884105728
5 7 own
<1>
{2}
<1>
{2}, <2>
{4}.|B2
  A|A
[1] 1
[x] x [y] y
[<3>
{6}] <3>
{6} [c] c
"5-strown\n\nz"
5-strown

z9
4 rc cow 2
    5|   5|"str"
q true q
4 4
5é{}
1 2
invalid digit found in string true
1 2
2 2 3
1.5 2 1.5 2 a/b
"#,
    );
}

#[test]
fn formatting_matches_std() {
    same_as_rustc(
        r#"
use std::fmt;

struct Hex(Vec<u8>);

impl fmt::Debug for Hex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in &self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Packet {
    id: u16,
    body: Hex,
    ratio: f64,
}

struct Money(i64);

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&format!("${}.{:02}", self.0 / 100, self.0 % 100))
    }
}

struct Server {
    port: u16,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server").field("port", &self.port).finish()
    }
}

fn main() {
    println!("{:#010b} {:#06x} {:08.3} {:+}", 5, 255, 3.14159, 7);
    println!("{:x} {:X} {:b} {:o}", -1i8, -1i32, -2i8, 8);
    let (w, p) = (9, 2);
    println!("[{:w$.p$}] [{:>1$}] [{:.*}] [{:<w$}]", 1.23456, 6, 3, 2.0, "ab");
    println!("{:?} {:?} {} {:?}", 1.0, 1e21, 1e21, 0.1 + 0.2);
    println!("{:.1} {:.1} {:.0} {:.0}", 0.25, 0.35, 2.5, 3.5);
    let packet = Packet { id: 7, body: Hex(vec![1, 171]), ratio: 2.0 };
    println!("{packet:?}");
    println!("{packet:#?}");
    println!("[{:>8}] [{:<8}] [{:^8}] [{:*^9}]", Money(1234), Money(5), Money(99), Money(100));
    println!("{:?} {:#?}", Server { port: 80 }, Server { port: 81 });
    println!("{:?} {:?} {:?}", "tab\t\"q\" \u{1}", '\'', "é\u{200b}");
    println!("{:5}|{:<5}|{:^5}|{:>5}|{:05}", 42, 42, 42, 42, -42);
    println!("{:?} {:?}", Some("x"), vec![(1, 'a'), (2, 'b')]);
    println!("{{}} {0} {1} {0}", 1, 2);
    println!("{:e} {:E}", 1500.0, 0.00012);
}
"#,
        r#"0b00000101 0x00ff 0003.142 +7
ff FFFFFFFF 11111110 10
[     1.23] [     6] [2.000] [ab       ]
1.0 1e21 1000000000000000000000 0.30000000000000004
0.2 0.3 2 4
Packet { id: 7, body: 01ab, ratio: 2.0 }
Packet {
    id: 7,
    body: 01ab,
    ratio: 2.0,
}
[  $12.34] [$0.05   ] [ $0.99  ] [**$1.00**]
Server { port: 80 } Server {
    port: 81,
}
"tab\t\"q\" \u{1}" '\'' "é\u{200b}"
   42|42   | 42  |   42|-0042
Some("x") [(1, 'a'), (2, 'b')]
{} 1 2 1
1.5e3 1.2E-4
"#,
    );
}

#[test]
fn generic_bounds_type_closures() {
    same_as_rustc(
        r#"
use std::collections::hash_map::Entry;
use std::collections::{btree_map, BTreeMap, HashMap};

struct Memo<F: Fn(u64) -> u64> { f: F, seen: HashMap<u64, u64>, calls: u32 }
impl<F: Fn(u64) -> u64> Memo<F> {
    fn get(&mut self, n: u64) -> u64 {
        match self.seen.entry(n) {
            Entry::Occupied(e) => *e.get(),
            Entry::Vacant(e) => {
                self.calls += 1;
                let v = (self.f)(*e.key());
                *e.insert(v)
            }
        }
    }
}
struct Pair<A, B, F> where F: Fn(A, B) -> f32 { a: A, b: B, f: F }
struct Wrap<F: FnMut(u8) -> u8>(F, u8);
enum Event<F: Fn(i16) -> i16> { Call(F) }
struct Sums<I: Iterator<Item = u8>> { it: I, sum: u8 }
impl<I: Iterator<Item = u8>> Iterator for Sums<I> {
    type Item = u8;
    fn next(&mut self) -> Option<u8> {
        self.sum = self.sum.wrapping_add(self.it.next()?);
        Some(self.sum)
    }
}

fn main() {
    let mut m = Memo { f: |n| (1..=n).product(), seen: HashMap::new(), calls: 0 };
    println!("{} {} {} {}", m.get(20), m.get(5), m.get(20), m.calls);
    let p = Pair { a: 7, b: 2, f: |a, b| a as f32 / b as f32 * 0.1 };
    println!("{}", (p.f)(p.a, p.b));
    let mut w = Wrap(|x| x.wrapping_mul(3), 100);
    println!("{}", (w.0)(w.1));
    let Event::Call(f) = Event::Call(|x| x.wrapping_add(30000));
    println!("{}", f(10000));
    println!("{:?}", Sums { it: vec![200, 100, 3].into_iter(), sum: 0 }.collect::<Vec<_>>());

    let mut b = BTreeMap::from([(1, "x"), (2, "y")]);
    if let btree_map::Entry::Vacant(e) = b.entry(3) {
        *e.insert("z") = "w";
    }
    if let btree_map::Entry::Occupied(mut e) = b.entry(1) {
        println!("{} {}", e.insert("q"), e.get());
    }
    if let Some(e) = b.last_entry() {
        println!("{:?}", e.remove_entry());
    }
    println!("{b:?}");
}
"#,
        r#"2432902008176640000 120 2432902008176640000 2
0.35
44
-25536
[200, 44, 47]
x q
(3, "w")
{1: "q", 2: "y"}
"#,
    );
}

#[test]
fn integers_keep_their_width() {
    same_as_rustc(
        r#"
#[derive(Clone, Copy)]
struct Pixel {
    r: u8,
    level: u32,
}

fn fnv(text: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in text.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn main() {
    let p = Pixel { r: 250, level: 0xf000_0001 };
    println!("{} {} {}", p.r.wrapping_add(10), p.level | 0x0800_0000, !p.level);
    println!("{} {} {}", !0u8, !5i8, (p.level ^ 0xffff_ffff) >> 1);
    println!("{} {}", fnv("hello"), fnv("overflowing text"));
    let mut state = 0x2545_f491_4f6c_dd1d;
    let last = (0..5).map(|_| xorshift(&mut state)).last();
    println!("{last:?}");
    println!("{} {}", 1u32 << 31, 1i32 << 31);
    println!("{:?} {:?}", 200u8.overflowing_add(100), i32::MIN.overflowing_neg());
    println!("{:?} {:?}", 200u8.checked_add(100), 200u8.checked_add(50));
    println!("{} {}", 200u8.saturating_add(100), (-100i8).saturating_sub(100));
    println!("{:?} {:?}", 1u8.checked_shl(8), 3u16.checked_pow(11));
    println!("{} {}", 0x1234_5678u32.rotate_left(8), 0x81u8.rotate_right(1));
    println!("{} {}", u16::MAX.count_ones(), 40u64.leading_zeros());
    println!("{} {}", (-7i32).rem_euclid(3), (-7i32) / 2);
}
"#,
        r"4 4160749569 268435454
255 -6 134217727
1335831723 3822067344
Some(17042631632679757710)
2147483648 -2147483648
(44, true) (-2147483648, true)
None Some(250)
255 -128
None None
878082066 192
16 58
2 -3
",
    );
}

#[test]
fn iterator_chains_match_std() {
    same_as_rustc(
        r#"
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, VecDeque};
#[derive(Debug, Clone, Copy, PartialEq)]
struct P { x: i32, y: f64 }
#[derive(Debug, Clone)]
struct Q { name: String, n: u8, v: Vec<i32> }
fn evens(v: &[i32]) -> impl Iterator<Item = &i32> + '_ { v.iter().filter(|x| **x % 2 == 0) }
fn bump(v: &mut [i32], by: i32) { for x in v.iter_mut() { *x += by; } for (i, x) in v.iter_mut().enumerate() { *x *= i as i32; } }
fn takes(x: &mut i32) { *x += 100; }
fn sum_to(n: u64) -> u64 { (1..=n).sum() }
fn main() {
    let v = vec![5, 3, 8, -1, 4, 4];
    println!("{} {} {}", v.iter().sum::<i32>(), v.iter().copied().sum::<i32>(), v.iter().map(|&x| x as i64).product::<i64>());
    println!("{:?} {:?}", v.iter().max(), v.iter().min());
    println!("{:?} {:?}", v.iter().copied().max(), v.iter().filter(|x| **x > 100).max());
    println!("{:?}", v.iter().enumerate().filter(|(i, x)| i % 2 == 0 && **x > 0).map(|(i, x)| (i, *x)).collect::<Vec<_>>());
    println!("{:?}", v.iter().enumerate().filter(|&(i, &x)| i % 2 == 1 || x > 4).collect::<Vec<_>>());
    println!("{:?}", v.iter().zip(v.iter().skip(1)).map(|(a, b)| b - a).collect::<Vec<i32>>());
    println!("{:?}", v.iter().zip(1..).map(|(a, b)| a * b).collect::<Vec<i32>>());
    println!("{:?}", (0..5).zip(10..).collect::<Vec<(i32, i32)>>());
    println!("{:?}", (0..10).rev().step_by(3).collect::<Vec<i32>>());
    println!("{:?}", (0..10).step_by(3).map(|x| x * x).collect::<Vec<i32>>());
    println!("{:?}", (0..=9u16).step_by(3).rev().collect::<Vec<_>>());
    println!("{:?}", v.iter().rev().enumerate().map(|(i, x)| x * i as i32).collect::<Vec<_>>());
    println!("{:?}", v.iter().enumerate().rev().map(|(i, x)| x * i as i32).collect::<Vec<_>>());
    println!("{:?}", v.iter().take(3).collect::<Vec<_>>());
    println!("{:?}", v.iter().skip(2).take(2).map(|x| x + 1).collect::<Vec<_>>());
    println!("{:?}", v.iter().take(4).skip(2).map(|x| x + 1).collect::<Vec<_>>());
    println!("{:?}", v.iter().take(usize::MAX).count());
    println!("{:?}", v.iter().skip(usize::MAX).count());
    println!("{:?}", v.iter().take_while(|x| **x > 0).collect::<Vec<_>>());
    println!("{:?}", v.iter().skip_while(|x| **x > 0).collect::<Vec<_>>());
    println!("{:?}", v.iter().filter_map(|x| if x % 2 == 0 { Some(x / 2) } else { None }).collect::<Vec<_>>());
    println!("{:?}", ["1", "x", "3"].iter().filter_map(|s| s.parse::<i32>().ok()).sum::<i32>());
    println!("{:?} {:?}", v.iter().position(|&x| x == 8), v.iter().position(|x| *x == 80));
    println!("{:?} {:?}", v.iter().find(|&&x| x < 0), v.iter().find(|x| **x > 80));
    println!("{} {}", v.iter().any(|x| *x == 4), v.iter().all(|x| *x > -2));
    println!("{} {}", v[..0].iter().any(|x| *x == 4), v[..0].iter().all(|x| *x > -2));
    println!("{}", v.iter().fold(String::new(), |acc, x| format!("{acc}{x},")));
    println!("{:?}", v.iter().fold((0, 1i64), |(s, p), x| (s + x, p * *x as i64)));
    println!("{:?}", v.iter().fold(None, |m: Option<i32>, x| match m { Some(y) if y > *x => Some(y), _ => Some(*x) }));
    let mut calls = 0;
    v.iter().for_each(|x| calls += x);
    println!("{calls}");
    let mut seen = Vec::new();
    let n = v.iter().inspect(|x| seen.push(**x)).filter(|x| **x > 3).take(2).count();
    println!("{n} {seen:?}");
    let mut c = 0;
    let w: Vec<i32> = (0..4).map(|x| { c += x; c }).collect();
    println!("{c} {w:?}");
    let mut c = 10;
    let w: Vec<i32> = (0..4).map(move |x| { c += x; c }).collect();
    println!("{c} {w:?}");
    let ps = vec![P { x: 1, y: 0.5 }, P { x: 2, y: 1.5 }];
    let mut qs: Vec<P> = ps.iter().map(|p| P { x: p.x + 1, ..*p }).collect();
    qs.iter_mut().for_each(|p| p.x *= 10);
    for p in &mut qs { p.y += 1.0; }
    for p in qs.iter_mut() { *p = P { x: p.x + 1, y: p.y }; }
    let mut rs: Vec<P> = qs.iter().copied().collect();
    rs[0].x = 0;
    for mut p in ps.iter().copied() { p.x = 99; print!("{} ", p.x); }
    println!("{ps:?} {qs:?} {rs:?} {}", ps.iter().map(|p| p.y).sum::<f64>());
    let mut a = vec![1, 2, 3];
    bump(&mut a, 2);
    bump(&mut a[1..], 1);
    for x in a.iter_mut() { takes(x); if *x > 110 { *x = 0; } }
    for x in &mut a { let y = &mut *x; *y += 1; }
    println!("{a:?}");
    for (x, y) in a.iter_mut().zip(&v) { *x += y; }
    for (x, y) in a.iter_mut().zip([10, 20, 30]) { if y == 20 { continue; } *x -= y; }
    println!("{a:?} {:?}", evens(&a).collect::<Vec<_>>());
    let mut fs = [1.5f32, 2.5, -0.1];
    fs.iter_mut().for_each(|f| *f = f.abs() * 1.1);
    println!("{fs:?} {} {:?}", fs.iter().sum::<f32>(), fs.iter().copied().fold(f32::MIN, f32::max));
    let q = vec![Q { name: "a".into(), n: 250, v: vec![1] }, Q { name: "b".into(), n: 9, v: vec![] }];
    println!("{:?}", q.iter().map(|q| q.name.as_str()).collect::<Vec<_>>());
    println!("{:?}", q.iter().map(|q| q.n as u32).sum::<u32>());
    println!("{:?}", q.iter().filter(|q| q.v.is_empty()).map(|q| q.name.clone() + "!").collect::<Vec<_>>());
    println!("{:?}", q.into_iter().map(|mut q| { q.v.push(3); q }).collect::<Vec<_>>());
    let grid = vec![vec![1, 2, 3], vec![4, 5, 6]];
    println!("{:?}", (0..3).map(|c| grid.iter().map(|r| r[c]).sum::<i32>()).collect::<Vec<_>>());
    println!("{:?}", grid.iter().map(|r| r.iter().map(|x| x * 2).collect::<Vec<_>>()).collect::<Vec<_>>());
    println!("{}", grid.iter().flat_map(|r| r.iter()).filter(|x| **x % 2 == 1).count());
    println!("{}", grid.iter().flatten().map(|x| x * x).sum::<i32>());
    let mut it = v.iter();
    println!("{:?} {:?}", it.by_ref().take(2).collect::<Vec<_>>(), it.next());
    println!("{} {:?}", it.any(|x| *x == -1), it.collect::<Vec<_>>());
    let mut it = 0..10;
    println!("{:?} {:?}", it.find(|x| *x > 3), it);
    let mut it = (0..10).filter(|x| x % 3 == 0);
    println!("{:?} {:?}", it.position(|x| x == 3), it.next());
    println!("{} {}", sum_to(10), sum_to(1 << 20));
    println!("{:?}", "a-b_c".chars().filter(|c| c.is_alphabetic()).map(|c| c.to_ascii_uppercase()).collect::<String>());
    println!("{} {}", "hello".chars().filter(|&c| c == 'l').count(), "hey".bytes().map(|b| b as u32).sum::<u32>());
    let m: BTreeMap<i32, i32> = (0..4).map(|x| (x, x * x)).collect();
    println!("{} {:?}", m.iter().map(|(k, v)| k * v).sum::<i32>(), m.values().copied().filter(|v| *v > 1).collect::<Vec<_>>());
    let h: HashMap<&str, usize> = ["x", "yy"].iter().map(|s| (*s, s.len())).collect();
    println!("{}", h.values().map(|v| v * 2).sum::<usize>());
    let d: VecDeque<i32> = v.iter().copied().collect();
    println!("{} {:?}", d.iter().map(|x| x + 1).sum::<i32>(), d.iter().enumerate().find(|(_, x)| **x == 8));
    let cells: Vec<Cell<i32>> = (0..3).map(Cell::new).collect();
    cells.iter().for_each(|c| c.set(c.get() + 1));
    println!("{}", cells.iter().map(|c| c.get()).sum::<i32>());
    let rc = RefCell::new(vec![1, 2, 3]);
    println!("{}", rc.borrow().iter().map(|x| x * 3).sum::<i32>());
    for x in rc.borrow_mut().iter_mut() { *x += 1; }
    println!("{rc:?}");
    let mut arr = [1, 2, 3];
    for x in arr { arr[2] = x; print!("{x} "); }
    println!("{arr:?}");
    let mut hooks: Vec<Box<dyn Fn() -> i32>> = Vec::new();
    for i in 0..3 { hooks.push(Box::new(move || i * 2)); }
    for (i, x) in v.iter().enumerate().take(2) { hooks.push(Box::new(move || i as i32 * 100 + x)); }
    println!("{:?}", hooks.iter().map(|h| h()).collect::<Vec<_>>());
    'o: for i in (0..5).rev() { for (j, x) in v.iter().enumerate() { if j > i { continue 'o; } if *x + i as i32 == 7 { break 'o; } print!("{i}{j} "); } }
    println!();
    println!("{:?}", v.iter().map(|x| { let y = x * 2; if y > 6 { return 0; } y }).collect::<Vec<_>>());
    println!("{:?}", v.iter().map(|x| x.checked_sub(4).filter(|x| *x > 0)).collect::<Vec<_>>());
    let s: u8 = [200u8, 50].iter().sum(); println!("{s}");
    println!("{:?}", (1..=20u64).product::<u64>());
    println!("{:?} {:?}", (1..=25u128).product::<u128>(), (i64::MAX - 2..=i64::MAX).map(|x| x as i128).sum::<i128>());
    println!("{:?}", (u128::MAX - 1..=u128::MAX).rev().collect::<Vec<_>>());
    println!("{:?}", (0..=2u8).rev().chain(250..=255).collect::<Vec<u8>>());
    println!("{:?}", (-3i64..=-1).rev().map(|x| x.pow(3)).collect::<Vec<_>>());
    println!("{:?}", [1.5, 0.5].iter().cloned().map(|x: f64| x.powi(2)).fold(0.0, |a, b| a + b));
}
"#,
        r#"23 23 -1920
Some(8) Some(-1)
Some(8) None
[(0, 5), (2, 8), (4, 4)]
[(0, 5), (1, 3), (2, 8), (3, -1), (5, 4)]
[-2, 5, -9, 5, 0]
[5, 6, 24, -4, 20, 24]
[(0, 10), (1, 11), (2, 12), (3, 13), (4, 14)]
[9, 6, 3, 0]
[0, 9, 36, 81]
[9, 6, 3, 0]
[0, 4, -2, 24, 12, 25]
[20, 16, -3, 16, 3, 0]
[5, 3, 8]
[9, 0]
[9, 0]
6
0
[5, 3, 8]
[-1, 4, 4]
[4, 2, 2]
4
Some(2) None
Some(-1) None
true true
false true
5,3,8,-1,4,4,
(23, -1920)
Some(8)
23
2 [5, 3, 8]
6 [0, 1, 3, 6]
10 [10, 11, 13, 16]
99 99 [P { x: 1, y: 0.5 }, P { x: 2, y: 1.5 }] [P { x: 21, y: 1.5 }, P { x: 31, y: 2.5 }] [P { x: 0, y: 1.5 }, P { x: 31, y: 2.5 }] 2
[101, 101, 1]
[96, 104, -21] [96, 104]
[1.6500001, 2.75, 0.11000001] 4.51 2.75
["a", "b"]
259
["b!"]
[Q { name: "a", n: 250, v: [1, 3] }, Q { name: "b", n: 9, v: [3] }]
[5, 7, 9]
[[2, 4, 6], [8, 10, 12]]
3
91
[5, 3] Some(8)
true [4, 4]
Some(4) 5..10
Some(1) Some(6)
55 549756338176
"ABC"
2 326
36 [4, 9]
6
29 Some((2, 8))
6
18
RefCell { value: [2, 3, 4] }
1 2 3 [1, 2, 3]
[0, 2, 4, 5, 103]
40 
[0, 6, 0, -2, 0, 0]
[Some(1), None, Some(4), None, None, None]
250
2432902008176640000
15511210043330985984000000 27670116110564327418
[340282366920938463463374607431768211455, 340282366920938463463374607431768211454]
[2, 1, 0, 250, 251, 252, 253, 254, 255]
[-1, -8, -27]
2.5
"#,
    );
}

#[test]
fn iterators_can_be_cloned() {
    same_as_rustc(
        r#"
fn main() { let v = vec![1, 2, 3, 4]; let mut a = v.iter().map(|x| x * 2); a.next(); let mut b = a.clone(); println!("{:?} {:?} {:?}", b.next(), a.next(), a.next()); println!("{:?} {:?}", a.collect::<Vec<_>>(), b.collect::<Vec<_>>()); let it = (1..).step_by(3); println!("{:?} {:?}", it.clone().take(2).collect::<Vec<i32>>(), it.take(3).collect::<Vec<i32>>()); let mut c = v.iter(); c.next(); let d = c.clone(); c.next(); println!("{} {}", c.len(), d.len()); let w = "a b c".split(' '); println!("{} {:?}", w.clone().count(), w.collect::<Vec<_>>()); let mut p = "12+3".chars().peekable(); p.next(); let q = p.clone(); println!("{:?} {:?}", p.next(), q.collect::<String>()); let mut e = "xyz".chars().enumerate(); e.next(); for (i, c) in e.clone() { print!("{i}{c} "); } println!("{:?}", e.next()); println!("{:?}", v.iter().cycle().skip(2).take(5).collect::<Vec<_>>()); println!("{:?}", "ab".chars().cycle().take(5).collect::<String>()); }
"#,
        r#"Some(4) Some(4) Some(6)
[8] [6, 8]
[1, 4] [1, 4, 7]
2 3
3 ["a", "b", "c"]
Some('2') "2+3"
1y 2z Some((1, 'y'))
[3, 4, 1, 2, 3]
"ababa"
"#,
    );
}

#[test]
fn macros_expand_everywhere() {
    same_as_rustc(
        r#"
use std::collections::BTreeMap;

trait Area {
    fn area(&self) -> f64;
}

macro_rules! shapes {
    ($($name:ident($($field:ident),*) => $area:expr;)+) => {
        $(
            struct $name { $($field: f64),* }
            impl Area for $name {
                fn area(&self) -> f64 {
                    $(let $field = self.$field;)*
                    $area
                }
            }
        )+
    };
}

shapes! {
    Square(side) => side * side;
    Triangle(base, height) => base * height / 2.0;
}

macro_rules! largest {
    ($x:expr) => { $x };
    ($x:expr, $($rest:expr),+) => {{
        let a = $x;
        let b = largest!($($rest),+);
        if a > b { a } else { b }
    }};
}

macro_rules! map {
    ($($k:expr => $v:expr),* $(,)?) => {{
        let mut m = BTreeMap::new();
        $(m.insert($k, $v);)*
        m
    }};
}

macro_rules! swap {
    ($a:expr, $b:expr) => {
        let t = $a;
        $a = $b;
        $b = t;
    };
}

macro_rules! declare {
    ($name:ident = $value:expr) => { let $name = $value; };
}

macro_rules! count {
    () => { 0usize };
    ($head:tt $($tail:tt)*) => { 1usize + count!($($tail)*) };
}

fn main() {
    let shapes: Vec<Box<dyn Area>> =
        vec![Box::new(Square { side: 3.0 }), Box::new(Triangle { base: 1.5, height: 3.0 })];
    println!("{:?}", shapes.iter().map(|s| s.area()).collect::<Vec<_>>());
    let (a, b) = (7, 8);
    println!("{} {} {}", largest!(3, 9, 4), largest!(1, b, a), largest!(b, a) * 2);
    println!("{:?}", map! { "x" => 1, "y" => 2 + 3, });
    let mut t = 1;
    let mut u = 2;
    swap!(t, u);
    println!("{t} {u}");
    declare!(half = 7.0 / 2.0);
    println!("{half} {}", count!(a (b c) [d] 5));
}
"#,
        r#"[9.0, 2.25]
9 8 16
{"x": 1, "y": 5}
2 1
3.5 4
"#,
    );
}

#[test]
fn options_are_copied_out() {
    same_as_rustc(
        r#"
#[derive(Clone, Copy, Debug)] struct P { x: i32 } struct H { o: Option<P>, v: Vec<Option<P>>, r: Result<P, i32> }
fn main() { let o = Some(P { x: 1 }); let mut a = o.unwrap(); a.x = 5; println!("{o:?} {a:?}"); let mut b = o.expect("e"); b.x = 6; println!("{o:?}"); let mut c = o.unwrap_or(P { x: 0 }); c.x = 7; println!("{o:?}"); let mut h = H { o, v: vec![o, None], r: Ok(P { x: 2 }) }; let mut d = h.o.unwrap(); d.x = 8; println!("{:?}", h.o); let mut e = h.v[0].unwrap(); e.x = 9; println!("{:?}", h.v); let mut f = h.r.unwrap(); f.x = 1; println!("{:?}", h.r); if let Some(mut g) = h.o { g.x = 3; } println!("{:?}", h.o); let mut i = h.v[0].or(None).unwrap(); i.x = 4; println!("{:?}", h.v); h.o.as_mut().unwrap().x = 11; println!("{:?}", h.o); let mut t = o.map(|p| p).unwrap(); t.x = 12; println!("{o:?}"); let mut z = o; z.as_mut().unwrap().x = 1; println!("{o:?}"); let mut y = h.o.take().unwrap(); y.x += 1; println!("{y:?} {:?}", h.o); let mut q = h.v.iter().flatten().next().copied().unwrap(); q.x = 0; println!("{:?}", h.v); }
"#,
        r"Some(P { x: 1 }) P { x: 5 }
Some(P { x: 1 })
Some(P { x: 1 })
Some(P { x: 1 })
[Some(P { x: 1 }), None]
Ok(P { x: 2 })
Some(P { x: 1 })
[Some(P { x: 1 }), None]
Some(P { x: 11 })
Some(P { x: 1 })
Some(P { x: 1 })
P { x: 12 } None
[Some(P { x: 1 }), None]
",
    );
}

#[test]
fn options_used_in_place() {
    same_as_rustc(
        r#"
use std::cell::RefCell;
use std::collections::*;
use std::panic::{catch_unwind, AssertUnwindSafe};
#[derive(Debug, Clone, Copy, PartialEq)]
struct P { x: i32, y: i32 }
#[derive(Debug, Clone, PartialEq)]
enum E { A(i32), B { n: Vec<i32> }, C }
fn first_even(v: &[i32]) -> Option<&i32> { let mut it = v.iter(); while let Some(x) = it.next() { if x % 2 == 0 { return Some(x); } } None }
fn walk(n: i32) -> Vec<i32> { let mut st = vec![n]; let mut out = vec![]; while let Some(t) = st.pop() { out.push(t); if t > 1 { st.push(t / 2); st.push(t - 2); } } out }
fn bump(v: &mut i32) { *v += 100; }
fn peek(s: &RefCell<Vec<i32>>) -> i32 { if let Some(x) = s.borrow().last() { *x } else { -1 } }
fn main() {
    let mut v = vec![1, 2, 3];
    if let Some(x) = v.get(1) { println!("{x}"); }
    if let Some(x) = v.get(9) { println!("{x}"); } else { println!("none"); }
    if let Some(x) = v.get_mut(0) { *x += 5; *x *= 2; }
    if let Some(x) = v.last_mut() { bump(x); }
    if let Some(x) = v.first_mut() { let y = x; *y += 1; }
    println!("{v:?} {:?}", first_even(&v));
    if let Some(&x) = v.first() { println!("{}", x + 1); }
    if let Some(x) = v.get(0).copied() { println!("{}", x / 2); }
    if let Some(2) = v.get(1) { println!("two"); }
    if let Some(n @ 1..=5) = v.get(1).copied() { println!("small {n}"); }
    if let Some(x) = v.get_mut(1) { if *x == 2 { *x = 9; println!("{}", *x + 1); } }
    println!("{:?} {:?}", walk(9), walk(0));
    let mut ps = vec![P { x: 1, y: 2 }, P { x: 3, y: 4 }];
    if let Some(p) = ps.get_mut(0) { p.x = 7; } if let Some(p) = ps.last_mut() { *p = P { x: 0, y: p.y }; }
    if let Some(mut p) = ps.get(0).copied() { p.x = -1; println!("{p:?}"); }
    if let Some(P { x, y }) = ps.first() { println!("{x} {y}"); }
    if let Some(P { x, .. }) = ps.first_mut() { *x += 1; }
    println!("{ps:?}"); let q = ps.pop().unwrap(); println!("{q:?} {}", ps.len());
    let mut m: HashMap<String, i32> = HashMap::new(); m.insert("a".into(), 1);
    if let Some(x) = m.get("a") { println!("{x}"); } if let Some(x) = m.get_mut("a") { *x += 41; } if let None = m.get("b") { println!("no b"); }
    let mut n = 0; if let Some(x) = m.get(&"a".to_string()) { n = *x; } m.insert("a".into(), n + 1); println!("{} {:?}", m["a"], m.get("zz"));
    match m.get("a") { Some(x) => println!("got {x}"), None => println!("nothing") } match m.get("q") { None => println!("nothing"), Some(x) => println!("got {x}") }
    let r = match m.get_mut("a") { Some(x) => { *x += 1; *x } _ => 0 }; println!("{r}");
    let w = match v.iter().next() { Some(x) => x * 2, None => 0 }; println!("{w}");
    let mut bm: BTreeMap<i32, Vec<i32>> = BTreeMap::new(); bm.insert(1, vec![1]); if let Some(l) = bm.get_mut(&1) { l.push(2); } if let Some(l) = bm.get(&1) { println!("{l:?} {}", l.len()); }
    let mut hp: HashMap<(i32, i32), P> = HashMap::new(); hp.insert((1, 2), P { x: 1, y: 1 }); if let Some(p) = hp.get_mut(&(1, 2)) { p.y = 5; } let c = hp.get(&(1, 2)).copied().unwrap(); println!("{c:?} {hp:?}");
    let mut dq: VecDeque<i32> = (0..5).collect(); let mut s = 0; while let Some(x) = dq.pop_front() { s = s * 10 + x; if x == 1 { dq.push_back(9); } } println!("{s} {}", dq.is_empty());
    let mut it = "a1b2".chars(); let mut o = String::new(); while let Some(c) = it.next() { if c.is_ascii_digit() { continue; } o.push(c); if let Some(d) = it.next() { o.push(d); o.push('-'); } } println!("{o}");
    let mut pk = [1, 1, 2, 3, 3].iter().peekable(); while let Some(x) = pk.next() { let mut k = 1; while pk.peek() == Some(&x) { pk.next(); k += 1; } print!("{x}*{k} "); } println!();
    let rc = RefCell::new(vec![4, 5]); println!("{}", peek(&rc)); if let Some(x) = rc.borrow_mut().pop() { println!("{x}"); } println!("{rc:?} {}", peek(&RefCell::new(vec![])));
    let e = vec![E::A(1), E::B { n: vec![1, 2] }, E::C]; if let Some(E::B { n }) = e.get(1) { println!("{n:?}"); } if let Some(E::A(k)) = e.get(1) { println!("{k}"); } else { println!("not A"); }
    let mut a = [1, 2, 3]; if let Some(x) = a.get_mut(2) { *x = 0; } if let Some(x) = a[1..].first() { println!("{x}"); } if let Some(x) = a[..2].last_mut() { *x = 8; } println!("{a:?}");
    let ones = vec![true, false]; if let Some(b) = ones.get(1) { println!("{}", !b); } println!("{} {}", ones.last().unwrap(), v.first().unwrap());
    println!("{} {} {}", v.pop().unwrap(), v.last().copied().unwrap_or(0), v.get(77).copied().unwrap_or(-7)); println!("{:?}", v.get(0).map(|x| x * 3)); println!("{:?}", m.get("a").map(|x| x + 1).unwrap_or(0));
    let words = ["x", "yy"]; println!("{} {}", words.last().unwrap(), words.get(5).copied().unwrap_or("dflt")); println!("{:?} {:?}", words.first().map(|w| w.len()), words.iter().next().unwrap());
    let mut fs: Vec<Box<dyn Fn() -> i32>> = vec![]; let mut st = vec![1, 2]; while let Some(x) = st.pop() { fs.push(Box::new(move || x * 10)); } println!("{:?}", fs.iter().map(|f| f()).collect::<Vec<_>>());
    let mut e1: Vec<i32> = vec![]; for (i, r) in [catch_unwind(AssertUnwindSafe(|| e1.pop().unwrap())), catch_unwind(|| *Vec::<i32>::new().first().expect("empty list"))].into_iter().enumerate() { match r { Ok(x) => println!("{i} {x}"), Err(e) => println!("{i} {}", e.downcast_ref::<String>().cloned().or(e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap()) } }
    let mut no: Vec<Option<i32>> = vec![Some(1), None]; while let Some(x) = no.pop() { println!("{x:?}"); } let Some(z) = v.get(0) else { return }; println!("{z}"); let Some(k) = v.get(50) else { println!("end"); return }; println!("{k}");
}
"#,
        r#"2
none
[13, 2, 103] Some(2)
14
6
two
small 2
10
[9, 7, 5, 3, 1, 1, 2, 0, 1, 3, 1, 1, 4, 2, 0, 1, 2, 0, 1] [0]
P { x: -1, y: 2 }
7 2
[P { x: 8, y: 2 }, P { x: 0, y: 4 }]
P { x: 0, y: 4 } 1
1
no b
43 None
got 43
nothing
44
26
[1, 2] 2
P { x: 1, y: 5 } {(1, 2): P { x: 1, y: 5 }}
12349 true
a1-b2-
1*2 2*1 3*2 
5
5
RefCell { value: [4] } -1
[1, 2]
not A
2
[1, 8, 0]
true
false 13
103 9 -7
Some(39)
45
yy dflt
Some(1) "x"
[20, 10]
0 called `Option::unwrap()` on a `None` value
1 empty list
None
Some(1)
13
end
"#,
    );
}

#[test]
fn ordering_and_discriminants() {
    same_as_rustc(
        r#"
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Low = 10,
    Mid,
    High = 5,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Default, Clone)]
struct Version {
    major: u32,
    minor: u32,
    tag: Option<String>,
}

#[derive(PartialEq, Eq, Debug)]
struct Task {
    cost: u32,
    name: &'static str,
}

impl Ord for Task {
    fn cmp(&self, other: &Self) -> Ordering {
        other.cost.cmp(&self.cost).then_with(|| self.name.cmp(other.name))
    }
}

impl PartialOrd for Task {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn main() {
    println!("{} {} {}", Level::Low as i32, Level::Mid as i32, Level::High as i32);
    println!("{} {:?}", Level::Low < Level::High, Level::Mid.max(Level::Low));
    let mut levels = vec![Level::High, Level::Low, Level::Mid];
    levels.sort();
    println!("{levels:?}");
    let v = Version { major: 1, ..Version::default() };
    println!("{:?} {}", v, v < Version { minor: 1, ..v.clone() });
    println!("{}", Some(1) > None && Ok::<i32, i32>(9) < Err(0));
    println!("{:?}", 1.cmp(&2).then(Ordering::Greater).reverse());
    let mut heap = BinaryHeap::new();
    for n in [3, 1, 2] {
        heap.push(Reverse(n));
    }
    while let Some(Reverse(n)) = heap.pop() {
        print!("{n} ");
    }
    let mut tasks = BinaryHeap::from(vec![
        Task { cost: 5, name: "b" },
        Task { cost: 2, name: "a" },
        Task { cost: 5, name: "c" },
    ]);
    while let Some(t) = tasks.pop() {
        print!("{}{} ", t.name, t.cost);
    }
    println!();
    println!("{:?} {:?}", (1, "b") < (1, "c"), 1.0f64.partial_cmp(&f64::NAN));
}
"#,
        r"10 11 5
false Mid
[High, Low, Mid]
Version { major: 1, minor: 0, tag: None } true
true
Greater
1 2 3 a2 c5 b5 
true None
",
    );
}

#[test]
fn parentheses_only_group() {
    same_as_rustc(
        r#"
trait Area { fn area(&self) -> f64; }
struct Side(i64);
impl Area for Side { fn area(&self) -> f64 { self.0 as f64 / 4.0 } }
fn half(a: &(dyn Area + Send)) -> f64 { a.area() / 2.0 }
fn int(x: (i32)) -> (i32) { x / 2 }
fn call(f: &(dyn Fn(i32) -> i32)) -> i32 { f(7) / 2 }
fn one(v: &mut (i32,)) -> (i32,) { v.0 += 1; (v.0 / 2,) }
fn class(x: u8) -> u8 {
    match x {
        (0 | 1) => 1,
        (2..=5) => 2,
        n @ (6 | 7) => n + 100,
        (n) if n > 250 => n - 1,
        (_) => 3,
    }
}
enum Tok { Op(char), Num(i32) }
fn prec(t: Option<&Tok>) -> (char, u8) {
    let (op, p) = match t {
        Some(Tok::Op(c @ ('+' | '-'))) => (*c, 1),
        Some(Tok::Op('*')) => ('*', 2),
        Some(Tok::Num(n @ (1 | 2))) => ('n', *n as u8),
        _ => return ('?', 0),
    };
    (op, p)
}
fn main() {
    println!("{} {} {} {:?}", half(&Side(7)), int(9), call(&|x| x * 3), one(&mut (4,)));
    println!("{:?}", (0..9).chain(250..=255).map(class).collect::<Vec<_>>());
    let toks = [Tok::Op('-'), Tok::Op('*'), Tok::Op('/'), Tok::Num(2), Tok::Num(3)];
    println!("{:?} {:?}", toks.iter().map(|t| prec(Some(t))).collect::<Vec<_>>(), prec(None));
    let (x) = 5;
    let (a, (b)) = (1, 2);
    let (c,) = (3.5,);
    let &(p) = &4;
    let (f, ..) = (6, 7);
    let [(q), ..] = [8, 9];
    println!("{x} {a} {b} {c} {p} {f} {q}");
    if let (Some((r))) = Some(3) {
        println!("{r}");
    }
}
"#,
        r"0.875 4 10 (2,)
[1, 1, 2, 2, 2, 2, 106, 107, 3, 3, 250, 251, 252, 253, 254]
[('-', 1), ('*', 2), ('?', 0), ('n', 2), ('?', 0)] ('?', 0)
5 1 2 3.5 4 6 8
3
",
    );
}

#[test]
fn parsing_and_text() {
    same_as_rustc(
        r#"
fn main() {
    println!("{:?} {:?}", "256".parse::<u8>().map_err(|e| e.to_string()), "255".parse::<u8>());
    println!("{:?} {:?}", " 1".parse::<i32>().map_err(|e| e.to_string()), "+7".parse::<i32>());
    println!("{:?} {:?}", "".parse::<i32>().map_err(|e| e.to_string()), "-129".parse::<i8>().is_err());
    println!("{:?} {:?}", "1e3".parse::<f64>(), "x".parse::<f64>().map_err(|e| e.to_string()));
    println!("{:?} {:?}", "true".parse::<bool>(), "yes".parse::<bool>().map_err(|e| e.to_string()));
    println!("{:?} {:?}", i64::from_str_radix("-ff", 16), u8::from_str_radix("12", 2).is_err());
    println!("{} {} {}", (-2.5f64).round(), 2.5f64.round(), 0.49999999999999994f64.round());
    println!("{} {} {}", 'é'.is_alphabetic(), '٣'.is_numeric(), '_'.is_alphanumeric());
    println!("{:?} {:?}", String::from_utf8(vec![104, 105]), String::from_utf8(vec![0xff]).is_err());
    println!("{} {}", String::from_utf8_lossy(&[104, 0xff]), std::str::from_utf8(&[0xe9]).is_err());
    let s = "héllo";
    println!("{} {} {:?} {:?}", &s[..1], &s[3..], s.get(1..2), s.find('l'));
    println!("{:?} {:?}", s.char_indices().nth(2), s.bytes().nth(1));
    println!("{:?}", "a,b,,c".split(',').collect::<Vec<_>>());
    println!("{:?} {:?}", "k=v=w".split_once('='), "x".split_once('='));
}
"#,
        r#"Err("number too large to fit in target type") Ok(255)
Err("invalid digit found in string") Ok(7)
Err("cannot parse integer from empty string") true
Ok(1000.0) Err("invalid float literal")
Ok(true) Err("provided string was not `true` or `false`")
Ok(-255) true
-3 3 0
true true false
Ok("hi") true
h� true
h llo None Some(3)
Some((3, 'l')) Some(195)
["a", "b", "", "c"]
Some(("k", "v=w")) None
"#,
    );
}

#[test]
fn ranges_cross_the_exact_number_limit() {
    same_as_rustc(
        r#"
fn show(a: u64, b: u64) { let mut c = 0; for i in a..b { println!("{}", i); c += 1; if c > 8 { break; } } }
fn main() { for i in 9007199254740989u64..9007199254740995 { println!("{}", i); } show(9007199254740990, 9007199254740994); show(1 << 60, (1 << 60) + 2); for i in -9007199254740994i64..=-9007199254740989 { println!("{}", i); } for i in u64::MAX - 1..=u64::MAX { println!("{}", i); } for i in (9007199254740989u64..9007199254740995).rev() { println!("{}", i); } for i in 254u8..=255 { println!("{}", i); } let e: Vec<f64> = vec![]; println!("{:?} {:?}", e.iter().sum::<f64>(), e.iter().product::<f64>()); }
"#,
        r"9007199254740989
9007199254740990
9007199254740991
9007199254740992
9007199254740993
9007199254740994
9007199254740990
9007199254740991
9007199254740992
9007199254740993
1152921504606846976
1152921504606846977
-9007199254740994
-9007199254740993
-9007199254740992
-9007199254740991
-9007199254740990
-9007199254740989
18446744073709551614
18446744073709551615
9007199254740994
9007199254740993
9007199254740992
9007199254740991
9007199254740990
9007199254740989
254
255
-0.0 1.0
",
    );
}

#[test]
fn recursive_functions_check_overflow() {
    same_as_rustc(
        r#"
use std::panic::catch_unwind;

fn fib(n: i32) -> i32 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
fn wide(n: i32) -> i32 { if n < 2 { n * 50000 } else { wide(n - 1) + wide(n - 2) } }
fn tri(n: i32) -> i32 { if n <= 0 { 0 } else { n + tri(n - 1) } }
fn pow(b: i32, n: i32) -> i32 { if n == 0 { 1 } else { b * pow(b, n - 1) } }
fn down(n: i32, step: i32) -> i32 { if n > 0 { down(n - step, step) } else { n } }
fn grow(n: i32) -> i32 { if n < -2_000_000_000 { n } else { grow(n * 3 - 1) } }
fn ack(m: i32, n: i32) -> i32 {
    if m == 0 {
        n + 1
    } else if n == 0 {
        ack(m - 1, 1)
    } else {
        ack(m - 1, ack(m, n - 1))
    }
}
fn gcd(a: i32, b: i32) -> i32 { if b == 0 { a } else { gcd(b, a % b) } }
fn small(n: u8) -> u8 { if n < 2 { n } else { small(n - 1) + small(n - 2) } }
fn long(n: i64) -> i64 { if n == 0 { 1 } else { 10 * long(n - 1) } }
fn above(n: u32) -> u32 { if n == 0 { 4_000_000_000 } else { above(n - 1) + n } }
fn swap(a: i32, b: i32, n: i32) -> i32 {
    if n == 0 {
        a + b
    } else {
        let c = a + b;
        let d = c - a * 2;
        swap(c, d, n - 1)
    }
}
fn acc(n: i32, sum: i32) -> i32 {
    if n == 0 {
        return sum;
    }
    let (mut t, mut i) = (sum, 0);
    while i < 3 {
        t += n;
        i += 1;
    }
    acc(n - 1, t)
}
fn halves(n: i32, d: i32) -> i32 { if n < 3 { n } else { halves(n / d, d) + 1 } }

fn text<R: std::fmt::Debug + 'static>(f: impl FnOnce() -> R + std::panic::UnwindSafe) -> String {
    match catch_unwind(f) {
        Ok(v) => format!("{v:?}"),
        Err(e) => match e.downcast_ref::<&str>() {
            Some(s) => s.to_string(),
            None => e.downcast_ref::<String>().cloned().unwrap_or_default(),
        },
    }
}

fn main() {
    // Hot first, so that the failing calls run compiled code.
    for _ in 0..30 {
        (fib(12), wide(3), tri(30), pow(2, 10), down(100, 3), grow(-700_000_000));
        (ack(2, 3), gcd(1071, 462), small(10), long(5), above(10), swap(1, 1, 5), acc(10, 0), halves(1000, 3));
    }
    println!("{} {} {}", fib(20), wide(20), text(|| wide(25)));
    println!("{} {}", tri(3000), text(|| 2_147_000_000 + tri(3000)));
    println!("{} {} {}", pow(2, 30), pow(-2, 31), text(|| pow(2, 31)));
    println!("{} {}", pow(-46340, 2), text(|| pow(46341, 2)));
    println!("{} {}", down(2147483647, 1073741823), down(10, 3));
    println!("{} {}", text(|| grow(-1)), text(|| grow(-5)));
    println!("{} {} {}", ack(2, 60), gcd(2147483647, 2), gcd(-48, 18));
    println!("{} {}", small(13), text(|| small(14)));
    println!("{} {}", long(18), text(|| long(19)));
    println!("{} {}", above(24_000 / 10), text(|| above(1000) + 294_967_295));
    println!("{} {}", swap(3, 4, 10), text(|| swap(3, 4, 200)));
    println!("{} {}", acc(300, 0), text(|| acc(1500, 2_144_000_000)));
    println!("{} {}", halves(2147483647, 2), text(|| halves(5, 0)));
    println!("{}", fib(20));
}
"#,
        r"6765 338250000 attempt to add with overflow
4501500 attempt to add with overflow
1073741824 -2147483648 attempt to multiply with overflow
2147395600 attempt to multiply with overflow
-1073741822 -2
attempt to multiply with overflow -2130812689
123 1 6
233 attempt to add with overflow
1000000000000000000 attempt to multiply with overflow
4002881200 attempt to add with overflow
32 attempt to add with overflow
135450 2147377250
31 attempt to divide by zero
6765
",
    );
}

#[test]
fn single_precision_floats_are_rounded() {
    same_as_rustc(
        r#"
fn main() {
    let a = 0.1f32;
    let b = 0.2f32;
    println!("{} {}", a + b, a as f64);
    println!("{} {}", 16777216.0f32 + 1.0, 1.0f32 / 3.0);
    let v = [0.1f32, 0.2, 0.3];
    println!("{} {}", v.iter().sum::<f32>(), v[0] * v[1]);
    println!("{:?} {} {:?}", 1.0f32, 1e10f32, f32::MAX);
    println!("{} {}", 2.0f32.sqrt(), 2.0f64.sqrt());
    println!("{} {}", 0.1f32 + 0.2f32 == 0.3f32, 0.1 + 0.2 == 0.3);
}
"#,
        r"0.3 0.10000000149011612
16777216 0.33333334
0.6 0.020000001
1.0 10000000000 3.4028235e38
1.4142135 1.4142135623730951
true false
",
    );
}

#[test]
fn slice_views_as_receivers() {
    same_as_rustc(
        r#"
fn main() { let mut a = [1, 2, 3, 4]; for x in a[..2].iter_mut() { *x *= 10; } println!("{a:?}"); a[1..3].iter_mut().for_each(|x| *x += 1); println!("{a:?}"); for (i, x) in a[2..].iter_mut().enumerate() { *x += i as i32 * 100; } println!("{a:?}"); let mut v = vec![vec![1, 2, 3], vec![4]]; for x in v[0][1..].iter_mut().rev() { *x = 0; } println!("{v:?}"); if let Some(x) = v[0][..1].first_mut() { *x = 5; } if let Some(r) = v[1..].last_mut() { r.push(6); } if let Some(x) = v[0][1..].get_mut(1) { *x = 7; } println!("{v:?}"); *v[0][..2].last_mut().unwrap() = 8; v[0][1..].swap(0, 1); println!("{v:?}"); struct S { d: [u8; 4] } let mut s = S { d: [1, 2, 3, 4] }; if let Some(x) = s.d[..3].last_mut() { *x = 200; } for x in s.d[1..].iter_mut() { *x -= 1; } println!("{:?}", s.d); let t = &mut s.d[1..]; if let Some(x) = t.first_mut() { *x = 77; } if let Some(x) = t[1..].first_mut() { *x = 78; } println!("{:?}", s.d); }
"#,
        r"[10, 20, 3, 4]
[10, 21, 4, 4]
[10, 21, 4, 104]
[[1, 0, 0], [4]]
[[5, 0, 7], [4, 6]]
[[5, 7, 8], [4, 6]]
[1, 1, 199, 3]
[1, 77, 78, 3]
",
    );
}

#[test]
fn slice_views_in_methods() {
    same_as_rustc(
        r#"
trait Bump { fn bump(&mut self); fn total(&self) -> i32; }
impl Bump for [i32] { fn bump(&mut self) { for x in self.iter_mut() { *x += 1; } } fn total(&self) -> i32 { self.iter().sum() } }
fn fill(s: &mut [i32], v: i32) { for x in s { *x = v; } }
fn quick(s: &mut [i32]) { if s.len() < 2 { return; } let p = s[s.len() - 1]; let mut i = 0; for j in 0..s.len() - 1 { if s[j] < p { s.swap(i, j); i += 1; } } let n = s.len() - 1; s.swap(i, n); let (a, b) = s.split_at_mut(i); quick(a); quick(&mut b[1..]); }
fn main() { let mut a = [1, 2, 3, 4]; a[1..].bump(); println!("{a:?} {}", a[2..].total()); fill(&mut a[..2], 0); println!("{a:?}"); let mut v = vec![5, 3, 9, 1, 7, 2]; quick(&mut v); println!("{v:?}"); v[1..5].reverse(); println!("{v:?}"); let w = v[2..].iter_mut().max().unwrap(); *w = 0; println!("{v:?}"); for c in v[1..].chunks_mut(2) { if let Some(x) = c.first_mut() { *x = -1; } c[0] -= 1; } println!("{v:?}"); if let Some((h, t)) = v[..3].split_first_mut() { *h = 100; t[0] = 101; if let Some(x) = t.last_mut() { *x = 102; } } println!("{v:?}"); let it = v[3..].iter_mut(); for x in it { *x *= 2; } println!("{v:?}"); let mut g = vec![vec![0; 3]; 2]; for r in g[1..].iter_mut() { r[1] = 1; for x in r[..1].iter_mut() { *x = 7; } } println!("{g:?}"); v[..2].iter_mut().zip([1, 2]).for_each(|(a, b)| *a += b); println!("{v:?} {}", v[..2].iter_mut().map(|x| { *x += 1; *x }).sum::<i32>()); }
"#,
        r"[1, 3, 4, 5] 9
[0, 0, 4, 5]
[1, 2, 3, 5, 7, 9]
[1, 7, 5, 3, 2, 9]
[1, 7, 5, 3, 2, 0]
[1, -2, 5, -2, 2, -2]
[100, 101, 102, -2, 2, -2]
[100, 101, 102, -4, 4, -4]
[[0, 0, 0], [7, 1, 0]]
[102, 104, 102, -4, 4, -4] 206
",
    );
}

#[test]
fn slices_are_views() {
    same_as_rustc(
        r#"
fn fill(values: &mut [i32], with: i32) {
    for v in values.iter_mut() {
        *v = with;
    }
}

fn quicksort(v: &mut [i32]) {
    if v.len() <= 1 {
        return;
    }
    let pivot = v.len() - 1;
    let mut store = 0;
    for i in 0..pivot {
        if v[i] < v[pivot] {
            v.swap(i, store);
            store += 1;
        }
    }
    v.swap(store, pivot);
    let (left, right) = v.split_at_mut(store);
    quicksort(left);
    quicksort(&mut right[1..]);
}

fn main() {
    let mut v = vec![5, 3, 9, 1, 7, 2];
    v[1..4].sort();
    println!("{v:?}");
    v[2..].reverse();
    println!("{v:?}");
    fill(&mut v[..2], 0);
    println!("{v:?}");
    for x in &mut v[4..] {
        *x *= 10;
    }
    println!("{v:?} {}", v[4..].iter().sum::<i32>());
    v[1..3].copy_from_slice(&[8, 9]);
    v[3..5].swap(0, 1);
    println!("{v:?}");
    let taken: Vec<i32> = v.drain(1..3).collect();
    println!("{taken:?} {v:?}");
    let mut w = [4, 1, 3, 9, 2, 8];
    quicksort(&mut w);
    println!("{w:?} {:?}", w[1..5].binary_search(&4));
    println!("{:?} {:?}", [vec![1, 2], vec![3]].concat(), w[..4].chunks(3).last());
    println!("{:?}", w.iter().rev().skip_while(|x| **x > 4).collect::<Vec<_>>());
}
"#,
        r"[5, 1, 3, 9, 7, 2]
[5, 1, 2, 7, 9, 3]
[0, 0, 2, 7, 9, 3]
[0, 0, 2, 7, 90, 30] 120
[0, 8, 9, 90, 7, 30]
[8, 9] [0, 90, 7, 30]
[1, 2, 3, 4, 8, 9] Ok(2)
[1, 2, 3] Some([4])
[4, 3, 2, 1]
",
    );
}

#[test]
fn text_sorting_and_options() {
    same_as_rustc(
        r#"
#[derive(Clone, Copy, Debug)] struct P { x: i32 }
fn words(s: &str) -> Vec<(usize, String)> { let mut out = vec![]; let mut cur = String::new(); let mut at = 0; for (i, c) in s.char_indices() { if c.is_whitespace() { if !cur.is_empty() { out.push((at, std::mem::take(&mut cur))); } } else { if cur.is_empty() { at = i; } cur.push(c); } } if !cur.is_empty() { out.push((at, cur)); } out }
fn pal(s: &str) -> bool { s.chars().rev().eq(s.chars()) && s.chars().rev().collect::<String>() == s }
fn vowels(s: &String) -> usize { s.chars().filter(|c| matches!(c, 'a' | 'e' | 'i' | 'o' | 'u')).count() }
fn caesar(s: &str, k: u8) -> String { s.chars().map(|c| if c.is_ascii_lowercase() { ((c as u8 - b'a' + k) % 26 + b'a') as char } else { c }).collect() }
fn main() {
    let s = "héllo wörld 😀 ab"; println!("{:?}", words(s)); println!("{} {}", pal("racecar"), pal("ab😀")); println!("{} {}", vowels(&"education".to_string()), caesar("xyz abc!", 3));
    println!("{:?}", s.chars().rev().collect::<String>()); println!("{:?}", s.char_indices().filter(|(_, c)| !c.is_ascii()).collect::<Vec<_>>()); println!("{:?}", s.char_indices().rev().take(3).collect::<Vec<_>>());
    println!("{:?} {:?}", s.chars().max(), s.chars().position(|c| c == 'w')); println!("{:?}", s.chars().zip(s.chars().skip(1)).filter(|(a, b)| a < b).map(|(a, b)| format!("{a}{b}")).collect::<Vec<_>>().join("|"));
    println!("{} {} {} {}", s.len(), "".is_empty(), s.is_empty(), String::from("é").len()); let st = String::from(s); println!("{} {} {} {}", st.starts_with("hé"), st.ends_with(&"ab".to_string()), st.contains("wör"), s.contains(&st[0..3])); println!("{} {} {}", s.starts_with('h'), s.starts_with(|c: char| c == 'x'), s.contains(char::is_whitespace)); println!("{}", s.starts_with(&['a', 'h'][..]));
    let mut it = s.chars(); it.next(); println!("{:?} {:?}", it.as_str(), it.clone().next()); let rest: String = it.by_ref().take(3).collect(); println!("{rest} {:?}", it.as_str()); println!("{:?} {:?} {:?}", s.chars().nth(1), s.chars().last(), "".chars().next()); for (i, c) in s.chars().enumerate() { if c == '😀' { println!("{i}"); break; } } for c in "ab".chars().chain("é".chars()) { print!("{c}."); } println!();
    let mut p = s.chars().peekable(); let mut n = 0; while let Some(c) = p.next() { if c == 'l' && p.peek() == Some(&'l') { n += 1; } } println!("{n}"); let digits: u32 = "a1b22".chars().filter_map(|c| c.to_digit(10)).sum(); println!("{digits}"); println!("{}", "abc".chars().all(char::is_alphanumeric)); println!("{:?}", "a,b;c".split(|c| c == ',' || c == ';').map(|s| s.to_uppercase()).collect::<Vec<_>>()); println!("{}", "hello".chars().map(|c| c.to_string()).collect::<String>()); println!("{}", vec!["x", "y"].iter().map(|s| s.repeat(2)).collect::<String>()); println!("{}", ["p", "q"].iter().copied().collect::<String>());
    let mut v = vec![5, 3, 9, 1]; v.swap(0, 3); v[1..].swap(0, 1); println!("{v:?}"); v[1..].sort(); println!("{v:?}"); let mut w: Vec<i64> = (0..20).map(|x| (x * 7919) % 101 - 50).collect(); w.sort(); println!("{w:?}"); w.push(i64::MIN); w.push(i64::MAX); w.sort_unstable(); println!("{:?} {:?}", w.first(), w.last()); let mut u = [3u8; 10]; u[4] = 1; u.sort(); println!("{u:?}"); let mut st2 = vec!["b", "a"]; st2.sort(); println!("{st2:?}"); { let sl = &mut w[..12]; sl.sort_by(|a, b| b.cmp(a)); sl.swap(0, 11); sl.sort(); } println!("{w:?}");
    let o = Some(P { x: 1 }); let mut a = o.unwrap(); a.x = 5; println!("{o:?} {a:?} {} {}", o.is_some(), o.is_none()); let r: Result<i32, String> = Err("bad".into()); println!("{} {} {}", r.is_ok(), r.is_err(), (&r).is_err()); let mut oo = Some(3); let m = &mut oo; println!("{}", m.is_some()); *m = None; println!("{} {}", m.is_none(), oo.is_some()); println!("{}", Some(2).unwrap() + Ok::<i32, String>(3).unwrap()); println!("{}", v.iter().max().unwrap() + v.iter().min().unwrap()); println!("{:?}", v.iter().max().is_some()); let mut cc = 'a'; cc.make_ascii_uppercase(); println!("{cc} {}", 'a'); let i = 9; let bad: Option<P> = if i > 3 { None } else { o }; println!("{}", v.get(i).is_some()); 
}
"#,
        r#"[(0, "héllo"), (7, "wörld"), (14, "😀"), (19, "ab")]
true false
5 abc def!
"ba 😀 dlröw olléh"
[(1, 'é'), (8, 'ö'), (14, '😀')]
[(20, 'b'), (19, 'a'), (18, ' ')]
Some('😀') Some(6)
"hé|lo| w|wö| 😀| a|ab"
21 true false 2
true true true true
true false true
true
"éllo wörld 😀 ab" Some('é')
éll "o wörld 😀 ab"
Some('é') Some('b') None
12
a.b.é.
1
5
true
["A", "B", "C"]
hello
xxyy
pq
[1, 9, 3, 5]
[1, 3, 5, 9]
[-50, -47, -44, -41, -28, -25, -22, -19, -9, -6, -3, 0, 13, 16, 19, 22, 32, 35, 38, 41]
Some(-9223372036854775808) Some(9223372036854775807)
[1, 3, 3, 3, 3, 3, 3, 3, 3, 3]
["a", "b"]
[-9223372036854775808, -50, -47, -44, -41, -28, -25, -22, -19, -9, -6, -3, 0, 13, 16, 19, 22, 32, 35, 38, 41, 9223372036854775807]
Some(P { x: 1 }) P { x: 5 } true false
false true true
true
true false
5
10
true
A a
false
"#,
    );
}

#[test]
fn trait_objects_call_the_right_method() {
    same_as_rustc(
        r#"
use std::rc::Rc;

trait Named {
    fn id(&self) -> u32;
    fn label(&self) -> String {
        format!("base{}", self.id())
    }
}
trait Shape: Named {
    fn area(&self) -> f64;
    fn scale(&mut self, k: f64, by: u8) -> f64;
    fn larger(&self, o: &dyn Shape) -> bool {
        self.area() > o.area()
    }
    fn unbox(self: Box<Self>) -> f64;
}

#[derive(Debug)]
struct Circle { r: f64 }
#[derive(Debug)]
struct Rect { w: f64, h: f64 }
#[derive(Debug, Clone, Copy)]
enum Blob { Big(f64), Small }
struct Of<T> { v: T }

impl Named for Circle { fn id(&self) -> u32 { 1 } }
impl Named for Rect {
    fn id(&self) -> u32 { 2 }
    fn label(&self) -> String { "rect".into() }
}
impl Named for Blob {
    fn id(&self) -> u32 { match self { Blob::Big(_) => 3, Blob::Small => 4 } }
}
impl<T> Named for Of<T> { fn id(&self) -> u32 { 5 } }
impl Named for i32 { fn id(&self) -> u32 { *self as u32 } }

impl Shape for Circle {
    fn area(&self) -> f64 { self.r * self.r }
    fn scale(&mut self, k: f64, by: u8) -> f64 { self.r *= k; self.r / by as f64 }
    fn unbox(self: Box<Self>) -> f64 { self.r }
}
impl Shape for Rect {
    fn area(&self) -> f64 { self.w * self.h }
    fn scale(&mut self, k: f64, by: u8) -> f64 { self.w *= k; self.h += by as f64; self.w }
    fn larger(&self, _: &dyn Shape) -> bool { false }
    fn unbox(self: Box<Self>) -> f64 { self.w }
}
impl Shape for Blob {
    fn area(&self) -> f64 { if let Blob::Big(x) = self { *x } else { 0.5 } }
    fn scale(&mut self, k: f64, by: u8) -> f64 {
        *self = if by > 1 { Blob::Big(k) } else { Blob::Small };
        k / 2.0
    }
    fn unbox(self: Box<Self>) -> f64 { -1.0 }
}
impl<T: Copy + Into<f64>> Shape for Of<T> {
    fn area(&self) -> f64 { self.v.into() / 2.0 }
    fn scale(&mut self, k: f64, _: u8) -> f64 { k }
    fn unbox(self: Box<Self>) -> f64 { self.v.into() }
}

fn grow(s: &mut dyn Shape) -> f64 { s.scale(3.0, 2) + s.area() }

trait Visitor { fn visit(&mut self, n: i64) -> bool; }
struct Sum { t: i64 }
struct Count(u8);
impl Visitor for Sum { fn visit(&mut self, n: i64) -> bool { self.t += n; self.t > 5 } }
impl Visitor for Count {
    fn visit(&mut self, _: i64) -> bool { self.0 = self.0.wrapping_add(200); false }
}
fn drive(v: &mut dyn Visitor) -> usize { (0..5).filter(|i| v.visit(*i)).count() }

fn main() {
    let mut v: Vec<Box<dyn Shape>> = vec![
        Box::new(Circle { r: 2.0 }),
        Box::new(Rect { w: 1.5, h: 3.0 }),
        Box::new(Blob::Big(7.0)),
        Box::new(Blob::Small),
        Box::new(Of { v: 5u8 }),
        Box::new(Of { v: 2.5f32 }),
    ];
    println!("{}", v.iter().map(|s| s.area()).sum::<f64>());
    println!("{:?}", v.iter_mut().map(|s| s.scale(2.0, 3)).collect::<Vec<_>>());
    for s in v.iter() {
        println!("{} {} {:.2} {}", s.id(), s.label(), s.area(), s.larger(&*v[0]));
    }
    let (mut c, mut b) = (Circle { r: 1.0 }, Blob::Small);
    println!("{} {} {:?} {:?}", grow(&mut c), grow(&mut b), c, b);
    println!("{} {}", grow(v[1].as_mut()), grow(&mut *v[3]));
    let (mut s, mut n) = (Sum { t: 0 }, Count(0));
    println!("{} {} {} {}", drive(&mut s), s.t, drive(&mut n), n.0);
    let shared: Vec<Rc<dyn Shape>> = vec![Rc::new(Rect { w: 1.0, h: 1.0 }), Rc::new(Circle { r: 9.0 })];
    println!("{}", shared.iter().map(|x| x.area()).sum::<f64>());
    println!("{}", v.into_iter().map(|b| b.unbox()).sum::<f64>());
    let seven: Box<dyn Named> = Box::new(7i32);
    println!("{} {}", seven.id(), seven.label());

    let mut text = String::from("a");
    let more = &mut text;
    more.push_str("bc");
    more.push('d');
    let own = String::from("ef");
    more.push_str(&own);
    more.push_str(&own[..1]);
    text.push(char::from(65u8));
    println!("{} {}", text, text.len());
}
"#,
        r"19.75
[1.3333333333333333, 3.0, 1.0, 1.0, 2.0, 2.0]
1 base1 16.00 false
2 rect 18.00 false
3 base3 2.00 false
3 base3 2.00 false
5 base5 2.50 false
5 base5 1.25 false
10.5 4.5 Circle { r: 3.0 } Big(3.0)
81 4.5
2 10 0 232
82
18.5
7 base7
abcdefeA 8
",
    );
}

#[test]
fn values_are_dropped_in_order() {
    same_as_rustc(
        r#"
use std::rc::Rc;

struct Noisy(&'static str);

impl Drop for Noisy {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

struct Pair {
    left: Noisy,
    right: Noisy,
}

fn make(name: &'static str) -> Noisy {
    println!("make {name}");
    Noisy(name)
}

fn early(stop: bool) -> i32 {
    let _guard = make("guard");
    if stop {
        return 1;
    }
    println!("not stopped");
    2
}

fn main() {
    let _a = make("a");
    {
        let _b = make("b");
        println!("inner");
    }
    let c = make("c");
    drop(c);
    println!("{} {}", early(true), early(false));
    let mut d = make("d1");
    d = make("d2");
    println!("assigned {}", d.0);
    let pair = Pair { left: make("left"), right: make("right") };
    let left = pair.left;
    println!("moved {}", left.0);
    let shared = Rc::new(make("shared"));
    let other = Rc::clone(&shared);
    println!("count {}", Rc::strong_count(&other));
    drop(shared);
    println!("count {}", Rc::strong_count(&other));
    let mut list = vec![make("1"), make("2"), make("3")];
    list.remove(1);
    list.truncate(1);
    let _ = make("ignored");
    for i in 0..2 {
        let _each = make("each");
        if i == 0 {
            continue;
        }
        println!("end of loop");
    }
}
"#,
        r"make a
make b
inner
drop b
make c
drop c
make guard
drop guard
make guard
not stopped
drop guard
1 2
make d1
make d2
drop d1
assigned d2
make left
make right
moved left
make shared
count 2
count 1
make 1
make 2
make 3
drop 2
drop 3
make ignored
drop ignored
make each
drop each
make each
end of loop
drop each
drop 1
drop shared
drop left
drop right
drop d2
drop a
",
    );
}

#[test]
fn wide_integers_are_exact() {
    same_as_rustc(
        r#"
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0
    }
}

fn mul_mod(a: u64, b: u64, m: u64) -> u64 {
    (a as u128 * b as u128 % m as u128) as u64
}

fn main() {
    println!("{} {} {}", i64::MAX, i64::MIN, u64::MAX);
    println!("{} {}", i64::MAX - 1, u64::MAX - 1);
    let mut rng = Rng(42);
    println!("{} {} {}", rng.next(), rng.next(), rng.next() >> 60);
    let big: u64 = 9_007_199_254_740_993;
    println!("{} {} {}", big + 2, big * 1000, big % 10);
    println!("{}", (1..=20u64).product::<u64>());
    println!("{}", mul_mod(big, big + 4, 1_000_000_007));
    println!("{:?} {:?}", i64::MAX.checked_add(1), (i64::MAX - 1).checked_add(1));
    println!("{} {}", i64::MAX.wrapping_add(1), u64::MAX.wrapping_mul(3));
    println!("{} {}", i64::MAX.saturating_mul(2), 5u64.saturating_sub(6));
    println!("{}", u128::MAX);
    println!("{}", (big as i64 - 1) / 2);
    println!("{}", "18446744073709551615".parse::<u64>().unwrap() == u64::MAX);
}
"#,
        r"9223372036854775807 -9223372036854775808 18446744073709551615
9223372036854775806 18446744073709551614
10481999410520546993 4159066171780167020 6
9007199254740995 9007199254740993000 3
2432902008176640000
637905398
None Some(9223372036854775807)
-9223372036854775808 18446744073709551613
9223372036854775807 0
340282366920938463463374607431768211455
4503599627370496
true
",
    );
}

#[test]
fn writes_through_iter_mut() {
    same_as_rustc(
        r#"
use std::collections::*;
fn main() {
    let mut v = vec![3, 1, 2]; *v.iter_mut().min().unwrap() = 10; *v.iter_mut().max_by_key(|x| **x).unwrap() += 1; *v.iter_mut().last().unwrap() = 5; *v.iter_mut().nth(1).unwrap() = 6; println!("{v:?}");
    { let mut rs: Vec<&mut i32> = v.iter_mut().collect(); *rs[0] = 0; for r in rs.iter_mut() { **r += 1; } } println!("{v:?}"); { let (a, b): (Vec<&mut i32>, Vec<&mut i32>) = v.iter_mut().partition(|x| **x > 5); for x in a { *x = 100; } for x in b { *x = -1; } } println!("{v:?}");
    if let Some(x) = v.iter_mut().find(|x| **x == 100) { *x += 1; } if let Some(x) = v.iter_mut().rev().next() { *x += 1; } let mut it = v.iter_mut(); if let Some(x) = it.next() { *x = 42; } while let Some(x) = it.next() { *x *= 2; } println!("{v:?}");
    v.iter_mut().filter(|x| **x > 40).map(|x| { *x += 1; x }).for_each(|x| *x += 1); println!("{v:?}"); let s: i32 = v.iter_mut().map(|x| { let o = *x; *x = 0; o }).sum(); println!("{s} {v:?}"); v.iter_mut().fold(1, |a, x| { *x = a; a * 2 }); println!("{v:?}");
    let mut m: BTreeMap<i32, i32> = (1..4).map(|i| (i, i)).collect(); if let Some((_, x)) = m.iter_mut().find(|(k, _)| **k == 2) { *x = 20; } *m.values_mut().next().unwrap() = 9; if let Some(mut e) = m.last_entry() { *e.get_mut() = 77; } println!("{m:?}"); let mut vv = vec![vec![1], vec![2, 3]]; vv.iter_mut().max_by_key(|x| x.len()).unwrap().push(4); vv.iter_mut().for_each(|x| x.retain(|y| *y != 2)); println!("{vv:?}"); let mut st = [String::from("a"), String::from("b")]; for x in st.iter_mut().skip(1) { x.push('c'); } st.iter_mut().for_each(|x| *x = x.repeat(2)); println!("{st:?}");
    let mut g = [[0u8; 3]; 3]; for (i, r) in g.iter_mut().enumerate() { for (j, c) in r.iter_mut().enumerate() { *c = (i * 3 + j) as u8; } } for r in g.iter_mut() { r.swap(0, 2); } let c = g; g[0][0] = 99; println!("{g:?} {:?}", c[0]); let mut o = Some(3); if let Some(x) = &mut o { *x += 1; } if let Some(ref mut x) = o { *x += 1; } o.iter_mut().for_each(|x| *x *= 2); println!("{o:?} {:?}", o.as_mut().map(|x| { *x += 1; *x })); let mut d: VecDeque<i32> = [1, 2, 3].into(); if let Some(x) = d.front_mut() { *x = 8; } if let Some(x) = d.get_mut(1) { *x = 9; } if let Some(x) = d.back_mut() { *x = 7; } d[0] += 1; println!("{d:?} {:?} {:?}", d.get(1), d.back()); let mut t = (1, [1, 2]); if let Some(x) = t.1.iter_mut().next() { *x = t.0 + 5; } println!("{t:?}");
}
"#,
        r#"[3, 6, 5]
[1, 7, 6]
[-1, 100, 100]
[42, 202, 202]
[44, 204, 204]
452 [0, 0, 0]
[1, 2, 4]
{1: 9, 2: 20, 3: 77}
[[1], [3, 4]]
["aa", "bcbc"]
[[99, 1, 0], [5, 4, 3], [8, 7, 6]] [2, 1, 0]
Some(11) Some(11)
[9, 9, 7] Some(9) Some(7)
(1, [6, 2])
"#,
    );
}

/// What cannot be run exactly is refused, not guessed.
/// `thiserror` and `anyhow`: the output of a program built with those crates.
#[test]
fn error_types_convert_and_report() {
    same_as_rustc(
        r##"
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::error::Error as StdError;
use thiserror::Error;
#[derive(Debug, Error)]
enum AppErr {
    #[error("parse: {0}")] Int(#[from] std::num::ParseIntError),
    #[error("float: {0}")] Float(#[from] std::num::ParseFloatError),
    #[error("json at {} | {inner}", .0.line(), inner = .0)] Json(#[from] serde_json::Error),
    #[error("named {name} {code:03} {}", .name.len() + 1)] Named { name: String, code: i32 },
    #[error("pair {0:?} {1:>4}|{{x}}")] Pair(String, u8),
    #[error("float {0} of {max}", max = i32::MAX)] F(f64),
    #[error(transparent)] Other(#[from] Inner),
    #[error("wrapped")] Wrapped { #[source] cause: Inner },
    #[error("plain")] Plain,
}
#[derive(Debug, Error, Clone, PartialEq)]
#[error("inner {code} {}", self.code * 2)]
struct Inner { code: i32 }
#[derive(Debug, Error)]
#[error("generic {0}")]
struct Gen<T: std::fmt::Display + std::fmt::Debug>(T);
#[derive(Debug, Error)]
#[error("unit")]
struct Unit;
fn f(k: i32) -> std::result::Result<f64, AppErr> {
    Ok(match k {
        0 => "x".parse::<i32>()? as f64, 1 => "y".parse::<f64>()?, 2 => serde_json::from_str::<f64>("\n x")?,
        3 => return Err(AppErr::Named { name: "né".into(), code: 7 }), 4 => return Err(AppErr::Pair("a\"b".into(), 200)), 5 => return Err(AppErr::F(2.0)),
        6 => Err(Inner { code: 4 })?, 7 => return Err(AppErr::Wrapped { cause: Inner { code: 5 } }), 8 => return Err(AppErr::Plain), _ => 1.5,
    })
}
fn num(s: &str) -> Result<i32> {
    let n: i32 = s.parse().context("bad number")?;
    ensure!(n > 0, "not positive: {}", n);
    if n > 100 { bail!("too big {n}"); }
    Ok(n)
}
fn outer(s: &str) -> Result<i32> { let n = num(s).with_context(|| format!("reading {s:?}\nsecond line"))?; Ok(n * 2) }
fn app(k: i32) -> Result<f64> { Ok(f(k)?) }
fn opt(v: Option<u8>) -> Result<u8> { v.context("nothing there") }
fn main() -> Result<()> {
    for k in 0..10 {
        match f(k) { Ok(v) => println!("{v}"), Err(e) => println!("{e} | {} | {}", matches!(e, AppErr::Json(_)), e.source().map_or("none".into(), |s| s.to_string())) }
    }
    println!("{} {:>8}| {}", Gen(1.0), Gen("a").to_string(), Unit);
    println!("{:?} {:?}", num("5")?, outer("7")?);
    for s in ["x", "-1", "500"] { let e = num(s).unwrap_err(); println!("{e} / {e:#} / {e:?}"); }
    let e = outer("x").unwrap_err(); println!("{e}\n--\n{e:#}\n--\n{e:?}\n-- {}", e.root_cause()); for (i, c) in e.chain().enumerate() { println!("{i} {c}"); }
    let e = outer("-4").unwrap_err(); println!("{e:?}\n-- {}", e.root_cause());
    let e = app(7).unwrap_err(); println!("{e} / {e:#} / {e:?}"); let e = app(8).unwrap_err(); println!("{e} / {e:#} / {e:?}");
    println!("{} {:?}", opt(None).unwrap_err(), opt(Some(3))?);
    println!("{} {:?}", anyhow!("e {}", 1), anyhow!("plain")); let e = anyhow!("a").context("b").context("c"); println!("{e:#}");
    let e: anyhow::Error = Inner { code: 1 }.into(); println!("{e} {:?} {}", e.downcast_ref::<Inner>(), e.is::<Inner>());
    println!("{}", app(6).unwrap_err()); Ok(())
}
"##,
        r##"parse: invalid digit found in string | false | invalid digit found in string
float: invalid float literal | false | invalid float literal
json at 2 | expected value at line 2 column 2 | true | expected value at line 2 column 2
named né 007 4 | false | none
pair "a\"b"  200|{x} | false | none
float 2 of 2147483647 | false | none
inner 4 8 | false | none
wrapped | false | inner 5 10
plain | false | none
1.5
generic 1 generic a| unit
5 14
bad number / bad number: invalid digit found in string / bad number

Caused by:
    invalid digit found in string
not positive: -1 / not positive: -1 / not positive: -1
too big 500 / too big 500 / too big 500
reading "x"
second line
--
reading "x"
second line: bad number: invalid digit found in string
--
reading "x"
second line

Caused by:
    0: bad number
    1: invalid digit found in string
-- invalid digit found in string
0 reading "x"
second line
1 bad number
2 invalid digit found in string
reading "-4"
second line

Caused by:
    not positive: -4
-- not positive: -4
wrapped / wrapped: inner 5 10 / wrapped

Caused by:
    inner 5 10
plain / plain / plain
nothing there 3
e 1 plain
c: b: a
inner 1 2 Some(Inner { code: 1 }) true
inner 4 8
"##,
    );
}

#[test]
fn aliases_of_result_keep_the_error_type() {
    same_as_rustc(
        r##"
#[derive(Debug)] enum E { P(String), N } impl From<std::num::ParseIntError> for E { fn from(e: std::num::ParseIntError) -> Self { E::P(e.to_string()) } }
type Res<T> = Result<T, E>; type Result2<T, X = E> = std::result::Result<T, X>;
mod m { pub type Result<T> = std::result::Result<T, super::E>; pub fn g(s: &str) -> Result<i32> { Ok(s.parse::<i32>()?) } }
fn f(s: &str) -> Res<i32> { Ok(s.parse::<i32>()? + 1) } fn h(s: &str) -> Result2<i32> { let v: i32 = s.parse()?; Ok(v) } fn k(s: &str) -> m::Result<i32> { if s.is_empty() { return Err(E::N); } let v: i32 = s.parse()?; Ok(v) }
struct S; impl S { fn f(&self, s: &str) -> Res<u8> { Ok(s.parse::<u8>()? + 1) } } fn b(s: &str) -> Result<i32, Box<dyn std::error::Error>> { let v: i32 = s.parse()?; if v > 5 { return Err("big".into()); } Ok(v) }
fn main() { println!("{:?} {:?}", f("1"), f("x")); println!("{:?}", m::g("x")); println!("{:?}", h("x")); println!("{:?} {:?}", k(""), k("x")); println!("{:?}", S.f("x")); println!("{:?} {}", b("x"), b("9").unwrap_err()); }
"##,
        r##"Ok(2) Err(P("invalid digit found in string"))
Err(P("invalid digit found in string"))
Err(P("invalid digit found in string"))
Err(N) Err(P("invalid digit found in string"))
Err(P("invalid digit found in string"))
Err(ParseIntError { kind: InvalidDigit }) big
"##,
    );
}

#[test]
fn calls_pick_the_impl_that_fits_their_types() {
    same_as_rustc(
        r##"
#[derive(Debug, Clone, PartialEq)]
enum Value { Int(i64), Small(i32), Byte(u8), Real(f64), Str(String), List(Vec<Value>) }
impl From<i64> for Value { fn from(x: i64) -> Self { Value::Int(x) } }
impl From<i32> for Value { fn from(x: i32) -> Self { Value::Small(x) } }
impl From<u8> for Value { fn from(x: u8) -> Self { Value::Byte(x) } }
impl From<f64> for Value { fn from(x: f64) -> Self { Value::Real(x) } }
impl From<&str> for Value { fn from(x: &str) -> Self { Value::Str(x.to_string()) } }
impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(x: Vec<T>) -> Self { Value::List(x.into_iter().map(Into::into).collect()) }
}
struct Seven;
trait Conv<T> { fn conv(&self) -> T; }
impl Conv<i32> for Seven { fn conv(&self) -> i32 { 7 } }
impl Conv<String> for Seven { fn conv(&self) -> String { "seven".into() } }
trait Put<T> { fn put(&mut self, t: T); }
#[derive(Default, Debug)]
struct Sink(Vec<String>);
impl Put<i32> for Sink { fn put(&mut self, t: i32) { self.0.push(format!("int {t}")); } }
impl Put<&str> for Sink { fn put(&mut self, t: &str) { self.0.push(format!("str {t}")); } }
trait Pilot { fn fly(&self) -> &'static str; fn name() -> String; }
trait Wizard { fn fly(&self) -> &'static str; fn name() -> String { "wizard".into() } }
struct Human;
impl Pilot for Human { fn fly(&self) -> &'static str { "captain" } fn name() -> String { "pilot".into() } }
impl Wizard for Human { fn fly(&self) -> &'static str { "up" } }
impl Human { fn fly(&self) -> &'static str { "wave" } fn name() -> String { "human".into() } }
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
struct P(i64, i64);
impl PartialEq<i64> for P { fn eq(&self, o: &i64) -> bool { self.0 == *o } }
impl PartialEq<P> for i64 { fn eq(&self, o: &P) -> bool { o.1 == *self } }
impl PartialOrd<i64> for P { fn partial_cmp(&self, o: &i64) -> Option<std::cmp::Ordering> { self.0.partial_cmp(o) } }
struct Bag { v: Vec<i32>, names: Vec<String> }
impl IntoIterator for Bag { type Item = i32; type IntoIter = std::vec::IntoIter<i32>; fn into_iter(self) -> Self::IntoIter { self.v.into_iter() } }
impl<'a> IntoIterator for &'a Bag { type Item = &'a String; type IntoIter = std::slice::Iter<'a, String>; fn into_iter(self) -> Self::IntoIter { self.names.iter() } }
fn take(v: impl Into<Value>) -> Value { v.into() }
fn main() {
    println!("{:?} {:?} {:?} {:?}", Value::from(1), Value::from("a"), Value::from(2.0), Value::from(5i64));
    let v: Value = vec![1u8, 2].into();
    println!("{v:?} {:?} {:?}", take(3u8), take(vec!["x"]));
    let (a, b): (i32, String) = (Seven.conv(), Seven.conv());
    println!("{a} {b}");
    let mut s = Sink::default();
    s.put(1);
    s.put("x");
    println!("{s:?}");
    println!("{} {} {}", Human.fly(), Pilot::fly(&Human), <Human as Wizard>::fly(&Human));
    println!("{} {} {}", Human::name(), <Human as Pilot>::name(), <Human as Wizard>::name());
    let p = P(1, 2);
    println!("{} {} {} {} {}", p == 1, p == 2, 2 == p, p == P(1, 2), p != P(1, 3));
    println!("{} {} {}", p < 2, p < 1, p < P(1, 3));
    assert_eq!(p, 1);
    println!("{}", vec![P(1, 2)] == vec![P(1, 2)]);
    let b = Bag { v: vec![1, 2], names: vec!["x".into()] };
    for n in &b { print!("{} ", n.len() + 1); }
    println!("{}", b.into_iter().sum::<i32>());
}
"##,
        r##"Small(1) Str("a") Real(2.0) Int(5)
List([Byte(1), Byte(2)]) Byte(3) List([Str("x")])
7 seven
Sink(["int 1", "str x"])
wave captain up
human pilot wizard
true false true true true
true false true
true
2 3
"##,
    );
}

#[test]
fn types_of_the_program_dereference() {
    same_as_rustc(
        r##"
use std::cell::Cell;
use std::ops::{Deref, DerefMut};
struct G<T> { v: T, reads: Cell<u32>, writes: u32 }
impl<T> G<T> {
    fn new(v: T) -> Self { G { v, reads: Cell::default(), writes: 0 } }
    fn stat(&self) -> String { format!("r{} w{}", self.reads.get(), self.writes) }
}
impl<T> Deref for G<T> { type Target = T; fn deref(&self) -> &T { self.reads.set(self.reads.get() + 1); &self.v } }
impl<T> DerefMut for G<T> { fn deref_mut(&mut self) -> &mut T { self.writes += 1; &mut self.v } }
#[derive(Debug)]
struct P { x: f64, name: String }
impl P { fn bump(&mut self, n: f64) -> f64 { self.x += n; self.x } }
fn inc(n: &mut i32) { *n += 1; }
fn main() {
    let mut a = G::new(5);
    *a += 2;
    inc(&mut a);
    println!("{} {}", *a, a.stat());
    let mut p = G::new(P { x: 1.0, name: "n".into() });
    p.x = 7.0;
    p.name.push('!');
    println!("{} {} {}", p.bump(3.0), p.x / 4.0, p.stat());
    *p = P { x: 0.0, name: String::new() };
    println!("{:?} {}", *p, p.stat());
    let mut v = G::new(vec![3, 1, 2]);
    v.push(0);
    v.sort();
    v[1] = 50;
    println!("{:?} {} {:?} {}", *v, v.len(), v.first(), v.stat());
    let mut o = G::new(Some(4));
    println!("{:?} {:?} {}", o.take(), *o, o.stat());
}
"##,
        r##"8 r1 w2
10 2.5 r1 w3
P { x: 0.0, name: "" } r2 w4
[0, 50, 2, 3] 4 Some(0) r3 w3
Some(4) None r1 w1
"##,
    );
}

#[test]
fn map_keys_use_their_own_hash_and_eq() {
    same_as_rustc(
        r##"
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
#[derive(Clone, Debug)]
struct Ci(String);
impl PartialEq for Ci { fn eq(&self, o: &Ci) -> bool { self.0.eq_ignore_ascii_case(&o.0) } }
impl Eq for Ci {}
impl Hash for Ci { fn hash<H: Hasher>(&self, h: &mut H) { self.0.to_ascii_lowercase().hash(h) } }
#[derive(Clone, Debug, PartialEq, Eq)]
struct Id { id: u32, name: &'static str }
#[derive(Clone, Debug, Eq)]
struct Row { id: u32, name: &'static str }
impl PartialEq for Row { fn eq(&self, o: &Row) -> bool { self.id == o.id && self.name == o.name } }
impl Hash for Row { fn hash<H: Hasher>(&self, h: &mut H) { h.write_u32(self.id); } }
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Pair { k: Ci, n: u8 }
fn ci(s: &str) -> Ci { Ci(s.to_string()) }
fn main() {
    let mut m: HashMap<Ci, i32> = HashMap::new();
    for w in "The the THE a A".split(' ') { *m.entry(ci(w)).or_insert(0) += 1; }
    println!("{} {}", m.len(), m[&ci("tHe")]);
    println!("{:?}", m.insert(ci("THE"), 9));
    println!("{:?} {:?}", m.remove(&ci("the")), m.keys().next());
    let mut rows = HashSet::new();
    let row = |id, name| Row { id, name };
    println!("{} {} {}", rows.insert(row(1, "a")), rows.insert(row(1, "b")), rows.insert(row(1, "a")));
    println!("{} {} {}", rows.remove(&row(1, "a")), rows.contains(&row(1, "b")), rows.contains(&row(1, "a")));
    let (a, b) = (HashSet::from([row(1, "x"), row(1, "y")]), HashSet::from([row(1, "y"), row(1, "x")]));
    println!("{} {}", a == b, a.is_subset(&b));
    let mut pairs = HashSet::new();
    println!("{} {}", pairs.insert(Pair { k: ci("x"), n: 1 }), pairs.insert(Pair { k: ci("X"), n: 1 }));
    println!("{}", Id { id: 1, name: "q" } == Id { id: 1, name: "q" });
}
"##,
        r##"2 3
Some(3)
Some(9) Some(Ci("a"))
true true false
true true false
true true
true false
true
"##,
    );
}

#[test]
fn defaults_casts_and_collected_pairs() {
    same_as_rustc(
        r##"
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;
#[derive(Default, Debug)]
struct Conf { wait: Duration, n: u8 }
trait T { fn id(&self) -> u8; }
struct A;
impl T for A { fn id(&self) -> u8 { 3 } }
macro_rules! text { ($($t:tt)*) => { stringify!($($t)*) }; }
fn main() {
    let c: Rc<RefCell<Vec<i32>>> = Rc::default();
    c.borrow_mut().push(1);
    let d = RefCell::<Vec<u8>>::default();
    println!("{:?} {:?} {:?}", c, d.borrow().len(), Conf::default());
    println!("{:?} {:?} {:?}", Box::new(0.0), Rc::new(1.0f64), RefCell::new(2.0).borrow());
    let f = Box::new(|x: i32| x + 1) as Box<dyn Fn(i32) -> i32>;
    let t = Rc::new(A) as Rc<dyn T>;
    println!("{} {}", f(1), t.id());
    let (a, b): (BTreeSet<i32>, String) = [(2, 'a'), (1, 'b')].into_iter().unzip();
    println!("{a:?} {b}");
    let (e, o): (BTreeSet<i32>, BTreeSet<i32>) = (1..5).chain(1..3).partition(|x| x % 2 == 0);
    println!("{e:?} {o:?}");
    println!("{:?}", ["1", "x", "3"].iter().flat_map(|s| s.parse::<u8>()).collect::<Vec<_>>());
    let v: Vec<f32> = "1.5 a 2".split(' ').flat_map(|s| s.parse()).collect();
    let w: Vec<f64> = vec![1i32, 2].into_iter().map(From::from).collect();
    println!("{v:?} {w:?}");
    println!("{} | {}", stringify!(a + b * (c)), text!(vec![1u8; 2]));
}
"##,
        r##"RefCell { value: [1] } 0 Conf { wait: 0ns, n: 0 }
0.0 1.0 2.0
2 3
{1, 2} ab
{2, 4} {1, 3}
[1, 3]
[1.5, 2.0] [1.0, 2.0]
a + b * (c) | vec![1u8; 2]
"##,
    );
}

#[test]
fn closures_and_structs_share_a_trait() {
    same_as_rustc(
        r##"
trait Plugin { fn run(&self, x: i64) -> i64; }
struct AddN(i64);
impl Plugin for AddN { fn run(&self, x: i64) -> i64 { x + self.0 } }
impl<F: Fn(i64) -> i64> Plugin for F { fn run(&self, x: i64) -> i64 { self(x) } }
fn twice(x: i64) -> i64 { x * 2 }
fn main() {
    println!("{}", AddN(1).run(1));
    let f = |x: i64| x * 3;
    println!("{}", f.run(2));
    let v: Vec<Box<dyn Plugin>> = vec![Box::new(AddN(5)), Box::new(|x: i64| x * 10), Box::new(twice)];
    println!("{:?}", v.iter().map(|p| p.run(1)).collect::<Vec<_>>());
    println!("{}", v.iter().fold(1, |a, p| p.run(a)));
}
"##,
        r##"2
6
[6, 10, 2]
120
"##,
    );
}

#[test]
fn recursive_calls_check_their_arguments() {
    same_as_rustc(
        r##"
// Overflow checks inside the arguments of a function that calls itself.
fn up(n: i32, d: i32) -> i32 { if d == 0 { return n; } up(n + 1_000_000_000, d - 1) }
fn wrap(n: i32, d: i32) -> i32 { if d == 0 { return n; } wrap(n.wrapping_add(1_000_000_000), d - 1) + 1 }
fn wide(n: i64, d: i32) -> i64 { if d == 0 { return n; } wide(n + 1_000_000_000, d - 1) + 1 }
fn times(n: i64, d: u32) -> i64 { if d == 0 { return n; } times(n * 70_000, d - 1) }
fn pair(a: u32, b: u32, d: u32) -> u32 { if d == 0 { return a ^ b; } pair(a.wrapping_mul(31).wrapping_add(b), b + 1_500_000_000 / d, d - 1) }
fn ack(m: i64, n: i64) -> i64 { if m == 0 { n + 1 } else if n == 0 { ack(m - 1, 1) } else { ack(m - 1, ack(m, n - 1)) } }
fn mc(n: i32) -> i32 { if n > 100 { n - 10 } else { mc(mc(n + 11)) } }
fn sat(n: i32, d: i32) -> i32 { if d == 0 { return n; } sat(n.saturating_add(1_500_000_000), d - 1) }
fn small(n: u8, d: u8) -> u8 { if d == 0 { return n; } small(n.wrapping_mul(3), d - 1) }
fn main() {
    let mut s = 0i64;
    for i in 0..5000 {
        s += up(i & 7, 2) as i64 + wrap(i & 7, 6) as i64 + wide((i & 7) as i64, 9) + times(i as i64 & 3, 3);
        s += pair(i as u32, 5, 4) as i64 + mc(i % 100) as i64 + sat(i & 7, 1) as i64 + small(i as u8, 5) as i64;
        if i % 100 == 0 { s += ack(2, 3 + i as i64 % 5); }
    }
    println!("{s}");
    println!("{} {} {}", wide(5, 40), wrap(5, 40), times(3, 3));
    println!("{} {} {}", sat(5, 9), small(7, 200), pair(1, 2, 7));
}
"##,
        r##"2572581179650498098
40000000045 1345294381 1029000000000000
2147483647 103 2021536501
"##,
    );
}

#[test]
fn unsupported_programs_are_compile_errors() {
    for (src, want) in [
        (
            "fn f<const N: usize>() -> usize { N * 2 } fn main() { println!(\"{}\", f::<3>()); }",
            "cannot find the value `N`",
        ),
        (
            "thread_local! { static X: u8 = 1; } fn main() {}",
            "unsupported macro `thread_local!`",
        ),
        (
            "macro_rules! one { ($a:ident) => { 1 } } fn main() { println!(\"{}\", one!(2 + 2)); }",
            "one!",
        ),
    ] {
        let e = compile_error(src);
        assert!(e.contains(want), "{e}");
    }
}
