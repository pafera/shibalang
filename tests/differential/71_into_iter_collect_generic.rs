// `I: IntoIterator<Item = T>`; `I::IntoIter` is an `Iterator` of `T`.
fn collect_all<I, T>(a: I) -> Vec<T>
where
    I: IntoIterator<Item = T>,
{
    a.into_iter().collect::<Vec<_>>()
}

fn doubled<I>(a: I) -> Vec<i32>
where
    I: IntoIterator<Item = i32>,
{
    a.into_iter().map(|x| x * 2).collect()
}

fn indexed<I, T>(a: I) -> Vec<(usize, T)>
where
    I: IntoIterator<Item = T>,
{
    a.into_iter().enumerate().collect()
}

fn count_all<I>(a: I) -> usize
where
    I: IntoIterator,
{
    a.into_iter().count()
}

fn main() {
    println!("{:?}", collect_all(vec![1, 2, 3]));
    println!("{:?}", collect_all([4, 5]));
    println!("{:?}", collect_all(vec!["a", "b"]));
    println!("{:?}", doubled(vec![1, 2, 3]));
    println!("{:?}", indexed(vec!['x', 'y']));
    println!("{}", count_all(vec![1.0, 2.0]));
}
