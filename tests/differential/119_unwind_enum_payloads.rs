// A panic drops an enum payload only when the pattern that
// binds it matched; a payload never initialised is never dropped.
use std::thread;

struct D(String);

impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

enum E {
    One(D),
    Two(D, D),
    Neither,
}

fn boom() {
    panic!("boom");
}

fn optional(x: Option<D>) {
    if let Some(p) = x {
        println!("got {}", p.0);
        boom();
    }
    boom();
}

fn matched(e: E, n: u32) {
    match e {
        E::One(d) => {
            println!("one {}", d.0);
            if n > 0 {
                boom();
            }
        }
        E::Two(a, b) => {
            println!("two {} {}", a.0, b.0);
            drop(a);
            boom();
            drop(b);
        }
        E::Neither => boom(),
    }
}

fn run(f: fn()) {
    println!("err {}", thread::spawn(f).join().is_err());
}

fn main() {
    run(|| optional(None));
    run(|| optional(Some(D("taken".to_string()))));
    run(|| matched(E::One(D("one".to_string())), 1));
    run(|| matched(E::Two(D("a".to_string()), D("b".to_string())), 1));
    run(|| matched(E::Neither, 1));
    run(|| {
        let v = vec![Some(D("x".to_string())), None, Some(D("y".to_string()))];
        for item in v {
            if let Some(d) = item {
                if d.0 == "y" {
                    boom();
                }
            }
        }
    });
}
