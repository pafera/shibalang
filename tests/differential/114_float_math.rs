// `zero` is 0 only at run time, so rustc cannot fold the calls with its own libm.
fn main() {
    let zero = std::env::args().count() as f64 - 1.0;
    let x = 2.5f64 + zero;
    let y = -1.75f64 + zero;
    println!("{} {} {} {} {}", x.ln(), x.log2(), x.log10(), x.log(3.0), x.exp());
    // The last digit of `cbrt` is the platform library's own.
    println!("{} {} {} {} {:.14}", x.exp2(), x.powf(1.5), x.powi(3), x.sqrt(), x.cbrt());
    println!("{} {} {} {} {} {}", x.sin(), x.cos(), x.tan(), (0.5f64).asin(), (0.5f64).acos(), x.atan());
    println!("{} {} {} {} {} {}", x.sinh(), x.cosh(), x.tanh(), x.asinh(), x.acosh(), (0.5f64).atanh());
    println!("{} {}", y.atan2(x), x.hypot(y));
    println!("{} {} {} {} {} {}", y.floor(), y.ceil(), y.round(), y.trunc(), y.fract(), y.abs());
    println!("{} {} {} {}", x.mul_add(2.0, 1.0), y.rem_euclid(1.5), y.div_euclid(1.5), y.clamp(-1.0, 1.0));
    println!("{} {} {} {} {}", x.min(y), x.max(y), f64::NAN.is_nan(), x.is_finite(), f64::INFINITY.is_infinite());
    println!("{} {}", 180f64.to_radians(), std::f64::consts::PI.to_degrees());
    println!("{} {} {}", std::f64::consts::E, std::f64::consts::TAU, std::f64::consts::SQRT_2);
    let z = 1.5f32 + zero as f32;
    println!("{} {} {} {} {}", z.sqrt(), z.powi(2), z.sin(), z.ln(), z.round());
    println!("{} {}", std::f32::consts::PI, z.mul_add(2.0, 0.5));
    println!("{} {} {}", x.signum(), y.signum(), x.recip());
    extra(zero);
}
fn extra(zero: f64) {
    for v in [0.1f64, 0.5, 1.0, 2.0, 10.0, 1e10, -3.3] {
        let v = v + zero;
        println!("{} {} {} {} {}", v.asinh(), v.acosh(), (v / 11.0).atanh(), v.exp_m1(), v.abs().ln_1p());
        let w = v as f32;
        println!("{} {} {} {} {} {}", w.asinh(), w.acosh(), w.cbrt(), w.tanh(), w.atan2(1.5), w.exp());
        println!("{:?} {} {}", v.sin_cos(), v.rem_euclid(-0.7), v.div_euclid(0.7));
    }
}
