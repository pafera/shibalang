fn next(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

// `zero` is 0 only at run time, so rustc cannot fold the calls with its own libm.
fn main() {
    let zero = std::env::args().count() as u64 - 1;
    let mut inputs: Vec<u64> = vec![
        0.0f64.to_bits(), (-0.0f64).to_bits(), 1.0f64.to_bits(), (-1.0f64).to_bits(), 2.0f64.to_bits(),
        0.5f64.to_bits(), f64::INFINITY.to_bits(), f64::NEG_INFINITY.to_bits(), f64::NAN.to_bits(),
        2.2250738585072014e-308f64.to_bits(), 5e-324f64.to_bits(), (-5e-324f64).to_bits(), 1e300f64.to_bits(),
        (-1e300f64).to_bits(), f64::MAX.to_bits(), f64::MIN.to_bits(), 1.0000000000000002f64.to_bits(),
        0.9999999999999999f64.to_bits(), (-3.5f64).to_bits(), (-1e10f64).to_bits(),
    ];
    let mut s: u64 = 0x9E3779B97F4A7C15;
    for _ in 0..300 {
        inputs.push(next(&mut s));
    }
    for _ in 0..300 {
        let x = (next(&mut s) >> 11) as f64 / (1u64 << 53) as f64 * 8.0 - 4.0;
        inputs.push(x.to_bits());
    }
    let canon = |x: f64| if x.is_nan() { u64::MAX } else { x.to_bits() };
    let canonf = |x: f32| if x.is_nan() { u32::MAX } else { x.to_bits() };
    for bits in &inputs {
        let bits = &(*bits + zero);
        let x = f64::from_bits(*bits);
        let y = f32::from_bits((*bits >> 32) as u32);
        println!(
            "{:x} {:x} {:x} {:x} {:x} {:x} {:x}",
            canon(x.asinh()), canon(x.acosh()), canon(x.atanh()),
            canonf(y.asinh()), canonf(y.acosh()), canonf(y.atanh()), *bits
        );
    }
    let exps = [0, 1, -1, 2, -2, 3, -3, 7, -7, 10, 64, -64, 1000, -1000, i32::MAX, i32::MIN, i32::MIN + 1];
    let bases = [0.0f64, -0.0, 1.0, -1.0, 2.0, -2.0, 0.5, 1.0000001, 0.9999999, 1.5, -1.5, 10.0, f64::INFINITY, f64::NAN, 3.0];
    for b in &bases {
        let b = &(*b + zero as f64);
        for e in &exps {
            let e = &(*e + zero as i32);
            println!("powi {:x} {} {:x}", b.to_bits(), e, canon(b.powi(*e)));
            println!("powif {:x} {} {:x}", (*b as f32).to_bits(), e, canonf((*b as f32).powi(*e)));
        }
    }
}
