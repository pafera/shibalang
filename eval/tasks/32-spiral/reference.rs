use std::io::{self, BufRead};

fn main() {
    let mut text: Vec<String> = Vec::new();
    for line in io::stdin().lock().lines() {
        text.push(line.unwrap());
    }
    let header: Vec<&str> = text[0].split_whitespace().collect();
    let rows = header[0].parse::<usize>().unwrap();
    let cols = header[1].parse::<usize>().unwrap();
    let mut grid: Vec<Vec<i64>> = Vec::new();
    for r in 1..rows + 1 {
        let fields: Vec<&str> = text[r].split_whitespace().collect();
        let mut row: Vec<i64> = Vec::new();
        for c in 0..cols {
            row.push(fields[c].parse::<i64>().unwrap());
        }
        grid.push(row);
    }
    let (mut top, mut bottom, mut left, mut right) = (0, rows, 0, cols);
    let mut out: Vec<String> = Vec::new();
    while top < bottom && left < right {
        for c in left..right {
            out.push(grid[top][c].to_string());
        }
        top += 1;
        for r in top..bottom {
            out.push(grid[r][right - 1].to_string());
        }
        right -= 1;
        if top < bottom {
            let mut c = right;
            while c > left {
                c -= 1;
                out.push(grid[bottom - 1][c].to_string());
            }
            bottom -= 1;
        }
        if left < right {
            let mut r = bottom;
            while r > top {
                r -= 1;
                out.push(grid[r][left].to_string());
            }
            left += 1;
        }
    }
    println!("{}", out.join(" "));
}
