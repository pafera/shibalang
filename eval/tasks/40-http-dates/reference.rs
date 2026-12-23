use std::io::{self, BufRead};

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn days_in_month(year: i64, month: i64) -> i64 {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    match month {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

// Days since 1970-01-01 of a civil date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

fn number(text: &str, width: usize) -> Option<i64> {
    if text.len() != width || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

// Unix seconds of a date and time, when it exists.
fn instant(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> Option<i64> {
    if !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    Some(days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + s)
}

fn time_of_day(text: &str) -> Option<(i64, i64, i64)> {
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    Some((number(parts[0], 2)?, number(parts[1], 2)?, number(parts[2], 2)?))
}

fn parse_http(text: &str) -> Option<i64> {
    let words: Vec<&str> = text.split(' ').collect();
    if words.len() != 6 || words[5] != "GMT" || words[0].len() != 4 || !words[0].ends_with(',') {
        return None;
    }
    if !DAYS.contains(&&words[0][..3]) {
        return None;
    }
    let month = MONTHS.iter().position(|m| *m == words[2])? as i64 + 1;
    let (h, mi, s) = time_of_day(words[4])?;
    instant(number(words[3], 4)?, month, number(words[1], 2)?, h, mi, s)
}

fn parse_rfc3339(text: &str) -> Option<i64> {
    if text.len() < 20 || !text.is_ascii() || &text[10..11] != "T" {
        return None;
    }
    let date: Vec<&str> = text[..10].split('-').collect();
    if date.len() != 3 {
        return None;
    }
    let (h, mi, s) = time_of_day(&text[11..19])?;
    let zone = &text[19..];
    let offset = if zone == "Z" {
        0
    } else {
        let sign = match &zone[..1] {
            "+" => 1,
            "-" => -1,
            _ => return None,
        };
        let (oh, om) = zone[1..].split_once(':')?;
        let (oh, om) = (number(oh, 2)?, number(om, 2)?);
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    };
    let local = instant(number(date[0], 4)?, number(date[1], 2)?, number(date[2], 2)?, h, mi, s)?;
    Some(local - offset)
}

fn to_rfc3339(t: i64) -> String {
    let (y, mo, d) = civil_from_days(t.div_euclid(86400));
    let rest = t.rem_euclid(86400);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y,
        mo,
        d,
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

fn to_http(t: i64) -> String {
    let days = t.div_euclid(86400);
    let (y, mo, d) = civil_from_days(days);
    let rest = t.rem_euclid(86400);
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        DAYS[(days + 3).rem_euclid(7) as usize],
        d,
        MONTHS[(mo - 1) as usize],
        y,
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

fn main() {
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        if text.is_empty() {
            continue;
        }
        let result = match text.split_once(' ') {
            Some(("http", rest)) => parse_http(rest).map(to_rfc3339),
            Some(("rfc3339", rest)) => parse_rfc3339(rest).map(to_http),
            _ => None,
        };
        println!("{}", result.unwrap_or_else(|| String::from("error")));
    }
}
