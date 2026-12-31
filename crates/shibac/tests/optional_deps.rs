//! Optional dependencies: off unless a feature turns them on, as in Cargo.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const D: &str =
    "b = { path = \"../b\", optional = true }\nleaf = { path = \"../leaf\", optional = true }\n";

/// Each package as the rest of its manifest and its source, in Rust and in shiba.
const FEATURES: [&str; 3] = [
    "[features]\nfull = [\"b/loud\", \"mid/leaf\"]\nweak = [\"b?/loud\"]\nonly = [\"dep:leaf\"]\n",
    "[features]\ncc = [\"leaf?/f\"]\n",
    "[features]\ndefault = [\"d\"]\nd = []\nloud = []\n",
];

const MID: &str = "leaf = { path = \"../leaf\", optional = true }\n";

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn shibac(dir: &Path, args: &[&str]) -> (i32, String) {
    let output = (crate::shibac_build_cmd()
        .current_dir(dir)
        .args(args)
        .output())
    .expect("run shibac");
    (output.status.code().unwrap_or(-1), text(&output))
}

/// Run `args` in `dir/app`, which must succeed.
fn ok(dir: &TempDir, args: &[&str]) -> String {
    let (code, text) = shibac(&dir.path().join("app"), args);
    assert_eq!(code, 0, "{args:?}: {text}");
    text
}

fn lock(dir: &TempDir) -> String {
    fs::read_to_string(dir.path().join("app/shiba.lock")).expect("shiba.lock")
}

fn app(dir: &TempDir, rest: &str) {
    let head = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n";
    write(dir.path(), "app/shiba.toml", &format!("{head}{rest}"));
}

/// One project as a Cargo and as a shiba one.
fn both() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let mid = "mid = { path = \"../mid\", features = [\"cc\"] }\n";
    for (name, deps, features, body) in [
        ("app", format!("{mid}{D}"), FEATURES[0], ""),
        (
            "mid",
            MID.to_string(),
            FEATURES[1],
            "(cfg!(feature = \"leaf\"), cfg!(feature = \"cc\"))",
        ),
        (
            "b",
            String::new(),
            FEATURES[2],
            "(cfg!(feature = \"d\"), cfg!(feature = \"loud\"))",
        ),
        (
            "leaf",
            String::new(),
            "[features]\nf = []\n",
            "(cfg!(feature = \"f\"), true)",
        ),
    ] {
        let head = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n");
        let rest = format!("\n[dependencies]\n{deps}\n{features}");
        write(
            dir.path(),
            &format!("{name}/shiba.toml"),
            &format!("{head}{rest}"),
        );
        let cargo = format!("{head}edition = \"2021\"\n{rest}");
        write(dir.path(), &format!("{name}/Cargo.toml"), &cargo);
        if !body.is_empty() {
            let code = format!("pub fn on() -> (bool, bool) {{\n    {body}\n}}\n");
            write(dir.path(), &format!("{name}/src/lib.rs"), &code);
            write(dir.path(), &format!("{name}/src/lib.shiba"), &code);
        }
    }
    let line = |feature: &str, what: &str, bang: &str, end: &str| {
        format!("    #[cfg(feature = \"{feature}\")]\n    println{bang}(\"{feature} {{:?}}\", {what}){end}\n")
    };
    for (file, bang, end) in [("main.rs", "!", ";"), ("main.shiba", "", "")] {
        let lines = [
            format!("    println{bang}(\"mid {{:?}}\", mid::on()){end}\n"),
            line("b", "b::on()", bang, end),
            line("full", "b::on()", bang, end),
            line("weak", "1", bang, end),
            line("only", "leaf::on()", bang, end),
        ];
        let code = format!("fn main() {{\n{}}}\n", lines.concat());
        write(dir.path(), &format!("app/src/{file}"), &code);
    }
    dir
}

