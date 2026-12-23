fn main() {
    println!("{}", 1.0);
    println!("{}", -0.0);
    println!("{}", 1e21);
    println!("{}", 1e15);
    println!("{}", 1e-7);
    println!("{}", 0.1 + 0.2);
    println!("{} {} {}", 1.5f32, 2.0f32, 0.1f32);
    println!("{} {} {}", f64::NAN, f64::INFINITY, f64::NEG_INFINITY);
    println!("[{:5}] [{:<6}] [{:+}] [{:+}]", 1.0, 2.0, 3.0, -4.0);
    println!("[{:.0}] [{:.2}] [{:.2}]", 2.5, 1.0, 3.14159);
    println!("{}", (2.0f64).to_string());
    let x = 7.0;
    println!("{x}");
    println!("{}", format!("{x}"));
    println!("{:?} {:?}", 1.0, 2.5);
}
