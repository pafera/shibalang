use std::fs::{self, File};
use std::io::{self, BufRead};
#[cfg(unix)]
use std::os::unix::fs::FileExt;
#[cfg(windows)]
use std::os::windows::fs::FileExt;

/// `pread` where there is one, and Windows' positioned read where not.
fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    #[cfg(unix)]
    return file.read_at(buffer, offset);
    #[cfg(windows)]
    return file.seek_read(buffer, offset);
}

fn main() {
    let dir = format!(
        "{}/shiba_eval_range_{}",
        std::env::temp_dir().display(),
        std::process::id()
    );
    fs::create_dir_all(&dir).unwrap();
    let path = format!("{}/data.txt", dir);
    let content: Vec<u8> = (0..100u32).map(|i| b'a' + (i % 26) as u8).collect();
    fs::write(&path, &content).unwrap();
    let file = File::open(&path).unwrap();
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        let fields: Vec<&str> = text.split_whitespace().collect();
        if fields.len() != 2 {
            continue;
        }
        let offset = fields[0].parse::<u64>().unwrap();
        let length = fields[1].parse::<usize>().unwrap();
        let mut buffer = vec![0u8; length];
        let mut got = 0;
        while got < length {
            let n = read_at(&file, &mut buffer[got..], offset + got as u64).unwrap();
            if n == 0 {
                break;
            }
            got += n;
        }
        println!(
            "{} {} -> {} bytes: \"{}\"",
            offset,
            length,
            got,
            String::from_utf8_lossy(&buffer[..got])
        );
    }
    drop(file);
    fs::remove_dir_all(&dir).unwrap();
}
