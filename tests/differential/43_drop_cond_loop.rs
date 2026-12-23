struct D(i32);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
impl D {
    fn val(&self) -> i32 {
        self.0
    }
}
fn main() {
    let mut i = 0;
    while D(i).val() < 3 {
        println!("body {}", i);
        i += 1;
    }
    if D(10).val() == 10 {
        println!("then");
    } else if D(11).val() == 11 {
        println!("elif");
    }
    if D(12).val() == 0 {
        println!("no");
    } else if D(13).val() == 13 {
        println!("elif 13");
    } else {
        println!("no");
    }
    let r = if D(14).val() > 0 { D(15).val() } else { 0 };
    println!("r {}", r);
    println!("done");
}
