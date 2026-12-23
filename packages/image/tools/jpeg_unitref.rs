//! Expected values for the ported zune unit tests (scalar paths).
#![allow(dead_code)]
mod scalar;
use zune_jpeg::idct::scalar::idct_int;
fn ck(v: &[i16]) -> u64 { v.iter().fold(0u64, |h, &x| h.wrapping_mul(31).wrapping_add(x as i64 as u64)) }
fn main() {
    let mut c = [10; 64]; let mut o = [0i16; 64]; idct_int(&mut c, &mut o, 8); println!("idct_test0 {:?}", o);
    let mut c = [14; 64]; let mut o = [0i16; 64]; idct_int(&mut c, &mut o, 8); println!("do_idct_test1 {:?}", o);
    let mut c = [0; 64]; c[0] = 255; c[63] = -256; let mut o = [0i16; 64]; idct_int(&mut c, &mut o, 8); println!("do_idct_test2 {:?}", o);
    let a: [i32; 32] = [-254,-7,0,0,0,0,0,0, 7,0,-30,32,0,0,0,0, 7,0,-30,32,0,0,0,0, 7,0,-30,32,0,0,0,0];
    let mut c = [0i32; 64]; c[..32].copy_from_slice(&a); let mut o = [0i16; 64]; idct_int(&mut c, &mut o, 8); println!("idct_4x4 {:?}", o);
    let w = 1024;
    let i: Vec<i16> = (0..w).map(|x| ((x + 10) % 256) as i16).collect();
    let n: Vec<i16> = (0..w).map(|x| ((x + 20) % 256) as i16).collect();
    let f: Vec<i16> = (0..w).map(|x| ((x + 30) % 256) as i16).collect();
    let mut s = vec![0i16; w]; let mut o = vec![0i16; w * 2];
    scalar::upsample_vertical(&i, &n, &f, &mut s, &mut o); println!("vertical {}", ck(&o));
    let mut o = vec![0i16; w * 2]; scalar::upsample_horizontal(&i, &[], &[], &mut s, &mut o); println!("horizontal_even {}", ck(&o));
    let i33: Vec<i16> = (0..33).map(|x| ((x + 10) % 256) as i16).collect();
    let mut s = vec![0i16; 33]; let mut o = vec![0i16; 66]; scalar::upsample_horizontal(&i33, &[], &[], &mut s, &mut o); println!("horizontal_odd {}", ck(&o));
    let w = 512;
    let mut s = vec![0i16; w * 2]; let mut o = vec![0i16; w * 4];
    scalar::upsample_hv(&i[..w], &n[..w], &f[..w], &mut s, &mut o); println!("hv {}", ck(&o));
}
