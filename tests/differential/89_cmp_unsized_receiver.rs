// `cmp`/`partial_cmp`/`eq` on `&str`/`&String`/`&[u8]` receivers pick
// the referent's impl (`str::cmp`), and `Path`/`PathBuf::ends_with`.
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

fn main() {
    let x = ("a", 1);
    let y = ("b", 2);
    let c: Ordering = x.0.cmp(y.0);
    println!("{:?} {:?} {:?}", c, x.0.cmp(&y.0), x.0.partial_cmp(y.0));
    let a: &str = "q";
    let b: &str = "r";
    println!("{:?} {:?} {:?} {}", a.cmp(b), a.cmp(&b), a.partial_cmp(b), a.eq(b));
    let s = String::from("a");
    let t = String::from("b");
    let (rs, rt) = (&s, &t);
    println!("{:?} {:?} {}", rs.cmp(rt), rs.partial_cmp(rt), rs.eq(rt));
    let u: &[u8] = b"ab";
    let v: &[u8] = b"ac";
    println!("{:?} {:?} {} {:?}", u.cmp(v), u.partial_cmp(v), u.eq(v), u.cmp(&v));
    let mut words = vec![("pear", 2), ("apple", 1), ("fig", 3)];
    words.sort_by(|p, q| p.0.cmp(q.0));
    println!("{:?}", words);
    let p = PathBuf::from("/etc/resolv.conf");
    println!(
        "{} {} {} {} {}",
        p.ends_with("resolv.conf"),
        p.ends_with("etc/resolv.conf"),
        p.ends_with("/etc/resolv.conf"),
        p.ends_with("conf"),
        p.ends_with("/resolv.conf")
    );
    let q = Path::new("a/./b//c/");
    let name = String::from("c");
    println!(
        "{} {} {} {} {}",
        q.ends_with("b/c"),
        q.ends_with(&name),
        q.ends_with("./b/c"),
        q.ends_with(""),
        q.ends_with(Path::new("a/b/c"))
    );
}
