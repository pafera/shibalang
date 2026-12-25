use rand::{
    distr::{Alphabetic, Alphanumeric, SampleString},
    rngs::StdRng,
    seq::{IndexedRandom, SliceRandom},
    Rng, RngExt, SeedableRng,
};
trait Roll {
    fn roll(&mut self, sides: u32) -> u32;
}
impl<T: rand::RngExt> Roll for T {
    fn roll(&mut self, sides: u32) -> u32 {
        self.random_range(1..=sides)
    }
}
fn token() -> usize {
    use rand::Rng;
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    let c: [u8; 16] = rand::rng().random();
    b.len() + c.len()
}
fn main() {
    println!("{} {}", StdRng::from_seed([1; 32]).roll(6), token());
    let mut r = StdRng::seed_from_u64(42);
    println!("{} {}", r.next_u32(), r.next_u64());
    let mut b = [0u8; 7];
    r.fill_bytes(&mut b);
    println!("{b:?} {}", r.next_u32());
    println!("{:?}", r.random::<[u8; 16]>());
    println!("{:?}", r.random::<(u8, i32, f64, bool)>());
    println!(
        "{} {} {}",
        r.random::<u16>(),
        r.random::<i8>(),
        r.random::<f32>()
    );
    println!("{} {}", r.random::<u128>(), r.random::<char>() as u32);
    println!("{} {}", r.random::<i128>(), r.random::<i64>());
    for _ in 0..3 {
        println!(
            "{} {} {}",
            r.random_range(0.0..1.0),
            r.random_range(-2.5f32..=7.0),
            r.random_range(0..5usize)
        );
    }
    println!(
        "{} {} {}",
        r.random_range(-100..100i8),
        r.random_range(10..=20u8),
        r.random_range(-30000..=30000i16)
    );
    println!(
        "{} {} {}",
        r.random_range(..100u32),
        r.random_range(-5..=5i32),
        r.random_range(1..u64::MAX / 3)
    );
    println!(
        "{} {} {}",
        r.random_range(i64::MIN..=i64::MAX),
        r.random_range(u8::MIN..=u8::MAX),
        r.random_range(0..5_000_000_000usize)
    );
    println!(
        "{} {}",
        r.random_range(0..3_000_000_000u32),
        r.random_range(i32::MIN..=i32::MAX)
    );
    println!("{} {}", r.random_bool(0.3), r.random_ratio(2, 3));
    let mut v: Vec<u32> = (0..30).collect();
    v.shuffle(&mut r);
    println!("{v:?} {:?}", v.choose(&mut r));
    println!("{:?}", v.partial_shuffle(&mut r, 4).0);
    let s: String = (&mut r)
        .sample_iter(Alphanumeric)
        .take(20)
        .map(char::from)
        .collect();
    println!(
        "{s} {} {}",
        Alphanumeric.sample_string(&mut r, 5),
        Alphabetic.sample_string(&mut r, 5)
    );
    let mut w = [0u32; 3];
    r.fill(&mut w);
    println!("{w:?}");
    let mut w = [0i64; 2];
    r.fill(&mut w[..]);
    println!("{w:?}");
    for _ in 0..61 {
        r.next_u32();
    }
    println!("{} {}", r.next_u64(), r.next_u64());
    let mut c = StdRng::from_rng(&mut r);
    println!("{}", c.next_u64());
    let mut c = StdRng::from_seed([7; 32]);
    let mut x = 0u64;
    for i in 0..100000 {
        if i % 3 == 0 {
            x ^= c.next_u32() as u64
        } else {
            x = x.rotate_left(1) ^ c.next_u64()
        }
    }
    println!("{x}");
    let mut x = 0u64;
    for i in 1..20000u64 {
        x = x.rotate_left(3)
            ^ c.random_range(0..i)
            ^ c.random_range(0..=i as u32 * 200_000) as u64
            ^ c.random_range(i as i64 * -400_000_000_000_000..=0) as u64;
    }
    println!("{x}");
}
