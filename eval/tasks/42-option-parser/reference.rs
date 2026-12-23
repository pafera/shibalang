use std::io::{self, BufRead};

struct Entry {
    start: i64,
    end: Option<i64>,
    label: Option<String>,
}

fn parse_time(text: &str) -> Option<i64> {
    let (hours, minutes) = text.split_once(':')?;
    if hours.is_empty() || hours.len() > 2 || minutes.len() != 2 {
        return None;
    }
    if !hours.bytes().all(|b| b.is_ascii_digit()) || !minutes.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let h: i64 = hours.parse().ok()?;
    let m: i64 = minutes.parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    Some(h * 60 + m)
}

fn parse_entry(line: &str) -> Option<Entry> {
    let (times, rest) = match line.split_once(' ') {
        Some((times, rest)) => (times, rest.trim()),
        None => (line, ""),
    };
    let (start, end) = match times.split_once('-') {
        Some((start, end)) => (parse_time(start)?, Some(parse_time(end)?)),
        None => (parse_time(times)?, None),
    };
    if let Some(end) = end {
        if end <= start {
            return None;
        }
    }
    let label = if rest.is_empty() {
        None
    } else {
        Some(rest.to_string())
    };
    Some(Entry { start, end, label })
}

fn main() {
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        if text.trim().is_empty() {
            continue;
        }
        let Some(entry) = parse_entry(&text) else {
            println!("invalid: {}", text);
            continue;
        };
        let end = match entry.end {
            Some(end) => end.to_string(),
            None => "-".to_string(),
        };
        let label = entry.label.as_deref().unwrap_or("-");
        print!("{} {} {}", entry.start, end, label);
        if let Some(end) = entry.end {
            print!(" ({} min)", end - entry.start);
        }
        println!();
    }
}