#[test]
fn features_do_what_cargo_does() {
    let dir = both();
    let root = dir.path().join("app");
    let target = dir.path().join("cargo-target");
    let mut first = String::new();
    for features in [
        "",
        "b",
        "full",
        "weak",
        "weak,b",
        "only",
        "only,full,weak",
        "",
    ] {
        let mut args = vec!["run"];
        if !features.is_empty() {
            args.extend(["--features", features]);
        }
        let rust = Command::new("cargo")
            .current_dir(&root)
            .env("CARGO_TARGET_DIR", &target)
            .args(&args)
            .args(["--quiet", "--offline"])
            .output()
            .expect("run cargo");
        assert!(rust.status.success(), "{features}: {}", text(&rust));
        let rust = String::from_utf8_lossy(&rust.stdout).into_owned();
        // Beside the program's lines there is only a note on spellings.
        let said: String = (ok(&dir, &args).lines())
            .filter(|line| !line.starts_with("note: "))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_eq!(said, rust, "[{features}]");
        // The lock file does not depend on the features.
        if first.is_empty() {
            first = lock(&dir);
        }
        assert_eq!(lock(&dir), first, "[{features}]");
        args[0] = "check";
        args.push("--locked");
        ok(&dir, &args);
    }
    for name in ["mid", "b", "leaf"] {
        assert!(first.contains(&format!("name = \"{name}\"")), "{first}");
    }
    let (code, said) = shibac(&root, &["check", "--features", "leaf"]);
    assert_eq!(code, 2, "{said}");
    let wanted =
        "`leaf` is not a feature of `app`: `[features]` defines b, full, only, weak; the feature \
         `only` turns that dependency on";
    assert!(said.contains(wanted), "{said}");
}

/// A dependency with a C library and a build script, that says so when it is built.
fn native(dir: &TempDir) {
    write(
        dir.path(),
        "b/shiba.toml",
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies.c]\n\
         three = { header = \"csrc/three.h\", sources = [\"csrc/three.c\"] }\n",
    );
    write(dir.path(), "b/csrc/three.h", "int three(void);\n");
    write(
        dir.path(),
        "b/csrc/three.c",
        "#include \"three.h\"\nint three(void) { return 3; }\n",
    );
    write(
        dir.path(),
        "b/src/lib.shiba",
        "import c \"csrc/three.h\"\n\npub fn b() -> i32 {\n    unsafe { three::three() }\n}\n",
    );
    write(
        dir.path(),
        "b/build.shiba",
        "fn main() {\n    println(\"shiba:link-search=.\")\n}\n",
    );
}

/// What is off is not read, built, run or linked, in `test` and `build` too, and a change of
/// the features between two builds is seen.
#[test]
fn a_dependency_that_is_off_is_not_built() {
    let dir = tempfile::tempdir().expect("tempdir");
    native(&dir);
    let entry = "[dependencies]\nb = { path = \"../b\", optional = true }\n";
    app(&dir, entry);
    write(
        dir.path(),
        "app/src/main.shiba",
        "#[cfg(feature = \"b\")]\nfn n() -> i32 {\n    b::b()\n}\n\n\
         #[cfg(not(feature = \"b\"))]\nfn n() -> i32 {\n    0\n}\n\n\
         fn main() {\n    println(\"n={}\", n())\n}\n\n\
         #[test]\nfn is_known() {\n    assert(n() == 0 || n() == 3)\n}\n",
    );
    let scripts = dir.path().join("app/target/shiba/debug/.build");
    // Broken code, which only a build with the feature sees.
    write(dir.path(), "b/src/bad.shiba", "fn bad( {\n");
    assert!(ok(&dir, &["run"]).starts_with("n=0\n"));
    ok(&dir, &["build"]);
    ok(&dir, &["test"]);
    assert!(!scripts.exists());
    let (code, _) = shibac(&dir.path().join("app"), &["check", "--features", "b"]);
    assert_eq!(code, 1);
    fs::remove_file(dir.path().join("b/src/bad.shiba")).expect("remove");
    ok(&dir, &["check"]);
    let first = lock(&dir);
    for _ in 0..2 {
        let on = ["run", "--features", "b"];
        assert!(ok(&dir, &on).starts_with("n=3\n"));
        assert!(ok(&dir, &["run"]).starts_with("n=0\n"));
        // Only the manifest changes, to and fro.
        app(&dir, &format!("{entry}[features]\ndefault = [\"b\"]\n"));
        assert!(ok(&dir, &["run"]).starts_with("n=3\n"));
        assert!(ok(&dir, &["run", "--no-default-features"]).starts_with("n=0\n"));
        app(&dir, entry);
        assert!(ok(&dir, &["run"]).starts_with("n=0\n"));
    }
    assert!(scripts.exists());
    assert_eq!(lock(&dir), first);
    let tree = ok(&dir, &["tree"]);
    assert!(!tree.contains("b v0.1.0"), "{tree}");
    let tree = ok(&dir, &["tree", "--features", "b"]);
    assert!(tree.contains("b v0.1.0"), "{tree}");
}

