fn next(seed: &mut i64) -> i64 {
    *seed = (*seed * 1103515245 + 12345) % 2147483648;
    *seed / 65536
}

fn step(cur: &Vec<u8>, out: &mut Vec<u8>, w: usize, h: usize) {
    for y in 0..h {
        let up = (y + h - 1) % h;
        let down = (y + 1) % h;
        for x in 0..w {
            let left = (x + w - 1) % w;
            let right = (x + 1) % w;
            let n = cur[up * w + left] + cur[up * w + x] + cur[up * w + right] + cur[y * w + left] + cur[y * w + right] + cur[down * w + left] + cur[down * w + x] + cur[down * w + right];
            let alive = cur[y * w + x] == 1u8;
            out[y * w + x] = if n == 3u8 || (alive && n == 2u8) { 1u8 } else { 0u8 };
        }
    }
}

fn main() {
    let w: usize = 256;
    let h: usize = 256;
    let mut seed: i64 = 3;
    let mut a: Vec<u8> = Vec::with_capacity(w * h);
    let mut b: Vec<u8> = Vec::with_capacity(w * h);
    for _ in 0..w * h {
        a.push(if next(&mut seed) % 4 == 0 { 1u8 } else { 0u8 });
        b.push(0u8);
    }
    for gen in 0..2800 {
        if gen % 2 == 0 {
            step(&a, &mut b, w, h);
        } else {
            step(&b, &mut a, w, h);
        }
    }
    let mut live: i64 = 0;
    let mut checksum: i64 = 0;
    for i in 0..w * h {
        if a[i] == 1u8 {
            live += 1;
            checksum = (checksum * 31 + i as i64) % 1000000007;
        }
    }
    println!("live {} checksum {}", live, checksum);
}
