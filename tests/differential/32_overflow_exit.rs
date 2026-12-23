fn main() {
    println!("before");
    let v = vec![1, 2, 3];
    // a panic: rustc exits 101, shiba aborts (SPEC §403); both must stop here
    let i = v.len() + 2;
    println!("{}", v[i]);
    println!("unreachable");
}
