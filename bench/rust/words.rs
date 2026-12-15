use std::time::Instant;

use std::collections::HashMap;

fn word_count(n: usize) -> usize {
    let text = "red green blue green gold blue red green gold blue red ".repeat(n);
    let mut counts = HashMap::new();
    for word in text.split_whitespace() {
        *counts.entry(word).or_insert(0) += 1;
    }
    counts["red"] + counts["blue"] * 2 + counts["green"] * 3 + counts["gold"] * 4
}

fn main() {
    let n = std::env::args().nth(1).unwrap().parse::<usize>().unwrap();
    let start = Instant::now();
    let result = word_count(n);
    let elapsed = start.elapsed().as_nanos();
    println!("{}", result);
    eprintln!("@bench-ns {}", elapsed);
}
