use std::time::Instant;

fn mix(n: i32) -> i32 {
    let mut state = 123;
    for _ in 0..n {
        state = (state * 17 + 7) % 10_000_019;
    }
    state
}

fn main() {
    let n = std::env::args().nth(1).unwrap().parse::<i32>().unwrap();
    let start = Instant::now();
    let result = mix(n);
    let elapsed = start.elapsed().as_nanos();
    println!("{}", result);
    eprintln!("@bench-ns {}", elapsed);
}
