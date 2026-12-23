use std::fmt;
#[derive(Debug)]
enum E {
    Bad(i32),
}
impl fmt::Display for E {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            E::Bad(n) => write!(f, "bad {}", n),
        }
    }
}
impl std::error::Error for E {}
struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
fn step(n: i32) -> Result<i32, E> {
    if n > 2 {
        Err(E::Bad(n))
    } else {
        Ok(n + 1)
    }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _d = D("main");
    let mut n = 0;
    loop {
        n = step(n)?;
        println!("n {}", n);
    }
}
