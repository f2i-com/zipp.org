use std::time::Instant;

fn grid(width: i32) -> i32 {
    let mut total = 0;
    for y in 0..width {
        let cy = y as f64 * 2.0 / width as f64 - 1.0;
        for x in 0..width {
            let cx = x as f64 * 3.0 / width as f64 - 2.0;
            let mut re = 0.0;
            let mut im = 0.0;
            let mut steps = 0;
            while re * re + im * im <= 4.0 && steps < 48 {
                let next = re * re - im * im + cx;
                im = 2.0 * re * im + cy;
                re = next;
                steps += 1;
            }
            total += steps;
        }
    }
    total
}

fn main() {
    let n = std::env::args().nth(1).unwrap().parse::<i32>().unwrap();
    let start = Instant::now();
    let result = grid(n);
    let elapsed = start.elapsed().as_nanos();
    println!("{}", result);
    eprintln!("@bench-ns {}", elapsed);
}