/// The error names the feature, in the package itself and in one it uses.
#[test]
fn a_name_of_a_dependency_that_is_off_says_what_turns_it_on() {
    let dir = tempfile::tempdir().expect("tempdir");
    for name in ["b", "mid"] {
        let head = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n");
        write(dir.path(), &format!("{name}/shiba.toml"), &head);
    }
    write(dir.path(), "b/src/lib.shiba", "pub fn b() {}\n");
    write(
        dir.path(),
        "mid/src/lib.shiba",
        "pub fn mid() {\n    b::b()\n}\n",
    );
    let entry = "[dependencies]\nb = { path = \"../b\", optional = true }\n";
    for (code, feature) in [
        ("fn main() {\n    b::b()\n}\n", "x"),
        ("use b::b\n\nfn main() {\n    b()\n}\n", "x"),
        ("use b::*\n\nfn main() {}\n", "x"),
        ("fn main() {\n    b::b()\n}\n", "b"),
    ] {
        let features = format!("[features]\n{feature} = [\"dep:b\"]\n");
        app(&dir, &format!("{entry}{features}"));
        write(dir.path(), "app/src/main.shiba", code);
        let (status, said) = shibac(&dir.path().join("app"), &["check"]);
        assert_eq!(status, 1, "{said}");
        let wanted = format!(
            "`b` is an optional dependency of `app` that is off: the feature `{feature}` turns it on; \
             build with `--features {feature}`"
        );
        assert!(said.contains(&wanted), "{said}");
        ok(&dir, &["check", "--features", feature]);
    }
    // `mid` has its own entry, though `app` has `b` on.
    write(
        dir.path(),
        "mid/shiba.toml",
        &format!("[package]\nname = \"mid\"\nversion = \"0.1.0\"\n{entry}"),
    );
    let deps = "[dependencies]\nb = { path = \"../b\" }\nmid = { path = \"../mid\"";
    write(
        dir.path(),
        "app/src/main.shiba",
        "fn main() {\n    b::b()\n    mid::mid()\n}\n",
    );
    app(&dir, &format!("{deps} }}\n"));
    let (status, said) = shibac(&dir.path().join("app"), &["check"]);
    assert_eq!(status, 1, "{said}");
    let wanted =
        "`b` is an optional dependency of `mid` that is off: the feature `b` turns it on\"";
    assert!(said.contains(wanted), "{said}");
    app(&dir, &format!("{deps}, features = [\"b\"] }}\n"));
    ok(&dir, &["check"]);
}

/// A dev-dependency of the same name is there without the feature, as in Cargo's tests.
#[test]
fn a_dev_dependency_of_the_same_name_is_always_on() {
    let dir = tempfile::tempdir().expect("tempdir");
    native(&dir);
    app(
        &dir,
        "[dependencies]\nb = { path = \"../b\", optional = true }\n\n\
         [dev-dependencies]\nb = { path = \"../b\" }\n",
    );
    write(
        dir.path(),
        "app/src/main.shiba",
        "fn main() {}\n\n#[test]\nfn there() {\n    assert_eq(b::b(), 3)\n    \
         assert(!cfg!(feature = \"b\"))\n}\n",
    );
    let said = ok(&dir, &["test"]);
    assert!(said.contains("1 passed"), "{said}");
}

#[test]
fn add_and_remove_know_optional_dependencies() {
    let dir = tempfile::tempdir().expect("tempdir");
    app(&dir, "");
    write(dir.path(), "app/src/main.shiba", "fn main() {}\n");
    write(
        dir.path(),
        "b/shiba.toml",
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n",
    );
    write(dir.path(), "b/src/lib.shiba", "pub fn b() {}\n");
    let manifest = || fs::read_to_string(dir.path().join("app/shiba.toml")).expect("manifest");
    let entry = "b = { path = \"../b\", optional = true }";
    ok(&dir, &["add", "b", "--path", "../b", "--optional"]);
    assert!(manifest().contains(entry), "{}", manifest());
    ok(&dir, &["add", "b", "--path", "../b"]);
    assert!(manifest().contains(entry), "{}", manifest());
    assert!(lock(&dir).contains("name = \"b\""));
    let text = manifest() + "\n[features]\nx = [\"dep:b\"]\n";
    write(dir.path(), "app/shiba.toml", &text);
    ok(&dir, &["remove", "b"]);
    assert!(manifest().contains("x = []"), "{}", manifest());
}

