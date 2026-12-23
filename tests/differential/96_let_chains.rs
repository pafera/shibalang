// edition: 2024
struct Noisy {
    name: String,
}

impl Drop for Noisy {
    fn drop(&mut self) {
        println!("drop {}", self.name);
    }
}

fn make(name: &str, value: Option<i32>) -> (Noisy, Option<i32>) {
    (Noisy { name: name.to_string() }, value)
}

fn three(a: Option<i32>, b: Option<i32>) -> i32 {
    if let Some(x) = a && x > 0 && let Some(y) = b && let Some(z) = Some(x + y) {
        x + y + z
    } else {
        0
    }
}

fn else_if(a: Option<i32>, b: Option<i32>) {
    if let Some(q) = a && let Some(r) = b && q > r {
        println!("q {}", q);
    } else if let Some(r) = b && r < a.unwrap_or(0) + 2 && let Some(_) = a {
        println!("r {}", r);
    } else {
        println!("none");
    }
}

fn main() {
    println!("{} {}", three(Some(1), Some(2)), three(Some(-1), Some(2)));
    else_if(Some(7), Some(1));
    else_if(Some(0), Some(1));
    else_if(None, Some(5));
    let words = vec!["a1", "b", "c3", "d4"];
    let mut it = words.iter();
    while let Some(w) = it.next() && let Some(d) = w.chars().nth(1) && d.is_ascii_digit() {
        println!("word {} {}", w, d);
    }
    let mut count = 0;
    'outer: while let Some(i) = Some(count) && let (k, Some(j)) = make("w", Some(i * 2)) {
        count += 1;
        if i == 1 {
            continue 'outer;
        }
        if j > 4 {
            break;
        }
        println!("loop {} {} {}", i, j, k.name);
    }
    println!("count {}", count);
    let flag = true;
    if flag && let (_, Some(n)) = make("a", Some(4)) && n > 10 {
        println!("big {}", n);
    } else {
        println!("else a");
    }
    if let (_, Some(n)) = make("b", Some(4)) && let Some(m) = Some(n) && m == 4 {
        println!("body b {}", m);
    } else {
        println!("else b");
    }
    if let (_, Some(n)) = make("c", Some(4)) && let Some(m) = Some(n) && m == 5 {
        println!("body c {}", m);
    } else {
        println!("else c");
    }
}
