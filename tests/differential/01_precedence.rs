fn main() {
    let a: i32 = 7;
    let b: i32 = 3;
    println!("{}", a + b * 2 - 1);
    println!("{}", (a & b) == 3);
    println!("{}", a | (b ^ (5 & 6)));
    println!("{}", (a ^ (b & 1)) | 8);
    println!("{}", 1 << 2 + 1);
    println!("{}", 256 >> 2 - 1);
    println!("{}", -a * b);
    println!("{}", -a % b);
    println!("{}", -2i32.pow(2));
    println!("{}", !a & 0xff);
    println!("{}", !0u8 >> 4);
    println!("{}", a - b - 1);
    println!("{}", 100 / 10 / 5);
    println!("{}", 100 % 7 % 4);
    println!("{}", a < b || (b < a && a > 0));
    println!("{}", !(a < b) && b < a);
    println!("{}", (((1 + 2) << 3) & 0xf0) | 1);
    println!("{}", a as i64 * 3 + b as i64);
    println!("{}", 5 - -3);
    println!("{}", - - a);
    println!("{}", !!true);
    println!("{}", a & (b << 1));
    println!("{}", (a ^ b) == 4);
}
