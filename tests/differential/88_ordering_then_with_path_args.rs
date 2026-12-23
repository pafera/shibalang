// `Ordering::then_with`, and fs/`join` calls given `String`/`&String`.
use std::cmp::Ordering;
use std::env;
use std::fs;
use std::process;

fn main() {
    let mut rows = vec![("b", 2), ("a", 2), ("c", 1)];
    rows.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
    println!("{:?}", rows);
    let o = 1.cmp(&2);
    println!("{} {} {} {:?}", o.is_ne(), o.is_le(), o.is_ge(), o.then(Ordering::Greater));
    let dir = env::temp_dir().join(format!("shiba_diff_88_{}", process::id()));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(String::from("f.txt"));
    let path: String = file.to_str().unwrap().to_string();
    fs::write(&path, "hello").unwrap();
    println!("{}", fs::read_to_string(&path).unwrap());
    let name = String::from("g.txt");
    fs::write(dir.join(&name), "x").unwrap();
    println!("{}", fs::metadata(dir.join(&name)).unwrap().len());
    fs::remove_dir_all(&dir).unwrap();
}
