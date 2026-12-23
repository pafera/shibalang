//! Files are lexed and parsed on several threads; the report must not depend
//! on which one finishes first.

use std::fs;

use shiba_driver::{Emit, Options, PackageSource, Session};

fn render(dir: &std::path::Path) -> String {
    let package = PackageSource::load("fixture", dir).expect("load the fixture");
    let mut session = Session::new(Options {
        root: dir.to_path_buf(),
        out_dir: dir.join("out"),
        emit: Emit::Check,
        ..Options::default()
    });
    let _ = session.compile_package(&package);
    session.render_diagnostics()
}

#[test]
fn parse_errors_come_out_in_file_order() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(src.join("main.shiba"), "fn main() {\n    return\n}\n").expect("write");
    for index in 0..60 {
        let text = format!("fn f{index}() {{\n    let = {index}\n}}\n");
        fs::write(src.join(format!("m{index:02}.shiba")), text).expect("write");
    }
    let first = render(dir.path());
    assert!(
        first.contains("m00.shiba") && first.contains("m59.shiba"),
        "{first}"
    );
    let mut last = 0;
    for index in 0..60 {
        let at = first
            .find(&format!("m{index:02}.shiba"))
            .unwrap_or_else(|| panic!("m{index:02} is reported:\n{first}"));
        assert!(at >= last, "m{index:02} is out of order");
        last = at;
    }
    for _ in 0..5 {
        assert_eq!(render(dir.path()), first);
    }
}
