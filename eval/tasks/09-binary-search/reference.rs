use std::io::BufRead;

fn search(items: &[i64], query: i64, probes: &mut u32) -> Result<usize, usize> {
    let mut lo = 0;
    let mut hi = items.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        *probes += 1;
        if items[mid] == query {
            return Ok(mid);
        } else if items[mid] < query {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Err(lo)
}

fn main() {
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let first = lines.next().unwrap().unwrap();
    let items: Vec<i64> = first.split(' ').map(|w| w.parse().unwrap()).collect();
    let mut probes = 0;
    for line in lines {
        let query: i64 = line.unwrap().trim().parse().unwrap();
        match search(&items, query, &mut probes) {
            Ok(i) => println!("{query} found at {i}"),
            Err(i) => println!("{query} not found, insert at {i}"),
        }
    }
    println!("probes {probes}");
}
