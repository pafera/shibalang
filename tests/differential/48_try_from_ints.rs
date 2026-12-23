// `T::try_from` between integer types: `Ok` when the value fits, else
// `TryFromIntError`, whose `?` boxes into `dyn Error`.
use std::convert::TryInto;
use std::error::Error;
use std::num::TryFromIntError;

fn narrow(x: i64) -> Result<u8, TryFromIntError> {
    let y = u8::try_from(x)?;
    Ok(y)
}

fn boxed(x: u64) -> Result<i32, Box<dyn Error>> {
    let y = i32::try_from(x)?;
    Ok(y + 1)
}

fn main() {
    println!("{:?} {:?} {:?}", u8::try_from(255i32), u8::try_from(256i32), u8::try_from(-1i32));
    println!("{:?} {:?}", i8::try_from(-128i64), i8::try_from(-129i64));
    println!("{:?} {:?}", u16::try_from(65535u32), u16::try_from(65536u64));
    println!("{:?} {:?}", i32::try_from(u32::MAX), i32::try_from(7u32));
    println!("{:?} {:?}", u64::try_from(-1i64), u64::try_from(i64::MAX));
    println!("{:?} {:?}", i64::try_from(u64::MAX), usize::try_from(-3isize));
    println!("{:?} {:?}", u128::try_from(-1i128), i128::try_from(u128::MAX));
    println!("{:?} {:?}", i128::try_from(5u128), u32::try_from(1u128 << 40));
    println!("{:?} {:?}", narrow(42), narrow(-42));
    match boxed(1 << 40) {
        Ok(v) => println!("ok {}", v),
        Err(e) => println!("err {}", e),
    }
    println!("{:?}", boxed(9).unwrap());
    let w: u8 = 200u32.try_into().unwrap();
    println!("{}", w);
    if let Err(e) = u8::try_from(1000u16) {
        println!("{} / {:?}", e, e);
    }
    let mut total = 0i64;
    for v in [-5i64, 0, 77, 300, 1 << 33] {
        match u16::try_from(v) {
            Ok(x) => total += x as i64,
            Err(_) => total -= 1,
        }
    }
    println!("{}", total);
}
