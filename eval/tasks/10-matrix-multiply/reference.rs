use std::io::Read;

struct Matrix {
    rows: usize,
    cols: usize,
    data: Vec<i64>,
}

fn read_matrix(tokens: &mut impl Iterator<Item = i64>) -> Option<Matrix> {
    let rows = tokens.next()? as usize;
    let cols = tokens.next()? as usize;
    let data: Vec<i64> = tokens.take(rows * cols).collect();
    Some(Matrix { rows, cols, data })
}

fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    let mut data = vec![0; a.rows * b.cols];
    for i in 0..a.rows {
        for j in 0..b.cols {
            let mut sum = 0;
            for k in 0..a.cols {
                sum += a.data[i * a.cols + k] * b.data[k * b.cols + j];
            }
            data[i * b.cols + j] = sum;
        }
    }
    Matrix { rows: a.rows, cols: b.cols, data }
}

fn main() {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).unwrap();
    let mut tokens = text.split_whitespace().map(|t| t.parse::<i64>().unwrap());
    while let Some(a) = read_matrix(&mut tokens) {
        let b = read_matrix(&mut tokens).unwrap();
        if a.cols != b.rows {
            println!("mismatch {} x {} * {} x {}", a.rows, a.cols, b.rows, b.cols);
            continue;
        }
        let p = multiply(&a, &b);
        println!("{} x {}", p.rows, p.cols);
        for row in p.data.chunks(p.cols) {
            let cells: Vec<String> = row.iter().map(|v| v.to_string()).collect();
            println!("{}", cells.join(" "));
        }
    }
}
