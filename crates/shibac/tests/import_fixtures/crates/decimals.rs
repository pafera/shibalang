use rust_decimal::prelude::*;
use rust_decimal_macros::dec;

const RATE: Decimal = dec!(0.19);

mod other {
    use rust_decimal::{dec as number, Decimal};

    pub fn numbers() -> Vec<Decimal> {
        vec![
            number!(-1.111_009),
            number!(0x1_Ffff),
            rust_decimal::dec!(1.2e+10),
            rust_decimal::dec!(12345E-28),
            number!(exp - 3, radix 8, -1_777),
            number!(79_228_162_514_264_337_593_543_950_335),
        ]
    }
}

fn main() {
    let price = dec!(19.90);
    println!("{} {}", price * RATE, dec!(-0.00));
    assert!(price > dec!(19.8), "{}", dec!(1));
    for number in other::numbers() {
        println!("{number}");
    }
    println!("{}", dec!(2) + Decimal::ONE);
}
