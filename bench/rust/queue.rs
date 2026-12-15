use std::time::Instant;

use std::collections::VecDeque;

fn rolling_sum(n: i32) -> i32 {
    let mut samples = VecDeque::new();
    let mut total = 0;
    let mut checksum = 0;
    for i in 0..n {
        let sample = (i * 31) % 101;
        samples.push_back(sample);
        total += sample;
        if samples.len() > 64 {
            total -= samples.pop_front().unwrap();
        }
        checksum += total;
    }
    checksum
}

fn main() {
    let n = std::env::args().nth(1).unwrap().parse::<i32>().unwrap();
    let start = Instant::now();
    let result = rolling_sum(n);
    let elapsed = start.elapsed().as_nanos();
    println!("{}", result);
    eprintln!("@bench-ns {}", elapsed);
}
