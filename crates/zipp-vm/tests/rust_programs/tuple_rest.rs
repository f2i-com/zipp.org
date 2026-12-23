fn last<T: Clone>(v: &[(i32, String, T)]) -> Vec<T> { v.iter().map(|(.., t)| t.clone()).collect() }
struct Four(i32, i32, i32, String);
fn main() {
    let v = vec![(1, "a".to_string(), 2.5), (2, "b".to_string(), 3.5)];
    println!("{:?}", last(&v));
    for (i, .., f) in &v { println!("{i} {f}"); }
    let mut t = (1, 2, 3, 4);
    { let (a, .., d) = &mut t; *a += 10; *d *= 2; }
    println!("{t:?}");
    let Four(x, .., s) = Four(1, 2, 3, "z".into()); println!("{x} {s}");
    if let Some((.., b, c)) = v.first() { println!("{b} {c}"); }
    let (.., last) = t; println!("{last}");
}
