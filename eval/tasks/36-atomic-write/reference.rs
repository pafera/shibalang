use std::fs::{self, File};
use std::io::{self, BufRead, Write};

fn write_atomic(target: &str, temp: &str, data: &str) -> io::Result<()> {
    let mut file = File::create(temp)?;
    file.write_all(data.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(temp, target)
}

fn main() {
    let dir = format!(
        "{}/shiba_eval_atomic_{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    fs::create_dir_all(&dir).unwrap();
    let target = format!("{}/config.txt", dir);
    let temp = format!("{}/config.txt.tmp", dir);
    for line in io::stdin().lock().lines() {
        let payload = line.unwrap();
        write_atomic(&target, &temp, &payload).unwrap();
        println!(
            "wrote {} bytes: {}",
            payload.len(),
            fs::read_to_string(&target).unwrap()
        );
        println!("temp file left: {}", fs::metadata(&temp).is_ok());
    }
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    println!("files: {}", names.join(" "));
    fs::remove_dir_all(&dir).unwrap();
}
