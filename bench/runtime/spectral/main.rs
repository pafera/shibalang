fn a(i: usize, j: usize) -> f64 {
    let (i, j) = (i as f64, j as f64);
    1.0 / ((i + j) * (i + j + 1.0) / 2.0 + i + 1.0)
}

fn multiply_av(n: usize, v: &[f64], out: &mut [f64]) {
    for i in 0..n {
        let mut sum = 0.0;
        for j in 0..n {
            sum += a(i, j) * v[j];
        }
        out[i] = sum;
    }
}

fn multiply_atv(n: usize, v: &[f64], out: &mut [f64]) {
    for i in 0..n {
        let mut sum = 0.0;
        for j in 0..n {
            sum += a(j, i) * v[j];
        }
        out[i] = sum;
    }
}

fn main() {
    let n: usize = 4000;
    let mut u = vec![1.0f64; n];
    let mut v = vec![0.0f64; n];
    for _ in 0..10 {
        multiply_av(n, &u, &mut v);
        multiply_atv(n, &v, &mut u);
    }
    let (mut vbv, mut vv) = (0.0, 0.0);
    for i in 0..n {
        vbv += u[i] * v[i];
        vv += v[i] * v[i];
    }
    println!("norm {}", ((vbv / vv).sqrt().sqrt() * 1000000000.0) as i64);
}
