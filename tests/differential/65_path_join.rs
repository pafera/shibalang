// `Path::join` returns a `PathBuf`.
use std::path::{Path, PathBuf};

fn main() {
    let base = Path::new("a/b");
    let joined: PathBuf = base.join("c.txt");
    println!("{}", joined.display());
    println!("{}", base.join("/abs").display());
    println!("{}", Path::new("").join("x").display());
    println!("{}", Path::new("a/").join("b").display());
    let owned = PathBuf::from("root");
    let nested = owned.join("one").join("two");
    println!("{}", nested.display());
    println!("{:?}", nested.as_path().join("f").extension());
}
