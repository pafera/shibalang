// Const parameters of any integer type, `bool` and `char`.
struct B<const N: u8>;

impl<const N: u8> B<N> {
    fn get(&self) -> u8 {
        N
    }
    fn double() -> u16 {
        N as u16 * 2
    }
}

struct Offset<const D: i32> {
    base: i32,
}

impl<const D: i32> Offset<D> {
    fn apply(&self) -> i32 {
        self.base + D
    }
}

fn flag<const ON: bool>() -> &'static str {
    if ON {
        "on"
    } else {
        "off"
    }
}

fn mark<const C: char>(text: &str) -> String {
    format!("{}{}{}", C, text, C)
}

fn wide<const W: u64>() -> u64 {
    W / 2
}

fn main() {
    let b: B<7> = B;
    println!("{} {}", b.get(), B::<200>::double());
    let x: B<255> = B;
    println!("{}", x.get());
    let o: Offset<-3> = Offset { base: 10 };
    println!("{}", o.apply());
    let p: Offset<5> = Offset { base: 1 };
    println!("{}", p.apply());
    println!("{} {}", flag::<true>(), flag::<false>());
    println!("{}", mark::<'*'>("hi"));
    println!("{}", wide::<10000000000>());
}
