use std::io::{self, BufRead, Write};
use std::process::{Command, Stdio};

fn main() {
    let mut data: Vec<u8> = Vec::new();
    let mut number = 0;
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        let words: Vec<&str> = text.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        number += 1;
        let mut child = Command::new(words[0])
            .args(&words[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(&data).unwrap();
        drop(input);
        let output = child.wait_with_output().unwrap();
        println!(
            "stage {}: {} exit {}",
            number,
            words[0],
            output.status.code().unwrap()
        );
        data = output.stdout;
    }
    println!("output:");
    for line in String::from_utf8_lossy(&data).lines() {
        println!("> {}", line);
    }
}
