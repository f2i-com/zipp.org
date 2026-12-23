use std::collections::HashMap;
use std::fmt::Debug;
#[derive(Debug, Clone, PartialEq)]
enum Kind { A(A), B { b: B }, C }
#[derive(Debug, Clone, PartialEq)]
struct A { n: i32 }
#[derive(Debug, Clone, PartialEq)]
struct B;
impl A { fn new(n: i32) -> Self { A { n } } }
fn one() -> Vec<String> {
    #[derive(Debug)]
    enum Kind { A, B(B), C { x: A } }
    #[derive(Debug, Default)]
    struct B(u8, HashMap<String, i32>);
    #[derive(Debug)]
    pub(crate) struct A;
    impl B { fn make() -> Self { B(7, HashMap::new()) } }
    let mut out = vec![];
    for k in [Kind::A, Kind::B(B::make()), Kind::C { x: A }, Kind::B(B::default())] {
        out.push(match &k {
            Kind::A => "a".to_string(),
            Kind::B(B(n, m)) => format!("{n} {} {k:?}", m.len()),
            Kind::C { x } => format!("{x:?} {:?}", A),
        });
    }
    {
        #[derive(Debug)] struct B { deep: bool }
        out.push(format!("{:?}", B { deep: true }));
        let f = |b: B| b.deep;
        out.push(f(B { deep: false }).to_string());
    }
    out.push(format!("{:?}", B(1, HashMap::new())));
    out
}
struct Holder<T>(T);
impl<T: Debug> Holder<T> {
    fn show(&self) -> String {
        struct Wrap<'a, U>(&'a U);
        impl<'a, U: Debug> Debug for Wrap<'a, U> {
            fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { write!(f, "<{:?}>", self.0) }
        }
        format!("{:?}", Wrap(&self.0))
    }
    fn twice(&self) -> String {
        #[derive(Debug)]
        struct Wrap { v: Vec<i32> }
        format!("{:?} {}", Wrap { v: vec![1] }, self.show())
    }
}
fn generic<V: Debug>(v: V) -> String { struct K; impl K { const N: usize = 3; } format!("{v:?}{}", K::N) }
fn shadow() -> String {
    struct V;
    impl V { fn id<V: Debug>(&self, v: V) -> String { format!("[{v:?}]") } }
    trait Area { fn area(&self) -> f64; }
    impl Area for V { fn area(&self) -> f64 { 2.5 } }
    let b: Box<dyn Area> = Box::new(V);
    V.id(3) + &b.area().to_string()
}
fn other() -> String {
    trait Area { fn area(&self) -> i32; }
    struct V { w: i32 }
    impl Area for V { fn area(&self) -> i32 { self.w } }
    fn of(a: &impl Area) -> i32 { a.area() }
    of(&V { w: 9 }).to_string()
}
fn main() {
    println!("{:#?}", one());
    println!("{:?} {:?} {:?}", Kind::A(A::new(1)), Kind::B { b: B }, Kind::C);
    println!("{} {}", Holder(5).twice(), generic("g"));
    println!("{} {}", shadow(), other());
}
