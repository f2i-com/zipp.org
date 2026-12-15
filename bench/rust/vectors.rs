use std::time::Instant;

fn gather(n: usize) -> i32 {
    let mut values = Vec::with_capacity(n);
    let mut state = 13;
    for _ in 0..n {
        state = (state * 61 + 7) % 10_007;
        values.push(state);
    }
    let mut sum = 0;
    for i in 0..n {
        sum += values[(i * 37) % n];
    }
    sum
}

fn main() {
    let n = std::env::args().nth(1).unwrap().parse::<usize>().unwrap();
    let start = Instant::now();
    let result = gather(n);
    let elapsed = start.elapsed().as_nanos();
    println!("{}", result);
    eprintln!("@bench-ns {}", elapsed);
}
