fn main() {
    let n: usize = std::env::args().nth(1).unwrap().parse().unwrap();
    let mut composite = vec![false; n + 1];
    let mut primes = Vec::new();
    for i in 2..=n {
        if composite[i] {
            continue;
        }
        primes.push(i);
        let mut j = i * i;
        while j <= n {
            composite[j] = true;
            j += i;
        }
    }
    for row in primes.chunks(10) {
        let words: Vec<String> = row.iter().map(|p| p.to_string()).collect();
        println!("{}", words.join(" "));
    }
    println!("count {}", primes.len());
}
