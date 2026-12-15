use std::time::Instant;

fn fib(n: i32) -> i32 {
    if n < 2 {
        n
    } else {
        fib(n - 1) + fib(n - 2)
    }
}

fn main() {
    let n = std::env::args().nth(1).unwrap().parse::<i32>().unwrap();
    let start = Instant::now();
    let result = fib(n);
    let elapsed = start.elapsed().as_nanos();
    println!("{}", result);
    eprintln!("@bench-ns {}", elapsed);
}
