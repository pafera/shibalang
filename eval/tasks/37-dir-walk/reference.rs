use std::fs;
use std::io::{self, BufRead};

fn walk(dir: &str, prefix: &str, out: &mut Vec<(String, u64)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{}/{}", prefix, name)
        };
        let meta = entry.metadata().unwrap();
        if meta.is_dir() {
            walk(&format!("{}/{}", dir, name), &relative, out);
        } else if meta.is_file() {
            out.push((relative, meta.len()));
        }
    }
}

fn main() {
    let root = format!(
        "{}/shiba_eval_walk_{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    fs::create_dir_all(&root).unwrap();
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        let fields: Vec<&str> = text.split_whitespace().collect();
        if fields.len() != 2 {
            continue;
        }
        let path = format!("{}/{}", root, fields[0]);
        let parent = path.rsplit_once('/').unwrap().0;
        fs::create_dir_all(parent).unwrap();
        let size = fields[1].parse::<usize>().unwrap();
        fs::write(&path, vec![b'x'; size]).unwrap();
    }
    let mut found: Vec<(String, u64)> = Vec::new();
    walk(&root, "", &mut found);
    found.sort();
    let mut total: u64 = 0;
    for (path, size) in &found {
        println!("{} {}", path, size);
        total += size;
    }
    println!("total: {} files, {} bytes", found.len(), total);
    fs::remove_dir_all(&root).unwrap();
}
