// `x.try_into()` into an annotated `Result<T, TryFromIntError>`: the
// error type resolves once the target type does.
use std::convert::TryInto;
use std::num::TryFromIntError;

fn narrow(x: i32) -> Result<u8, TryFromIntError> {
    x.try_into()
}

fn main() {
    let x: u32 = 70000;
    let r: Result<u16, TryFromIntError> = x.try_into();
    println!("{}", r.is_err());
    let y: i64 = 5;
    let s: Result<u8, TryFromIntError> = y.try_into();
    println!("{:?}", s.ok());
    println!("{:?} {:?}", narrow(-1).is_err(), narrow(200).ok());
    let mut t: Result<i8, TryFromIntError> = Ok(0);
    println!("{}", t.is_err());
    t = 300u16.try_into();
    println!("{}", t.is_err());
}
