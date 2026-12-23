// `[T; _]` infers the length from the initializer.
fn main() {
    let a: [u8; _] = [1, 2, 3];
    let grid: [[u8; _]; 2] = [[1, 2], [3, 4]];
    let deep: [[u8; _]; _] = [[1, 2, 3], [4, 5, 6]];
    let r: [i32; _] = [7; 4];
    println!("{} {} {}", a.len(), grid.len(), grid[0].len());
    println!("{} {}", deep.len(), deep[1].len());
    println!("{} {}", r.len(), r[3]);
}
