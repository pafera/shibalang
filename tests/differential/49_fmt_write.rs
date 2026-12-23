// `fmt::Write` and `write!` onto a `String`, a generic writer and a
// `Formatter`.
use std::fmt;
use std::fmt::Write;

struct Point {
    x: i32,
    y: i32,
}

impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "({}, {})", self.x, self.y)
    }
}

fn render(out: &mut String, n: i32) -> fmt::Result {
    write!(out, "n={}", n)?;
    writeln!(out)?;
    Ok(())
}

fn emit<W: Write>(w: &mut W, items: &[i32]) -> fmt::Result {
    for item in items {
        write!(w, "[{}]", item)?;
    }
    w.write_char('.')
}

struct Upper {
    text: String,
}

impl Write for Upper {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.text.push_str(&s.to_uppercase());
        Ok(())
    }
}

fn main() {
    let mut s = String::new();
    write!(s, "{}-{}", 1, 2).unwrap();
    writeln!(s, " end").unwrap();
    write!(&mut s, "x").unwrap();
    render(&mut s, 5).unwrap();
    s.write_str("tail").unwrap();
    s.write_char('!').unwrap();
    writeln!(s, "{}", Point { x: 3, y: -4 }).unwrap();
    emit(&mut s, &[7, 8]).unwrap();
    print!("{}", s);
    println!("|");
    let mut u = Upper { text: String::new() };
    write!(u, "hi {}", "there").unwrap();
    emit(&mut u, &[1]).unwrap();
    println!("{}", u.text);
    let r: fmt::Result = Err(fmt::Error);
    println!("{:?} {}", r, r.is_err());
}
