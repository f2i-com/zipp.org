use std::time::Instant;

fn count_primes(n: usize) -> usize {
    let mut prime = vec![true; n];
    let mut count = 0;
    for i in 2..n {
        if prime[i] {
            count += 1;
            let mut j = i * i;
            while j < n {
                prime[j] = false;
                j += i;
            }
        }
    }
    count
}

fn main() {
    let n = std::env::args().nth(1).unwrap().parse::<usize>().unwrap();
    let start = Instant::now();
    let result = count_primes(n);
    let elapsed = start.elapsed().as_nanos();
    println!("{}", result);
    eprintln!("@bench-ns {}", elapsed);
}
