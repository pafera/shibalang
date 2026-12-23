fn flips(perm: &mut Vec<i64>) -> i64 {
    let mut k = perm[0];
    let mut n = 0;
    while k != 0 {
        let (mut lo, mut hi) = (0usize, k as usize);
        while lo < hi {
            perm.swap(lo, hi);
            lo += 1;
            hi -= 1;
        }
        n += 1;
        k = perm[0];
    }
    n
}

fn permute(perm: &mut Vec<i64>, n: usize, total: &mut i64, worst: &mut i64) {
    if n == 1 {
        let f = flips(perm);
        *total += f;
        if f > *worst {
            *worst = f;
        }
        return;
    }
    for i in 0..n {
        permute(perm, n - 1, total, worst);
        if n % 2 == 0 {
            perm.swap(i, n - 1);
        } else {
            perm.swap(0, n - 1);
        }
    }
}

fn main() {
    let n = 11;
    let mut perm: Vec<i64> = (0..n as i64).collect();
    let mut total: i64 = 0;
    let mut worst: i64 = 0;
    permute(&mut perm, n, &mut total, &mut worst);
    println!("total {} max {}", total, worst);
}
