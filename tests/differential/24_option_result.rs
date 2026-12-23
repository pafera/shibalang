fn div(a: i32, b: i32) -> Result<i32, String> {
    if b == 0 {
        Err("div0".to_string())
    } else {
        Ok(a / b)
    }
}
fn main() {
    println!("{:?}", div(6, 3).map(|x| x * 2));
    println!("{:?}", div(6, 0).map_err(|e| e.len()));
    println!("{:?}", div(6, 0).unwrap_or(-1));
    println!("{:?}", div(6, 0).unwrap_or_else(|e| e.len() as i32));
    println!("{:?}", div(8, 2).and_then(|x| div(x, 2)));
    println!("{:?}", div(8, 2).ok());
    println!("{:?}", div(8, 0).err());
    println!("{}", div(8, 0).is_err());
    let o = Some(3);
    let none: Option<i32> = None;
    println!("{:?}", o.clone().map(|x| x + 1));
    println!("{:?}", o.clone().and_then(|x| if x > 5 { Some(x) } else { None }));
    println!("{:?}", o.clone().or(Some(9)));
    println!("{:?}", none.clone().or(Some(9)));
    println!("{:?}", o.clone().unwrap_or_default());
    println!("{:?}", none.clone().unwrap_or_default());
    println!("{:?}", o.clone().ok_or("none"));
    println!("{:?}", none.clone().ok_or("none"));
    println!("{:?}", o.clone().zip(Some('a')));
    println!("{:?}", o.clone().xor(None));
    println!("{:?}", Some(4).filter(|x| x % 2 == 1));
    println!("{:?}", Some("5").map(|s| s.parse::<i32>()));
    println!("{:?}", o.clone().is_some_and(|x| x == 3));
    println!("{:?}", o.clone().map_or(0, |x| x * 10));
    let mut m = Some(1);
    if let Some(x) = m.as_mut() {
        *x += 10;
    }
    println!("{:?}", m);
    println!("{:?}", m.take());
    println!("{:?}", m);
}
