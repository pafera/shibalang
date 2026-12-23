// `stat` is the call a file finder spends its time in, and the runtime
// benchmarks were all arithmetic. Same work in all three languages.
use std::fs;

fn main() {
    let mut total: u64 = 0;
    for _ in 0..200_000 {
        if let Ok(metadata) = fs::metadata("/") {
            total += metadata.len();
        }
    }
    println!("{total}");
}
