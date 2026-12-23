// `<<u8 as Tr>::X>` in type position; `x as u64 << 32` is a shift.
trait Tr {
    type X;
    fn make(self) -> Self::X;
}

impl Tr for u8 {
    type X = i32;
    fn make(self) -> i32 {
        self as i32 * 2
    }
}

fn g(n: u8) -> Option<<u8 as Tr>::X> {
    Some(n.make())
}

fn main() {
    let v: Vec<<u8 as Tr>::X> = vec![g(3).unwrap(), <u8 as Tr>::make(4)];
    println!("{:?} {:?}", g(5), v);
    let x: u32 = 1;
    let s = 4;
    println!("{} {}", (x as u64) << 32, (x as u64) << s);
}
