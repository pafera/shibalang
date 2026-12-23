// A struct literal's turbofish applies (`B::<7> { .. }`, `S::<u8> { .. }`,
// `E::<u8>::V { .. }`, `E::V::<i8> { .. }`), as does a unit variant's (`None::<u8>`).
struct B<const N: usize> { v: u32 }
impl<const N: usize> B<N> { fn n(&self) -> usize { N } }
struct S<T> { x: T }
enum E<T> { V { x: T } }
fn main() {
    let b = B::<7> { v: 1 };
    println!("{} {}", b.n(), b.v);
    let s = S::<u8> { x: 255 };
    let y = s.x.wrapping_add(1);
    println!("{}", y);
    let t = S::<i64> { x: 1 << 40 };
    println!("{}", t.x);
    let e = E::<u8>::V { x: 200 };
    match e { E::V { x } => println!("{}", x.wrapping_mul(2)) }
    let f = E::V::<i8> { x: 100 };
    match f { E::V { x } => println!("{}", x.wrapping_add(100)) }
    let n = None::<u8>;
    println!("{}", n.map_or(0, |v| v.wrapping_sub(1)));
}
