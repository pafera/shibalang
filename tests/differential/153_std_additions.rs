// Slice, map, cell, float, cursor and iterator methods against rustc.
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Cursor};
use std::ops::ControlFlow;

struct Loud(i32);

impl Drop for Loud {
    fn drop(&mut self) {
        print!("d{} ", self.0);
    }
}

fn chunks() {
    let mut v: Vec<i32> = (1..=8).collect();
    for (i, run) in v.chunks_mut(3).enumerate() {
        run[0] = 0;
        run.reverse();
        run[0] += 10 * i as i32;
    }
    println!("{:?}", v);
    let mut runs = v.chunks_mut(3);
    println!("{:?} {}", runs.size_hint(), runs.len());
    let last = runs.next_back().unwrap();
    let first = runs.next().unwrap();
    first[0] = last[0];
    last[1] = 77;
    println!("{:?} {:?} {}", first, last, runs.len());
    println!("{:?} {:?} {:?}", runs.next(), runs.next(), runs.next_back());
    let mut runs = v.chunks_exact_mut(3);
    println!("{:?}", runs.size_hint());
    while let Some(run) = runs.next_back() {
        run.swap(0, 2);
    }
    let rest = runs.into_remainder();
    rest[0] = -1;
    println!("{:?} {}", rest, rest.len());
    println!("{:?}", v);
    let runs: Vec<&mut [i32]> = v.chunks_mut(usize::MAX).collect();
    println!("{:?}", runs);
    println!("{}", v.chunks_exact_mut(9).count());
    println!("{:?}", v.chunks_exact_mut(9).into_remainder().len());
    let mut none: [String; 0] = [];
    println!("{}", none.chunks_mut(2).count());
    let mut units = [(); 5];
    println!("{} {}", units.chunks_mut(2).len(), units.chunks_exact_mut(2).count());
    let mut words = [String::from("a"), String::from("b"), String::from("c")];
    for run in words.chunks_mut(2) {
        run[0].push('!');
        run[run.len() - 1] = format!("{}?", run.len());
    }
    println!("{:?}", words);
    let mut left = [1, 2, 3, 4];
    for (a, b) in left.chunks_exact_mut(2).zip([[9, 8], [7, 6]].iter()) {
        a.copy_from_slice(b);
    }
    println!("{:?}", left);
    println!("{:?}", left.chunks_mut(3).rev().map(|c| c.len()).collect::<Vec<_>>());
}

fn trees() {
    for size in [0, 1, 5, 64, 65, 300] {
        for cut in [0, 1, 2, 31, 32, 33, 64, 128, 299, 300, 700] {
            let mut low: BTreeMap<i32, i32> = (0..size).map(|k| (k * 2, k)).collect();
            let mut high = low.split_off(&cut);
            assert!(low.keys().all(|k| *k < cut) && high.keys().all(|k| *k >= cut));
            assert_eq!(low.len() + high.len(), size as usize);
            assert_eq!(low.iter().count(), low.len());
            assert_eq!(high.iter().rev().count(), high.len());
            low.insert(-1, 0);
            high.insert(1001, 0);
            high.remove(&cut);
            low.extend(high);
            low.remove(&-1);
            low.remove(&1001);
            assert!(low.keys().zip(low.keys().skip(1)).all(|(a, b)| a < b));
        }
    }
    let mut names = BTreeMap::new();
    for (i, name) in ["ann", "bob", "cat", "dan"].iter().enumerate() {
        names.insert(name.to_string(), Loud(i as i32));
    }
    let tail = names.split_off("c");
    println!("{:?}", names.keys().chain(tail.keys()).collect::<Vec<_>>());
    drop(tail);
    println!("dropped");
    drop(names);
    println!();
    let mut set: BTreeSet<i32> = [5, 1, 9, 3].into_iter().collect();
    let tail = set.split_off(&4);
    println!("{:?} {:?} {} {}", set, tail, set.len(), tail.len());
}

