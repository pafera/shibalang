use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque};
fn a1(s: &[i32]) -> usize { let mut v: Vec<&i32> = Vec::new(); v.extend(s.iter()); v.len() }
fn a2(s: &[i32]) -> usize { let mut v: Vec<i32> = Vec::new(); v.extend(s.iter().copied()); v.extend(s.iter().cloned()); v.len() }
fn a3() -> usize { let mut v: Vec<i32> = Vec::new(); v.extend(0..3); v.extend(1..=2); v.len() }
fn a4(s: &[i32]) -> usize { let mut v: Vec<i32> = Vec::new(); v.extend(s.iter().map(|x| x * 2)); v.len() }
fn a5() -> usize { let mut v: Vec<i32> = Vec::new(); v.extend(vec![1, 2]); let o = vec![3]; v.extend(o); v.extend([4, 5]); v.len() }
fn a6(s: &[i32]) -> usize { let mut v: Vec<i32> = Vec::new(); v.extend(s.iter()); v.len() }
fn a7(o: &Vec<i32>) -> usize { let mut v: Vec<i32> = Vec::new(); v.extend(o); v.len() }
fn a8(o: &[i32]) -> usize { let mut v: Vec<i32> = Vec::new(); v.extend(o); v.extend(&[1, 2]); v.len() }
fn a9(o: &[i32]) -> usize { let mut v: Vec<i32> = Vec::new(); v.extend(o.iter().filter(|x| **x > 0)); v.extend(o.iter().rev()); v.len() }
fn a10() -> usize { let mut v: Vec<char> = Vec::new(); v.extend("ab".chars()); v.extend("cd".chars().rev()); v.len() }
fn a11() -> usize { let mut v: Vec<String> = Vec::new(); v.extend("a b".split(' ').map(String::from)); v.extend("a b".split_whitespace().map(|s| s.to_string())); v.len() }
fn a12() -> usize { let mut v: Vec<(usize, char)> = Vec::new(); v.extend("ab".chars().enumerate()); v.len() }
fn a13() -> usize { let mut v: Vec<i32> = Vec::new(); let h: HashSet<i32> = HashSet::new(); v.extend(h); let d: VecDeque<i32> = VecDeque::new(); v.extend(d); let b: BTreeSet<i32> = BTreeSet::new(); v.extend(b); v.len() }
fn a14() -> usize { let mut v: Vec<i32> = Vec::new(); let m: BTreeMap<i32, i32> = BTreeMap::new(); v.extend(m.keys()); v.extend(m.values()); v.len() }
fn a15() -> usize { let mut v: Vec<i32> = Vec::new(); let m: BTreeMap<i32, i32> = BTreeMap::new(); v.extend(m.keys().copied()); v.len() }
fn a16() -> usize { let mut v: Vec<i32> = Vec::new(); v.extend(Some(1)); v.extend(vec![1, 2].into_iter().chain(vec![3])); v.extend(std::iter::repeat(1).take(2)); v.extend(std::iter::once(5)); v.len() }
fn a17() -> usize { let mut v: Vec<i32> = Vec::new(); v.extend((0..3).map(|x| x + 1).filter(|x| x % 2 == 0)); v.extend((0..9).step_by(3)); v.extend((0..9i32).map(|x| x * 2)); v.len() }
fn b1() -> usize { let mut d: VecDeque<i32> = VecDeque::new(); d.extend(0..3); d.extend(vec![1]); d.extend([1, 2].iter().copied()); let o = vec![1, 2]; d.extend(&o); d.extend(o.iter()); d.len() }
fn s1() -> usize { let mut s = String::new(); s.extend(['a', 'b']); s.extend("cd".chars()); s.extend(vec!["x", "y"]); s.extend(vec![String::from("z")]); s.extend("ef".chars().rev()); s.extend(['a'].iter()); s.extend("a b".split(' ')); s.len() }
fn m1() -> usize { let mut m: HashMap<i32, i32> = HashMap::new(); m.extend(vec![(1, 2)]); m.extend([(3, 4)]); m.extend((0..3).map(|x| (x, x))); let o: HashMap<i32, i32> = HashMap::new(); m.extend(o); m.extend(vec![1].iter().map(|x| (*x, *x))); m.len() }
fn m2() -> usize { let mut m: BTreeMap<i32, i32> = BTreeMap::new(); m.extend(vec![(1, 2)]); m.extend((0..3).map(|x| (x, x))); let o: BTreeMap<i32, i32> = BTreeMap::new(); m.extend(o); m.len() }
fn m3() -> usize { let mut m: HashMap<i32, i32> = HashMap::new(); let o: HashMap<i32, i32> = HashMap::new(); m.extend(&o); let v = vec![(1, 2)]; m.extend(v.iter().map(|(a, b)| (*a, *b))); m.len() }
fn t1() -> usize { let mut s: HashSet<i32> = HashSet::new(); s.extend(vec![1]); s.extend(0..3); s.extend([1, 2].iter()); s.extend(vec![1].iter().copied()); let o: HashSet<i32> = HashSet::new(); s.extend(o.iter()); s.extend(o); s.len() }
fn t2() -> usize { let mut s: BTreeSet<i32> = BTreeSet::new(); s.extend(vec![1]); s.extend(0..3); s.extend([1, 2].iter()); s.extend(vec![1].iter().copied()); let o: BTreeSet<i32> = BTreeSet::new(); s.extend(&o); s.extend(o); s.len() }
fn t3() -> usize { let mut s: HashSet<&str> = HashSet::new(); s.extend(vec!["a"]); s.extend("a b".split(' ')); s.len() }
fn h1() -> usize { let mut h: BinaryHeap<i32> = BinaryHeap::new(); h.extend(vec![1]); h.extend(0..3); h.extend([1, 2].iter()); h.extend(vec![1].iter().copied()); h.extend(vec![1].iter().map(|x| x + 1)); let o: BinaryHeap<i32> = BinaryHeap::new(); h.extend(o); h.len() }
fn main() {
    let s = [1, -2, 3];
    println!("{} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}", a1(&s), a2(&s), a3(), a4(&s), a5(), a6(&s), a7(&vec![1, 2]), a8(&s), a9(&s), a10(), a11(), a12(), a13(), a14(), a15(), a16(), a17());
    println!("{} {} {} {} {} {} {} {}", b1(), s1(), m1(), m2(), m3(), t1(), t2(), t3());
    println!("{}", h1());
}