/// From a registry and from git: the same lock file and the same choice.
#[test]
fn registry_and_git_dependencies_can_be_optional() {
    let dir = tempfile::tempdir().expect("tempdir");
    let registry = format!("file://{}", dir.path().join("registry").display());
    let run = |at: &str, args: &[&str]| {
        let output = crate::shibac_cmd()
            .current_dir(dir.path().join(at))
            .env("SHIBA_REGISTRY", &registry)
            .env("SHIBA_HOME", dir.path().join("home"))
            .args(args)
            .output()
            .expect("run shibac");
        (output.status.success(), text(&output))
    };
    let ok = |at: &str, args: &[&str]| {
        let (good, said) = run(at, args);
        assert!(good, "{at} {args:?}: {said}");
        said
    };
    for (name, rest) in [
        ("low", ""),
        ("never", ""),
        (
            "reg",
            "\n[dependencies]\nlow = { version = \"0.1\", optional = true }\n\
             never = { version = \"0.1\", optional = true }\n",
        ),
        ("gitted", ""),
    ] {
        let head = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n{rest}");
        write(dir.path(), &format!("{name}/shiba.toml"), &head);
        let code = "pub fn on() -> bool {\n    cfg!(feature = \"low\")\n}\n";
        write(dir.path(), &format!("{name}/src/lib.shiba"), code);
        if name != "gitted" {
            ok(name, &["publish"]);
        }
    }
    for args in [
        &["init", "-q"][..],
        &["add", "."],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "t",
        ],
    ] {
        let git = Command::new("git")
            .current_dir(dir.path().join("gitted"))
            .args(args)
            .status()
            .expect("run git");
        assert!(git.success());
    }
    // `file:///C:/x` on Windows.
    let path = crate::toml_path(&dir.path().join("gitted"));
    let url = format!("file:///{}", path.trim_start_matches('/'));
    app(
        &dir,
        &format!(
            "[dependencies]\nreg = {{ version = \"0.1\", optional = true }}\n\
             gitted = {{ git = \"{url}\", optional = true }}\n\n[features]\nx = [\"reg/low\"]\n"
        ),
    );
    write(
        dir.path(),
        "app/src/main.shiba",
        "fn main() {\n    #[cfg(feature = \"reg\")]\n    println(\"reg {}\", reg::on())\n    \
         #[cfg(feature = \"gitted\")]\n    println(\"gitted {}\", gitted::on())\n    \
         println(\"end\")\n}\n",
    );
    assert!(ok("app", &["run"]).starts_with("end\n"));
    let first = lock(&dir);
    for (name, is_there) in [
        ("reg", true),
        ("low", true),
        ("gitted", true),
        ("never", false),
    ] {
        let line = format!("name = \"{name}\"");
        assert_eq!(first.contains(&line), is_there, "{name}: {first}");
    }
    for (features, wanted) in [
        ("reg", "reg false\nend\n"),
        ("x", "reg true\nend\n"),
        ("gitted", "gitted false\nend\n"),
    ] {
        let said = ok("app", &["run", "--locked", "--features", features]);
        assert!(said.starts_with(wanted), "{features}: {said}");
    }
    ok("app", &["update"]);
    assert_eq!(lock(&dir), first);
}

/// What is said of a dependency that is off can be done, also for `default` and `?`.
#[test]
fn the_advice_for_a_dependency_that_is_off_works() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "b/shiba.toml",
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[features]\nloud = []\n",
    );
    write(dir.path(), "b/src/lib.shiba", "pub fn b() {}\n");
    let entry = "[dependencies]\nb = { path = \"../b\", optional = true }\n";
    let root = dir.path().join("app");
    let on = "fn main() {\n    #[cfg(feature = \"default\")]\n    b::b()\n    \
              println(\"{}\", cfg(feature = \"default\"))\n}\n";
    app(
        &dir,
        &format!("{entry}\n[features]\ndefault = [\"dep:b\"]\n"),
    );
    write(dir.path(), "app/src/main.shiba", on);
    assert!(ok(&dir, &["run"]).starts_with("true\n"));
    let off = ["run", "--no-default-features"];
    assert!(ok(&dir, &off).starts_with("false\n"));
    write(
        dir.path(),
        "app/src/main.shiba",
        "fn main() {\n    b::b()\n}\n",
    );
    let (code, said) = shibac(&root, &["check", "--no-default-features"]);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("the feature `default` turns it on"), "{said}");
    ok(
        &dir,
        &["check", "--no-default-features", "--features", "default"],
    );
    let (code, said) = shibac(&root, &["api", "b", "--no-default-features"]);
    assert_eq!(code, 2, "{said}");
    let wanted = "`b` is an optional dependency of `app` that is off";
    assert!(said.contains(wanted), "{said}");
    ok(&dir, &["api", "b"]);
    // Nothing turns it on, which Cargo takes too.
    app(
        &dir,
        &format!("{entry}\n[features]\nb = []\nx = [\"b?/loud\"]\n"),
    );
    let (code, said) = shibac(&root, &["check", "--features", "b,x"]);
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("that no feature turns on: add `dep:b` to a list"));
    assert!(!said.contains("build with"), "{said}");
}