fn cells() {
    let cell = RefCell::new(5);
    {
        let a = cell.try_borrow().unwrap();
        let b = cell.try_borrow().unwrap();
        println!("{} {}", *a, *b);
        let refused = cell.try_borrow_mut();
        match &refused {
            Ok(_) => println!("lent twice"),
            Err(e) => println!("{} {:?}", e, e),
        }
    }
    {
        let mut a = cell.try_borrow_mut().unwrap();
        *a += 1;
        println!("{}", cell.try_borrow().is_err());
        if let Err(e) = cell.try_borrow() {
            println!("{} {:?}", e, e);
        }
        println!("{}", cell.try_borrow_mut().is_err());
    }
    println!("{}", cell.try_borrow_mut().is_ok());
    println!("{}", cell.borrow());
}

fn floats() {
    println!("{:e} {:e}", f32::MIN_POSITIVE, f64::MIN_POSITIVE);
    println!("{:x} {:x}", f32::MIN_POSITIVE.to_bits(), f64::MIN_POSITIVE.to_bits());
    println!("{:x} {:x}", f32::EPSILON.to_bits(), f64::EPSILON.to_bits());
    println!("{} {} {}", f32::RADIX, f32::MANTISSA_DIGITS, f32::DIGITS);
    println!("{} {} {}", f64::RADIX, f64::MANTISSA_DIGITS, f64::DIGITS);
    println!("{} {} {} {}", f32::MIN_EXP, f32::MAX_EXP, f32::MIN_10_EXP, f32::MAX_10_EXP);
    println!("{} {} {} {}", f64::MIN_EXP, f64::MAX_EXP, f64::MIN_10_EXP, f64::MAX_10_EXP);
    println!("{}", std::f64::MIN_POSITIVE == f64::MIN_POSITIVE);
}

fn lines() {
    for line in Cursor::new("one\r\ntwo\n\nfour").lines() {
        println!("{:?}", line.unwrap());
    }
    let mut at = Cursor::new(b"skip me\nkeep\n".to_vec());
    at.set_position(8);
    println!("{:?}", at.lines().map(|l| l.unwrap()).collect::<Vec<_>>());
    println!("{}", Cursor::new("").lines().count());
    println!("{}", Cursor::new(vec![255u8, 10]).lines().next().unwrap().is_err());
    let mut reader = Cursor::new("ab\ncd");
    let mut line = String::new();
    println!("{} {:?} {}", reader.read_line(&mut line).unwrap(), line, reader.position());
    println!("{:?}", reader.fill_buf().unwrap());
    reader.consume(1);
    println!("{:?}", reader.fill_buf().unwrap());
    println!("{}", reader.position());
    reader.set_position(50);
    println!("{:?}", reader.fill_buf().unwrap());
}

fn flow() {
    let mut seen = Vec::new();
    let mut numbers = 1..10;
    let stop = numbers.try_for_each(|n| {
        seen.push(n);
        if n * n > 10 {
            return ControlFlow::Break(n);
        }
        ControlFlow::Continue(())
    });
    println!("{:?} {:?} {:?}", stop, seen, numbers.next());
    let all: ControlFlow<i32> = (1..3).try_for_each(|_| ControlFlow::Continue(()));
    println!("{:?}", all);
    let sum = [1, 2, 3].iter().try_fold(0, |a, &x| {
        if x > 5 { ControlFlow::Break("big") } else { ControlFlow::Continue(a + x) }
    });
    println!("{:?}", sum);
    let checked: Option<()> = [1, 2].iter().try_for_each(|&x| if x < 2 { Some(()) } else { None });
    println!("{:?}", checked);
    let parsed: Result<(), std::num::ParseIntError> =
        ["1", "x"].iter().try_for_each(|s| s.parse::<i32>().map(|_| ()));
    println!("{:?}", parsed.is_err());
}

fn main() {
    chunks();
    trees();
    cells();
    floats();
    lines();
    flow();
    println!();
    eprintln!();
    println!( );
}
