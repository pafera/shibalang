// An `Iterator` adapter on a field whose type is an impl parameter
// bounded by the impl's where-clause.
struct S<I> {
    it: I,
}

impl<I> S<I>
where
    I: Iterator,
{
    fn index_sum(self) -> usize {
        let mut n = 0;
        for (i, _) in self.it.enumerate() {
            n += i;
        }
        n
    }

    fn skip_one(self) -> Vec<I::Item> {
        self.it.skip(1).collect()
    }
}

fn index_sum<I>(it: I) -> usize
where
    I: Iterator,
{
    it.enumerate().map(|(i, _)| i).sum()
}

fn passed_through<I>(it: I) -> Vec<I::Item>
where
    I: Iterator,
{
    it.map(|x| x).collect()
}

fn sevens<I>(it: I) -> Vec<usize>
where
    I: Iterator,
{
    it.enumerate().map(|(i, _)| i + 7).collect()
}

fn main() {
    println!("{}", S { it: vec![1, 2, 3].into_iter() }.index_sum());
    println!("{:?}", S { it: "abc".chars() }.skip_one());
    println!("{}", index_sum(vec![1, 2, 3, 4].into_iter()));
    println!("{:?}", passed_through(vec![10, 20].into_iter()));
    println!("{:?}", passed_through("xy".chars()));
    println!("{:?}", sevens(vec!["a", "b", "c"].into_iter()));
}
