// `Option<&{integer}>` compares with `Option<&{integer}>` though the
// literal's integer type is still open when the impl is chosen.
fn main() {
    println!("{}", [3, 4].iter().max() >= Some(&4));
    println!("{}", [3, 4].iter().min() < Some(&4));
    println!("{}", Some(&3) >= Some(&4));
    println!("{}", vec![3, 9].iter().max() > Some(&4));
    println!("{}", [3u8, 4].iter().next() <= Some(&3));
    println!("{}", [1, 2].iter().last() == Some(&2));
    let v = vec![10, 20];
    if v.iter().max() > Some(&15) {
        println!("big");
    }
    match [1, 5].iter().max() < Some(&5) {
        true => println!("less"),
        false => println!("not less"),
    }
}
