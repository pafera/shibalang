use std::time::Instant;
fn main() {
    let b = std::fs::read(std::env::args().nth(1).unwrap()).unwrap();
    let t = Instant::now();
    let im = image::load_from_memory(&b).unwrap();
    println!("png decode: {:.3} s", t.elapsed().as_secs_f64());
    let mut d = Vec::new();
    for y in 0..2000u32 { for x in 0..4000u32 { for c in 0..3u32 { d.push(((x * 5 + y * 3 + c * 41) & 255) as u8) } } }
    let im = image::DynamicImage::ImageRgb8(image::RgbImage::from_raw(4000, 2000, d).unwrap());
    let t = Instant::now();
    let o = im.resize(1568, 1568, image::imageops::FilterType::Triangle);
    println!("resize: {:.3} s {}x{}", t.elapsed().as_secs_f64(), o.width(), o.height());
}
