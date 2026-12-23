// `#[derive(Default)]` on an enum returns its `#[default]` unit variant.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum Kind {
    Restore,
    #[default]
    Deletion,
    Purge,
}

#[derive(Debug, Default)]
struct Record {
    size: u64,
    kind: Kind,
}

fn main() {
    let kind = Kind::default();
    let record = Record::default();
    println!("{:?} {:?}", kind, record);
    println!("{}", kind == Kind::Deletion);
    let all = [Kind::Restore, Kind::Purge, Kind::default()];
    for each in all.iter() {
        println!("{:?} {}", each, *each == Kind::default());
    }
}
