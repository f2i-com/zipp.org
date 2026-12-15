use std::time::Instant;

use std::collections::HashMap;

fn histogram(n: i32) -> i32 {
    let mut counts = HashMap::new();
    for i in 0..n {
        let key = (i * 37 + 11) % 997;
        *counts.entry(key).or_insert(0) += 1;
    }
    let mut checksum = 0;
    for i in 0..997 {
        checksum += counts[&i] * (i + 1);
    }
    checksum
}

fn main() {
    let n = std::env::args().nth(1).unwrap().parse::<i32>().unwrap();
    let start = Instant::now();
    let result = histogram(n);
    let elapsed = start.elapsed().as_nanos();
    println!("{}", result);
    eprintln!("@bench-ns {}", elapsed);
}
