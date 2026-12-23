fn main() {
    let x = 2.0f64;
    println!("{:?}", x.sqrt());
    println!("{:?}", x.powi(10));
    println!("{:?}", x.powf(0.5));
    println!("{:?}", (-x).abs());
    println!("{:?}", 2.7f64.floor());
    println!("{:?}", 2.2f64.ceil());
    println!("{:?}", 2.5f64.round());
    println!("{:?}", -2.5f64.round());
    println!("{:?}", 2.7f64.trunc());
    println!("{:?}", 5.0f64.min(3.0));
    println!("{:?}", 5.0f64.max(f64::NAN));
    println!("{:?}", 1.0f64 / 0.0);
    println!("{:?}", -1.0f64 / 0.0);
    println!("{:?}", (0.0f64 / 0.0).is_nan());
    println!("{:?}", 0.1f32 + 0.2f32);
    println!("{:?}", 0.1f64 + 0.2f64);
    println!("{:?}", 123456789.123456789f64);
    println!("{:?}", 5.0f64 % 3.0);
    println!("{:?}", -5.0f64 % 3.0);
    println!("{:?}", 2.0f64 < f64::NAN);
    println!("{:?}", 2.0f64.partial_cmp(&1.0));
    println!("{:?}", f64::NAN.partial_cmp(&1.0));
    println!("{:?}", [1.5, 0.5, 2.5].iter().cloned().fold(f64::MIN, f64::max));
    println!("{:?}", [3.0, 1.0, 2.0].iter().sum::<f64>() / 3.0);
}
