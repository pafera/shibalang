fn main() {
    println!("before");
    let v = vec![1, 2, 3];
    // a panic: both exit with 101
    let i = v.len() + 2;
    println!("{}", v[i]);
    println!("unreachable");
}
