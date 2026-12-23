// Edition 2021 precise captures: a closure takes the places it uses, not
// whole variables.
struct Noisy(&'static str);
impl Drop for Noisy {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

struct Inner {
    label: String,
    count: i32,
}

struct Outer {
    inner: Inner,
    tag: Noisy,
    name: String,
}

struct Pair {
    left: Noisy,
    right: Noisy,
}

fn main() {
    // A nested field by value: only `o.inner.label` moves in.
    let o = Outer {
        inner: Inner { label: String::from("lbl"), count: 3 },
        tag: Noisy("outer tag"),
        name: String::from("outer"),
    };
    let take = move || o.inner.label.len();
    println!("label len {}", take());
    println!("count {} name {} tag {}", o.inner.count, o.name, o.tag.0);

    // A `String` field moved out, then a sibling used.
    let mut s = Outer {
        inner: Inner { label: String::from("x"), count: 1 },
        tag: Noisy("s tag"),
        name: String::from("sname"),
    };
    let consume = move || {
        let n = s.name;
        n
    };
    s.inner.count += 10;
    println!("sibling {} {}", s.inner.count, s.tag.0);
    println!("moved {}", consume());

    // A non-`move` closure borrowing one field while another is mutated.
    let mut c = Inner { label: String::from("c"), count: 0 };
    let read = || c.label.len();
    c.count += 5;
    println!("read {} count {}", read(), c.count);
    let mut bump = || c.count += 1;
    bump();
    bump();
    println!("label {} count {}", c.label, c.count);

    // Drop order: the closure holds `p.right` only; `p.left` drops with `p`.
    let p = Pair { left: Noisy("left"), right: Noisy("right") };
    let hold = move || {
        let right = &p.right;
        println!("holding {}", right.0);
    };
    hold();
    drop(hold);
    println!("after hold");

    // Two fields of one root in one closure drop in field order.
    let q = Pair { left: Noisy("q left"), right: Noisy("q right") };
    let both = move || {
        let (right, left) = (&q.right, &q.left);
        println!("{} {}", right.0, left.0);
    };
    both();
    drop(both);
    println!("after both");

    // A field through a reference, and through a `Box`.
    let r = &c;
    let via_ref = || r.count * 2;
    let b = Box::new(Inner { label: String::from("boxed"), count: 7 });
    let via_box = || b.count + b.label.len() as i32;
    println!("ref {} box {}", via_ref(), via_box());
    println!("end");
}
