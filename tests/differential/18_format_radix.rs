fn main() {
    println!("{:x}", 255);
    println!("{:X}", 255);
    println!("{:#x}", 255);
    println!("{:#X}", 255);
    println!("{:08x}", 255);
    println!("{:#010x}", 255);
    println!("{:b}", 10);
    println!("{:#b}", 10);
    println!("{:08b}", 10);
    println!("{:o}", 64);
    println!("{:#o}", 64);
    println!("{:x}", -1i32);
    println!("{:x}", -1i8);
    println!("{:b}", -2i8);
    println!("{:x}", u64::MAX);
    println!("{:x}", i64::MIN);
    println!("{:>6x}", 4095);
    println!("{:<6x}|", 4095);
    println!("{:#06x}", 0xab);
    println!("{:02x}{:02x}{:02x}", 1, 171, 255);
    println!("{:x}", 0);
    println!("{:?}", 255u8 as char);
    println!("{}", format!("{:>5}", format!("{:x}", 171)));
    println!("{:x}", 'a' as u32);
    println!("{:#?}", (1, "a"));
}
