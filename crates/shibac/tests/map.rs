//! `shibac map`: the bounded project index an agent reads first.

use std::fs;
use std::path::Path;

fn shibac(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run shibac");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn package() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src/util")).expect("src");
    fs::write(
        dir.path().join("src/main.shiba"),
        "use pkg::util::twice\n\nfn main() {\n    println(\"{}\", twice(2))\n}\n\n\
         #[test]\nfn twice_works() {\n    assert(twice(2) == 4, \"twice\")\n}\n",
    )
    .expect("main");
    fs::write(
        dir.path().join("src/util/mod.shiba"),
        "pub fn twice(n: i32) -> i32 {\n    n * 2\n}\n\nfn hidden() {\n}\n",
    )
    .expect("util");
    dir
}

#[test]
fn the_map_names_every_module_and_its_public_items() {
    let dir = package();
    let (code, out, err) = shibac(dir.path(), &["map"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("app 0.1.0"), "{out}");
    assert!(out.contains("crate  ("), "{out}");
    assert!(out.contains("util  ("), "{out}");
    assert!(out.contains("fn twice(n: i32) -> i32"), "{out}");
    assert!(
        !out.contains("fn hidden("),
        "a private item is not listed: {out}"
    );
    assert!(out.contains("1 tests"), "{out}");
}

/// A package over the 16 KiB bound: the default `map` truncates, but
/// `--all` lists every module and `<pattern>` filters before the bound,
/// so a search reaches the late modules too.
#[test]
fn the_map_all_and_pattern_reach_every_module() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"big\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(dir.path().join("src/main.shiba"), "fn main() {}\n").expect("main");
    for index in 0..40 {
        let mut body = String::new();
        for item in 0..20 {
            body.push_str(&format!(
                "pub fn f{index}_{item}() -> i32 {{\n    {index}\n}}\n"
            ));
        }
        body.push_str(&format!(
            "pub fn provider_{index}() -> i32 {{\n    {index}\n}}\n"
        ));
        fs::write(dir.path().join(format!("src/m{index:02}.shiba")), body).expect("module");
    }
    let (code, out, err) = shibac(dir.path(), &["map"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("(truncated"),
        "the default map is bounded: {out}"
    );
    let (code, all, err) = shibac(dir.path(), &["map", "--all"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        !all.contains("(truncated"),
        "--all is not truncated: {}",
        &all[..200.min(all.len())]
    );
    assert!(all.len() > 16_384, "--all exceeds the bound: {}", all.len());
    assert!(
        all.contains("provider_39"),
        "the last module is listed: {all}"
    );
    assert!(
        all.contains("m39  ("),
        "every module has its heading: {all}"
    );
    let (code, found, err) = shibac(dir.path(), &["map", "provider_39"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        found.contains("provider_39"),
        "the pattern finds it: {found}"
    );
    assert!(
        !found.contains("provider_01()"),
        "the pattern filters: {found}"
    );
    assert!(
        !found.contains("(truncated"),
        "a filtered map is not truncated: {found}"
    );
}

#[test]
fn the_map_json_is_bounded_and_structured() {
    let dir = package();
    let (code, out, err) = shibac(dir.path(), &["map", "--json"]);
    assert_eq!(code, 0, "{err}");
    let value: serde_json::Value = serde_json::from_str(out.trim()).expect("one object");
    assert_eq!(value["data"]["package"], "app");
    let modules = value["data"]["modules"].as_array().expect("modules");
    assert_eq!(modules.len(), 2, "{out}");
    let util = modules
        .iter()
        .find(|module| module["module"] == "util")
        .expect("util");
    assert_eq!(util["item_count"].as_u64(), Some(1), "{util}");
    let main = modules
        .iter()
        .find(|module| module["module"] == "crate")
        .expect("crate");
    assert_eq!(main["tests"].as_u64(), Some(1), "{main}");
    assert!(
        out.len() < 16_384 + 4_096,
        "the map is bounded: {}",
        out.len()
    );
}
