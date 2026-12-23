// A `&mut` argument holds only borrows its signature relates to it.
struct S {
    text: String,
}

impl S {
    fn put(&self, out: &mut Vec<String>) {
        out.push(self.text.clone());
    }

    fn name(&self, out: &mut Vec<&str>) {
        out.push("lit");
    }
}

struct View<'a> {
    r: &'a str,
}

impl<'a> View<'a> {
    fn keep(&self, out: &mut Vec<&'a str>) {
        out.push(self.r);
    }
}

fn keep_named<'a>(s: &'a S, out: &mut Vec<&'a str>) {
    out.push(&s.text);
}

fn keep_both<'a>(a: &'a str, b: &'a str, out: &mut Vec<&'a str>) {
    out.push(a);
    out.push(b);
}

fn main() {
    let a = "abc".to_string();
    let b = "def".to_string();
    let mut refs: Vec<&str> = Vec::new();
    keep_both(&a, &b, &mut refs);
    let s = S { text: "owned".to_string() };
    let mut names: Vec<&str> = Vec::new();
    s.name(&mut names);
    let mut owned: Vec<String> = Vec::new();
    s.put(&mut owned);
    keep_named(&s, &mut refs);
    drop(names);
    println!("{} {} {}", refs[0], refs[1], refs[2]);
    drop(refs);
    drop(s);
    let text = "jkl".to_string();
    let v = View { r: text.as_str() };
    let mut kept: Vec<&str> = Vec::new();
    v.keep(&mut kept);
    println!("{} {}", owned[0], kept[0]);
}
