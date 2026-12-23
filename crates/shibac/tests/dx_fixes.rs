//! Every Certain fix leaves canonically formatted code: after `fix`, `fmt --check` passes.

use std::fs;
use std::path::Path;

const CASES: &[(&str, &str)] = &[
    (
        "E0720",
        "struct P {\n    a: i32\n    b: i32\n}\n\nfn main() {\n    let p = P {\n        a: 1,\n    }\n}\n",
    ),
    (
        "E0330",
        "enum E {\n    A\n    B\n    C\n}\n\nfn f(e: E, ok: bool) {\n    if ok {\n        match e {\n            E::A => {}\n        }\n    }\n}\n\nfn main() {}\n",
    ),
    (
        "E0330 top level",
        "enum E {\n    A\n    B\n}\n\nfn main() {\n    let e = E::A\n    match e {\n        E::A => {}\n    }\n}\n",
    ),
    (
        "E0808",
        "fn main() {\n    let x = 1\n    x = 2\n}\n",
    ),
    (
        "E0310",
        "fn main() {\n    let a = true\n    let b = a && a || a\n}\n",
    ),
    (
        "E0704",
        "struct R { r: &i32 }\n\nfn main() {}\n",
    ),
    (
        "W0006 inline bound",
        "fn id<T: Copy>(value: T) -> T {\n    value\n}\n\nstruct Plain<T> { value: T }\n\nimpl<T: Ord> Plain<T> {\n    fn bigger(&self, other: &Plain<T>) -> bool {\n        return self.value > other.value\n    }\n}\n\nfn main() {\n    let a = id(1)\n    let p = Plain { value: a }\n}\n",
    ),
    (
        "E0706",
        "fn pick(a: &i32, b: &i32) -> &i32 {\n    a\n}\n\nfn main() {}\n",
    ),
    (
        "E0409 std import",
        "fn main() {\n    let r = Rc::new(1)\n    println(\"{}\", *r)\n}\n",
    ),
];

fn run(dir: &std::path::Path, args: &[&str]) -> (i32, String) {
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run shibac");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.code().unwrap_or(-1), text)
}

#[test]
fn certain_fixes_are_canonical() {
    let mut failures = Vec::new();
    for (name, source) in CASES {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        fs::create_dir_all(dir.join("src")).expect("src");
        fs::write(
            dir.join("shiba.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .expect("manifest");
        let main = dir.join("src/main.shiba");
        fs::write(&main, source).expect("main");
        run(dir, &["fix"]);
        let fixed = fs::read_to_string(&main).expect("read");
        if fixed == *source {
            failures.push(format!("{name}: no fix was applied"));
            continue;
        }
        let (code, text) = run(dir, &["fmt", "--check"]);
        if code != 0 {
            failures.push(format!(
                "{name}: fixed code is not canonical:\n{fixed}\n{text}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `fix --strict` must not replace a file that failed to parse with the
/// formatting of its partial AST.
#[test]
fn strict_fix_leaves_an_unparsed_file_alone() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    let source = "fn helper() -> i64 {\n    let x = (1 +\n    x\n}\n\nfn main() {\n    println(\"{}\", helper())\n}\n";
    let main = dir.join("src/main.shiba");
    fs::write(&main, source).expect("main");
    run(dir, &["fix", "--strict"]);
    assert_eq!(fs::read_to_string(&main).expect("read"), source);
    let (_, text) = run(dir, &["check"]);
    assert!(
        !text.contains("E0409"),
        "a cascade from the broken item:\n{text}"
    );
}

/// The program's own lines of `shibac run` stdout (not JSON diagnostics).
fn run_stdout(dir: &std::path::Path) -> String {
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .arg("run")
        .output()
        .expect("run shibac");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.starts_with("{\"code\""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `fix` imports the std item an unresolved name matches, and the
/// program runs.
#[test]
fn std_import_fix_runs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    let source = "fn main() {\n    let r = Rc::new(7)\n    println(\"{}\", *r)\n}\n";
    fs::write(dir.join("src/main.shiba"), source).expect("main");
    run(dir, &["fix"]);
    let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    assert!(fixed.starts_with("use std::rc::Rc\n"), "{fixed}");
    assert_eq!(run_stdout(dir).trim(), "7");
}

/// Rewrites splice source text; `fix` output still passes
/// `fmt --check` and runs the same.
#[test]
fn rewrites_are_canonical_and_run_the_same() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    let source = concat!(
        "use std::option::Option\n",
        "\n",
        "fn pick(o: Option<i32>, p: Option<i32>) -> i32 {\n",
        "    if let Some(x) = o {\n",
        "        if let Some(y) = p {\n",
        "            return x + y\n",
        "        }\n",
        "        return x\n",
        "    } else if let Some(y) = p {\n",
        "        return y\n",
        "    } else {\n",
        "        return 0\n",
        "    }\n",
        "}\n",
        "\n",
        "fn main() {\n",
        "    let mut n = Some(2)\n",
        "    while let Some(k) = n {\n",
        "        println(\"{}\", k)\n",
        "        n = if k > 0 { Some(k - 1) } else { None }\n",
        "    }\n",
        "    let Some(v) = Some(pick(Some(1), Some(2))) else {\n",
        "        return\n",
        "    }\n",
        "    println(\"{} {}\", v, pick(None, Some(4)))\n",
        "    return\n",
        "}\n",
    );
    let main = dir.join("src/main.shiba");
    fs::write(&main, source).expect("main");
    let before = run_stdout(dir);
    run(dir, &["fix"]);
    let fixed = fs::read_to_string(&main).expect("read");
    assert!(!fixed.contains("let Option"), "not rewritten:\n{fixed}");
    let (code, text) = run(dir, &["fmt", "--check"]);
    assert_eq!(code, 0, "fixed code is not canonical:\n{fixed}\n{text}");
    assert_eq!(before, run_stdout(dir));
}

/// A path names the package it sits in, so `shibac fmt dep/src/lib.shiba`
/// formats `dep` even when the command runs from another package.
#[test]
fn fmt_finds_the_package_a_path_sits_in() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    for (name, body) in [
        ("app", "fn main() {}\n"),
        ("dep", "pub fn one() -> i32 {\n    1\n}\n"),
    ] {
        let root = if name == "app" {
            dir.to_path_buf()
        } else {
            dir.join(name)
        };
        fs::create_dir_all(root.join("src")).expect("src");
        fs::write(
            root.join("shiba.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
        )
        .expect("manifest");
        let file = if name == "app" { "main" } else { "lib" };
        fs::write(root.join("src").join(format!("{file}.shiba")), body).expect("source");
    }
    let (code, text) = run(dir, &["fmt", "--check", "dep/src/lib.shiba"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("dep: every file is canonical"), "{text}");
}

/// A spelling warning is one line naming the fix, not one per site.
#[test]
fn formatting_warnings_fold_into_one_line() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    let source = "struct P {\n    a: i32\n    b: i32\n}\n\nfn main() {\n    let a = 1;\n    let b = 2;\n    let p = P { a, b }\n    println(\"{} {}\", p.a, p.b)\n}\n";
    fs::write(dir.join("src/main.shiba"), source).expect("main");
    let (code, text) = run(dir, &["check", "--canonical"]);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("2 spelling warning(s) (W0006); `shibac fix` rewrites them"),
        "{text}"
    );
    assert!(
        !text.contains("canonical source has no semicolon"),
        "one line, not one per site:\n{text}"
    );
}

/// `--all-warnings` lists each folded spelling site.
#[test]
fn all_warnings_lists_each_spelling_site() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    let source = "fn main() {\n    let a = 1;\n    let b = 2;\n    println(\"{} {}\", a, b)\n}\n";
    fs::write(dir.join("src/main.shiba"), source).expect("main");
    let (code, text) = run(dir, &["check", "--canonical", "--no-daemon"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("`--all-warnings` lists them"), "{text}");
    let (code, text) = run(
        dir,
        &["check", "--canonical", "--all-warnings", "--no-daemon"],
    );
    assert_eq!(code, 0, "{text}");
    assert!(!text.contains("spelling warning(s)"), "{text}");
    assert!(text.matches("W0006").count() >= 2, "{text}");
}

/// The folded line names a command that can actually clear the warnings.
/// `bit_operator` comes from the type checker, so `shibac fmt` cannot rewrite
/// it — only `shibac fix` can.
#[test]
fn formatting_warnings_name_a_command_that_clears_them() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2026\"\n",
    )
    .expect("manifest");
    let source = "fn main() {\n    let x: u32 = 5\n    let y = x.bit_and(3).shl(2)\n    println(\"{}\", y)\n}\n";
    fs::write(dir.join("src/main.shiba"), source).expect("main");
    let (code, text) = run(dir, &["check", "--canonical"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("`shibac fix` rewrites them"), "{text}");
    let (code, text) = run(dir, &["fix"]);
    assert_eq!(code, 0, "{text}");
    let (code, text) = run(dir, &["check", "--canonical"]);
    assert_eq!(code, 0, "{text}");
    assert!(!text.contains("spelling warning"), "{text}");
}

/// A package whose `src/main.shiba` is `body`, with `expr` bound to `r`.
fn precedence_package(body: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2026\"\n",
    )
    .expect("manifest");
    fs::write(dir.join("src/main.shiba"), body).expect("main");
    tmp
}

/// A `W0006` `bit_operator` rewrite is fully parenthesised, so the
/// operator around it cannot change what it means. The old rewrite turned
/// `2 * x.bit_and(3)` into `2 * x & 3`, which prints 0 instead of 4, and
/// `x.bit_and(15) as usize` into code that does not compile.
#[test]
fn bit_operator_fix_keeps_precedence() {
    // name, the receiver's type, the expression, the rewrite `fmt` leaves.
    let cases: &[(&str, &str, &str, &str)] = &[
        ("xor", "i32", "x.bit_xor(3) * 2", "(x ^ 3) * 2"),
        ("mul", "i32", "2 * x.bit_and(3)", "2 * (x & 3)"),
        ("neg", "i32", "-x.bit_and(3)", "-(x & 3)"),
        ("cast", "i32", "x.bit_and(15) as usize", "(x & 15) as usize"),
        (
            "chain",
            "u32",
            "x.shl(1).bit_or(1).bit_and(2)",
            "((x << 1) | 1) & 2",
        ),
        (
            "argument",
            "u32",
            "x.shl(x.bit_and(1) + 1)",
            "x << (x & 1) + 1",
        ),
        ("not", "i32", "x.bit_not().abs()", "(!x).abs()"),
        (
            "not receiver",
            "i32",
            "x.bit_not().count_ones() as i32",
            "(!x).count_ones() as i32",
        ),
    ];
    let mut failures = Vec::new();
    for (name, ty, expr, expected) in cases {
        let body = format!(
            "fn main() {{\n    let x: {ty} = 6\n    let r = {expr}\n    println(\"{{}}\", r)\n}}\n"
        );
        let tmp = precedence_package(&body);
        let dir = tmp.path();
        let before = run_stdout(dir);
        let (code, text) = run(dir, &["fix", "--json"]);
        if code != 0 || !text.contains("\"reverted\":false") {
            failures.push(format!("{name}: fix failed:\n{text}"));
            continue;
        }
        let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
        if !fixed.contains(&format!("let r = {expected}")) {
            failures.push(format!("{name}: wanted `{expected}`, got:\n{fixed}"));
            continue;
        }
        let (code, text) = run(dir, &["check"]);
        if code != 0 || text.contains("W0006") {
            failures.push(format!("{name}: check after the fix:\n{text}"));
            continue;
        }
        let after = run_stdout(dir);
        if after != before {
            failures.push(format!("{name}: {before} became {after}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `fmt --stdout` prints what `fmt` would write, and writes nothing.
#[test]
fn fmt_stdout_prints_without_writing() {
    let source = "fn main() {\n        println(\"hi\")\n}\n";
    let tmp = precedence_package(source);
    let dir = tmp.path();
    let main = dir.join("src/main.shiba");
    let (code, printed) = run(dir, &["fmt", "--stdout", "src/main.shiba"]);
    assert_eq!(code, 0, "{printed}");
    assert_eq!(
        fs::read_to_string(&main).expect("read"),
        source,
        "--stdout writes nothing"
    );
    assert_ne!(printed, source, "the preview is the formatted source");
    let (code, text) = run(dir, &["fmt"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(
        fs::read_to_string(&main).expect("read"),
        printed,
        "the preview is what fmt writes"
    );
}

/// `fmt --stdout` needs exactly one path.
#[test]
fn fmt_stdout_needs_one_path() {
    let tmp = precedence_package("fn main() {}\n");
    let (code, text) = run(tmp.path(), &["fmt", "--stdout"]);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("--stdout formats exactly one file"), "{text}");
}

/// Finding 2.5: `fmt --stdout` on a file that does not parse reports the
/// diagnostics on stderr and leaves stdout empty, exiting non-zero.
#[test]
fn fmt_stdout_routes_diagnostics_to_stderr() {
    let output_of = |dir: &Path, args: &[&str]| {
        let out = crate::shibac_cmd()
            .current_dir(dir)
            .args(args)
            .output()
            .expect("run shibac");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let dir = precedence_package("fn main() { let x = }\n");
    let (code, stdout, stderr) = output_of(dir.path(), &["fmt", "--stdout", "src/main.shiba"]);
    assert_eq!(code, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.is_empty(), "diagnostics leaked to stdout: {stdout}");
    assert!(stderr.contains("E0010"), "stderr: {stderr}");
    // `--json` keeps its envelope on stdout by contract.
    let (code, stdout, stderr) =
        output_of(dir.path(), &["--json", "fmt", "--stdout", "src/main.shiba"]);
    assert_eq!(code, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("E0010"), "stdout: {stdout}");
    // A valid file still prints only the formatted source on stdout.
    let dir = precedence_package("fn main() {\n}\n");
    let (code, stdout, stderr) = output_of(dir.path(), &["fmt", "--stdout", "src/main.shiba"]);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert_eq!(stdout, "fn main() {}\n");
    assert!(stderr.is_empty(), "stderr: {stderr}");
}

/// `fix <PATH>` rewrites only the files under the path it was given.
#[test]
fn fix_with_a_path_touches_only_that_file() {
    let tmp = precedence_package(concat!(
        "fn main() {\n",
        "    let x: i32 = 6\n",
        "    println(\"{}\", x.bit_and(3) + b::seven())\n",
        "    return\n",
        "}\n",
    ));
    let dir = tmp.path();
    let main = dir.join("src/main.shiba");
    let b = dir.join("src/b.shiba");
    let before = fs::read_to_string(&main).expect("read");
    fs::write(
        &b,
        "pub fn seven() -> i32 {\n    let x: i32 = 7\n    x.bit_and(7)\n}\n",
    )
    .expect("b");
    let (code, text) = run(dir, &["fix", "src/b.shiba"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(
        fs::read_to_string(&main).expect("read"),
        before,
        "main.shiba is untouched"
    );
    let fixed = fs::read_to_string(&b).expect("read");
    assert!(fixed.contains("    x & 7"), "{fixed}");
}

/// `fix <PATH>` names the package it sits in (as `fmt` does), even when
/// run from another package, and touches only that path; an unknown path is exit 2.
#[test]
fn fix_path_in_another_package_touches_only_that_path() {
    let body =
        "fn main() {\n    let x: i32 = 6\n    println(\"{}\", x.bit_and(3))\n    return\n}\n";
    let other = precedence_package("fn main() {\n    return\n}\n");
    let tmp = precedence_package(body);
    let main = tmp.path().join("src/main.shiba");
    let b = tmp.path().join("src/b.shiba");
    fs::write(
        &b,
        "pub fn seven() -> i32 {\n    let x: i32 = 7\n    x.bit_and(7)\n}\n",
    )
    .expect("b");
    let target = b.to_str().expect("utf8");
    let (code, text) = run(other.path(), &["fix", target]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(
        fs::read_to_string(&main).expect("read"),
        body,
        "main untouched"
    );
    assert!(fs::read_to_string(&b).expect("read").contains("    x & 7"));
    let (code, text) = run(tmp.path(), &["fix", "src/nope.shiba"]);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("holds no source file"), "{text}");
    let (code, _) = run(other.path(), &["fix", "/nonexistent/dir/x.shiba"]);
    assert_eq!(code, 2);
}

/// An int-to-`f64` cast is not `W0008 as_truncating` (no alternative to offer).
#[test]
fn int_to_f64_cast_is_not_as_truncating() {
    let tmp = precedence_package(concat!(
        "fn avg(n: usize, k: i64, t: u128) -> f64 {\n",
        "    (n as f64) + (k as f64) + (t as f64)\n",
        "}\n\n",
        "fn main() {\n",
        "    println(\"{}\", avg(1, 2, 3))\n",
        "}\n",
    ));
    let (code, text) = run(tmp.path(), &["check", "--canonical"]);
    assert_eq!(code, 0, "{text}");
    assert!(!text.contains("W0008"), "{text}");
}

/// `fix` formats what it rewrites: a spelling plus a long line passes `fmt --check`.
#[test]
fn fix_output_passes_fmt_check() {
    let tmp = precedence_package(concat!(
        "fn describe(n: i32) -> String {\n",
        "    match n { 0 => format!(\"zero\"), _ => format!(\"many {} and a long tail of text to force wrapping {} {}\", n, n, n), }\n",
        "}\n\n",
        "fn main() {\n",
        "    let x: i32 = 6\n",
        "    println(\"{} {}\", x.bit_and(3), describe(x))\n",
        "    return\n",
        "}\n",
    ));
    let dir = tmp.path();
    let (code, text) = run(dir, &["fix"]);
    assert_eq!(code, 0, "{text}");
    let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    assert!(fixed.contains("x & 3"), "{fixed}");
    let (code, text) = run(dir, &["fmt", "--check"]);
    assert_eq!(code, 0, "{text}");
}

/// `fix` rewrites each `W0008` idiom, the program prints what it
/// printed, and a rewrite that would drop a comment is left alone.
#[test]
fn idiom_fixes_keep_behaviour_and_comments() {
    let body = r#"use std::collections::Map

fn parse(text: &str) -> Result<i32, String> {
    let value = match text.parse::<i32>() {
        Ok(found) => found
        Err(_) => -1
    }
    Ok(value)
}

fn step(text: &str) -> Result<i32, String> {
    let value = match parse(text) {
        Ok(found) => found
        Err(error) => {
            return Err(error)
        }
    }
    Ok(value + 1)
}

fn pick(m: &Map<String, String>, key: &String) -> Result<String, String> {
    let found = match m.get(key) {
        Some(value) => value
        None => {
            return Err(String::from("missing"))
        }
    }
    let kept = match m.get(key) {
        Some(value) => value
        None => {
            // why this is an error
            return Err(String::from("missing"))
        }
    }
    let text = match m.get(key).cloned() {
        Some(value) => value
        None => String::new()
    }
    Ok(format("{}{}{}", found, kept, text))
}

fn first(items: &Vec<i32>) -> Option<i32> {
    let found = match items.first() {
        Some(item) => item
        None => { return None }
    }
    Some(*found)
}

fn sum(items: &Vec<i32>, grow: &mut Vec<i32>) -> i32 {
    let mut total = 0
    let mut index = 0
    while index < items.len() {
        if items[index] == 2 {
            index = index + 1
            continue
        }
        total = total + items[index]
        index = index + 1
    }
    let mut at = 0
    while at < items.len() {
        total = total + items[at]
        at = at + 1
    }
    let mut j = 0
    while j < grow.len() {
        if j < 2 {
            grow.push(1)
        }
        j = j + 1
    }
    let mut last = 0
    while last < 3 {
        last = last + 1
    }
    total + last + i32::try_from(grow.len()).unwrap()
}

fn main() {
    let mut m = Map::new()
    m.insert(String::from("a"), String::from("b"))
    let mut grow = Vec::from(&[1])
    println("{:?} {:?} {:?}", parse("x"), step("4"), step("x"))
    println("{:?} {:?}", pick(&m, &String::from("a")), pick(&m, &String::from("z")))
    println("{:?} {:?}", first(&Vec::from(&[7])), first(&Vec::new()))
    println("{}", sum(&Vec::from(&[1, 2, 3]), &mut grow))
}
"#;
    let tmp = precedence_package(body);
    let dir = tmp.path();
    let before = run_stdout(dir);
    let (code, text) = run(dir, &["fix", "--json"]);
    assert!(code == 0 && text.contains("\"reverted\":false"), "{text}");
    let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    for wanted in [
        "text.parse::<i32>().unwrap_or(-1)",
        "let value = parse(text)?",
        "m.get(key).ok_or_else(fn() { \"missing\" })?",
        "let Some(kept) = m.get(key) else {",
        "// why this is an error",
        "m.get(key).cloned().unwrap_or_default()",
        "let found = items.first()?",
        "for &item in items {",
        "if item == 2 {\n            continue\n",
        "while j < grow.len() {",
        "while last < 3 {",
    ] {
        assert!(fixed.contains(wanted), "no `{wanted}` in:\n{fixed}");
    }
    assert_eq!(run_stdout(dir), before, "{fixed}");
    let (_, check) = run(dir, &["check"]);
    // The commented arm became the `else` of a `let`, comment kept.
    assert_eq!(check.matches("W0008").count(), 0, "{check}");
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    fs::create_dir_all(to).expect("dir");
    for entry in fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy");
        }
    }
}

/// Inside `std/`, `check` and `fix` compile std as std, not against a second one.
#[test]
fn check_and_fix_inside_std_compile_it_as_std() {
    let std = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("std");
    copy_tree(&std.join("src"), &dir.join("src"));
    // `fix` checks the test configuration too, and `std/src/tests.shiba`
    // reads the data under `std/tests`.
    copy_tree(&std.join("tests"), &dir.join("tests"));
    fs::copy(std.join("shiba.toml"), dir.join("shiba.toml")).expect("manifest");
    let (code, check) = run(&dir, &["check"]);
    assert_eq!(code, 0, "{check}");
    assert!(!check.contains("E0"), "{check}");
    let before = fs::read_to_string(dir.join("src/lib.shiba")).expect("read");
    let (code, fix) = run(&dir, &["fix", "--json"]);
    assert_eq!(code, 0, "{fix}");
    assert!(fix.contains("\"fixes\":0"), "{fix}");
    assert_eq!(
        fs::read_to_string(dir.join("src/lib.shiba")).expect("read"),
        before
    );
}

/// `fix` reaches every `[[bin]]` file.
#[test]
fn fix_reaches_every_bin_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[[bin]]\nname = \"tool\"\n\n\
         [[bin]]\nname = \"other-tool\"\npath = \"src/extra/other.shiba\"\n",
    )
    .expect("manifest");
    let src = dir.join("src");
    fs::create_dir_all(src.join("bin")).expect("bin");
    fs::create_dir_all(src.join("extra")).expect("extra");
    fs::write(
        src.join("main.shiba"),
        "fn main() {\n    println(\"main\")\n}\n",
    )
    .expect("main");
    for (file, x) in [("bin/tool.shiba", 6), ("extra/other.shiba", 7)] {
        fs::write(
            src.join(file),
            format!(
                "fn get() -> i32 {{\n    let x: i32 = {x}\n    x.bit_and(3)\n}}\n\n\
                 fn main() {{\n    println(\"{{}}\", get())\n}}\n\n\
                 #[test]\nfn gets() {{\n    assert(get() < 4, \"masked\")\n}}\n"
            ),
        )
        .expect("bin");
    }
    let (code, text) = run(dir, &["fix", "--json"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("\"reverted\":false"), "{text}");
    for file in ["src/bin/tool.shiba", "src/extra/other.shiba"] {
        let fixed = fs::read_to_string(dir.join(file)).expect("read");
        assert!(fixed.contains("    x & 3\n"), "{file}: {fixed}");
    }
    let (_, check) = run(dir, &["check", "--json"]);
    assert!(!check.contains("W0006"), "{check}");
}

/// With the test hook dropping its parentheses,
/// each wrong `bit_operator` fix is taken back alone; the right
/// one beside them is kept and the program prints what it printed.
#[test]
fn a_fix_that_changes_meaning_is_taken_back_alone() {
    let tmp = precedence_package(concat!(
        "fn a(x: i32) -> i32 {\n    x.bit_xor(3) * 2\n}\n\n",
        "fn b(x: i32) -> i32 {\n    2 * x.bit_and(3)\n}\n\n",
        "fn c(x: i32) -> i32 {\n    -x.bit_and(3)\n}\n\n",
        "fn d(x: i32) -> i32 {\n    let r = x.bit_or(1)\n    r\n}\n\n",
        "fn e(x: i32) -> usize {\n    let digest = [x, x, x, x]\n    digest[3].bit_and(15) as usize\n}\n\n",
        "fn main() {\n    let x: i32 = 6\n",
        "    println(\"{} {} {} {} {}\", a(x), b(x), c(x), d(x), e(x))\n}\n",
    ));
    let dir = tmp.path();
    let before = run_stdout(dir);
    assert_eq!(before, "10 4 -2 7 6");
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(["fix", "--json"])
        .env("SHIBA_FIX_INJECT", "unparen")
        .output()
        .expect("run shibac");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("\"reverted\":false"), "{text}");
    assert_eq!(text.matches(": bit_operator").count(), 4, "{text}");
    let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    for kept in [
        "x.bit_xor(3) * 2",
        "2 * x.bit_and(3)",
        "-x.bit_and(3)",
        "digest[3].bit_and(15) as usize",
        "let r = x | 1",
    ] {
        assert!(fixed.contains(kept), "no `{kept}` in:\n{fixed}");
    }
    assert_eq!(run_stdout(dir), before, "{fixed}");
}

/// `fix` reaches code under any `cfg` that names `test`, in any file.
#[test]
fn a_fix_reaches_every_cfg_that_names_test() {
    let tmp = precedence_package("import util\n\nfn main() {\n    println(\"hi\")\n}\n");
    let helper = |cfg: &str| format!("#[cfg({cfg})]\npub fn f(x: u8) -> u8 {{\n    x.shl(3)\n}}\n");
    let util = tmp.path().join("src/util.shiba");
    let manifest = tmp.path().join("shiba.toml");
    let mut toml = fs::read_to_string(&manifest).expect("toml");
    toml.push_str("\n[profile.debug]\npanic = \"abort\"\n");
    let plain = fs::read_to_string(&manifest).expect("toml");
    for cfg in [
        "panic = \"unwind\"",
        "not(panic = \"abort\")",
        "test",
        "all(test, not(target_os = \"none\"))",
        "any(test, target_os = \"none\")",
    ] {
        // The test pass unwinds under an abort profile, so it alone compiles these.
        let abort = cfg.contains("panic");
        fs::write(&manifest, if abort { &toml } else { &plain }).expect("toml");
        fs::write(&util, helper(cfg)).expect("write");
        let (_, text) = run(tmp.path(), &["fix", "--json"]);
        let fixed = fs::read_to_string(&util).expect("read");
        assert!(fixed.contains("x << 3"), "{cfg}: {fixed}\n{text}");
    }
}

/// A fix whose error costs the build every digest is refused, not retried for all 40 passes.
#[test]
fn a_fix_that_breaks_the_build_is_tried_once_alone() {
    let tmp = precedence_package(
        "fn main() {\n    let x: u8 = 1\n    println(\"{}\", x.shl(7))\n    println(\"{}\", x.shl(8))\n}\n",
    );
    let output = crate::shibac_cmd()
        .current_dir(tmp.path())
        .args(["fix", "--json"])
        .output()
        .expect("run shibac");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("json");
    let data = &report["data"];
    assert!(data["iterations"].as_u64().expect("a count") <= 5, "{data}");
    let back = data["taken_back"].as_array().expect("a list");
    assert_eq!(back.len(), 1, "{data}");
    assert_eq!(data["reverted"], false, "{data}");
    let fixed = fs::read_to_string(tmp.path().join("src/main.shiba")).expect("read");
    assert!(
        fixed.contains("x << 7") && fixed.contains("x.shl(8)"),
        "{fixed}"
    );
}

/// A test body's digest needs an error-free build, so another body's
/// bad fix must not take back every test fix of its pass.
#[test]
fn a_test_fix_outlives_another_bodys_bad_fix() {
    let tmp = precedence_package(concat!(
        "fn e(x: i32) -> usize {\n    x.bit_and(15) as usize\n}\n\n",
        "fn main() {\n    println(\"{}\", e(6))\n}\n\n",
        "#[test]\nfn bytes() {\n    let v = \"A\".as_bytes()\n    assert(v[0] == 65, \"A\")\n}\n",
    ));
    let dir = tmp.path();
    let output = crate::shibac_cmd()
        .current_dir(dir)
        .args(["fix", "--json"])
        .env("SHIBA_FIX_INJECT", "unparen")
        .output()
        .expect("run shibac");
    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(text.matches(": bit_operator").count(), 1, "{text}");
    assert!(!text.contains(": byte_literal"), "{text}");
    let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    assert!(fixed.contains("x.bit_and(15) as usize"), "{fixed}");
    assert!(fixed.contains("v[0] == b'A'"), "{fixed}");
}

/// `x = x + f()` where `f` is a closure that changes `x` is not
/// `x += f()`: the rewrite is never made, and the output stays.
#[test]
fn an_assign_op_whose_value_changes_the_target_is_left_alone() {
    let body = concat!(
        "fn main() {\n    let mut x = 5\n",
        "    x = x + (fn() {\n        x += 1\n        1\n    })()\n",
        "    let mut y = 5\n",
        "    y = y + (fn() {\n        y = 100\n        1\n    })()\n",
        "    println(\"{x} {y}\")\n}\n",
    );
    let tmp = precedence_package(body);
    let dir = tmp.path();
    let before = run_stdout(dir);
    let (code, text) = run(dir, &["fix", "--json"]);
    assert_eq!(code, 0, "{text}");
    let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    // The file is formatted too, which drops the call's parentheses.
    assert!(fixed.contains("x = x +\n"), "{fixed}");
    assert!(fixed.contains("y = y +\n"), "{fixed}");
    assert_eq!(run_stdout(dir), before, "{fixed}");
}

/// `fix` turns each `bool_match` into `if`/`else`, the program prints
/// what it printed, and one over a comment is left alone.
#[test]
fn bool_match_fixes_keep_behaviour() {
    let body = r#"fn pick(n: i32, on: bool) -> i32 {
    let a = match on {
        false => 1
        true => 2
    }
    let b = match n > 1 {
        false => 10
        _ => 20
    }
    match on {
        // why
        true => a + b
        false => 0
    }
}

fn main() {
    println("{} {}", pick(0, true), pick(3, false))
}
"#;
    let tmp = precedence_package(body);
    let dir = tmp.path();
    let before = run_stdout(dir);
    let (code, text) = run(dir, &["fix", "--json"]);
    assert!(code == 0 && text.contains("\"reverted\":false"), "{text}");
    let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    for wanted in [
        "if !on {",
        "if n > 1 {\n        20\n",
        "// why\n        true =>",
    ] {
        assert!(fixed.contains(wanted), "no `{wanted}` in:\n{fixed}");
    }
    assert_eq!(run_stdout(dir), before, "{fixed}");
}

/// `fix` takes `.value()`/`.value_mut()` off each lock guard and the
/// program prints what it printed; the guard's own `value` stays.
#[test]
fn guard_deref_fixes_keep_behaviour() {
    let body = r#"use std::sync::Mutex

struct Tally {
    n: i32
    seen: Vec<i32>
}

impl Tally {
    fn value(&self) -> i32 {
        self.n * 10
    }
}

fn add(t: &mut Tally, x: i32) {
    t.seen.push(x)
}

fn main() {
    let lock = Mutex::new(Tally { n: 1, seen: vec![2] })
    let mut g = lock.lock()
    g.value_mut().n = 4
    add(g.value_mut(), 5)
    let first = g.value().seen[0]
    let own = g.value().value()
    println("{} {first} {own} {}", g.value().seen.len(), *Mutex::new(3).lock().value())
}
"#;
    let tmp = precedence_package(body);
    let dir = tmp.path();
    let before = run_stdout(dir);
    let (code, text) = run(dir, &["fix", "--json"]);
    assert!(code == 0 && text.contains("\"reverted\":false"), "{text}");
    let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    for wanted in [
        "g.n = 4",
        "add(&mut *g, 5)",
        "g.seen[0]",
        "g.value().value()",
        "*Mutex::new(3).lock())",
    ] {
        assert!(fixed.contains(wanted), "no `{wanted}` in:\n{fixed}");
    }
    assert_eq!(run_stdout(dir), before, "{fixed}");
}

/// `fix` turns a remove-by-index loop into `retain` and a find loop
/// into `position`, and the program prints what it printed.
#[test]
fn retain_and_position_fixes_keep_behaviour() {
    let body = r#"struct Job {
    name: String
    done: bool
}

fn main() {
    let mut jobs = vec![
        Job { name: "a".to_string(), done: true },
        Job { name: "b".to_string(), done: false },
        Job { name: "c".to_string(), done: true },
    ]
    let mut index = 0
    while index < jobs.len() {
        if jobs[index].done {
            let _gone = jobs.remove(index)
        } else {
            index += 1
        }
    }
    let mut numbers = vec![4, 8, 15, 16]
    let mut i = 0
    while i < numbers.len() {
        if numbers[i] > 9 {
            break
        }
        i += 1
    }
    if i < numbers.len() {
        numbers[i] = 0
    }
    println("{} {} {numbers:?}", jobs.len(), jobs[0].name)
}
"#;
    let tmp = precedence_package(body);
    let dir = tmp.path();
    let before = run_stdout(dir);
    let (code, text) = run(dir, &["fix", "--json"]);
    assert!(code == 0 && text.contains("\"reverted\":false"), "{text}");
    let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    for wanted in [
        "jobs.retain(fn(job) { !job.done })",
        "if let Some(i) = numbers.iter().position(fn(number) { *number > 9 }) {",
    ] {
        assert!(fixed.contains(wanted), "no `{wanted}` in:\n{fixed}");
    }
    assert_eq!(run_stdout(dir), before, "{fixed}");
}

/// `fix` writes each `json_literal` as `json!({..})` and the program
/// prints what it printed; a build with a comment in it stays.
#[test]
fn json_literal_fixes_keep_behaviour() {
    let body = r#"use std::json::Object
use std::json::Value

fn main() {
    let n = 2
    let a = Value::Object(Object::from([("z", n.to_json()), ("a", Value::Array(vec![1.to_json()]))]))
    let mut o = Object::new()
    o.insert("y", "q\"".to_json())
    o.insert("b", Value::Null)
    let b = Value::Object(o)
    let mut c = Object::new()
    c.insert("k", n.to_json())
    // kept
    c.insert("j", n.to_json())
    println("{} {} {}", a.to_string(), b.to_string(), Value::Object(c).to_string())
}
"#;
    let tmp = precedence_package(body);
    let dir = tmp.path();
    let before = run_stdout(dir);
    let (code, text) = run(dir, &["fix", "--json"]);
    assert!(code == 0 && text.contains("\"reverted\":false"), "{text}");
    let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    for wanted in [
        "let a = json!({\"z\": n, \"a\": [1]})",
        "let b = json!({\"y\": \"q\\\"\", \"b\": null})",
        "// kept",
    ] {
        assert!(fixed.contains(wanted), "no `{wanted}` in:\n{fixed}");
    }
    assert!(!fixed.contains("o.insert"), "{fixed}");
    assert_eq!(run_stdout(dir), before, "{fixed}");
}

/// A derive fix for a type in another file names that file, and `fix`
/// leaves the file the error is in as it was.
#[test]
fn a_cross_file_derive_fix_names_its_file() {
    let tmp = precedence_package(
        "use pkg::kinds::K\n\nfn f() -> Result<K, i32> {\n    Err(3)\n}\n\nfn main() {\n    println(\"{}\", f().unwrap_err())\n}\n",
    );
    let dir = tmp.path();
    let kinds = dir.join("src/kinds.shiba");
    fs::write(&kinds, "/// A kind.\npub struct K { pub n: i64 }\n").expect("write");
    let main = dir.join("src/main.shiba");
    let before = fs::read_to_string(&main).expect("read");
    let (_, text) = run(dir, &["check"]);
    let diag: serde_json::Value = text
        .lines()
        .find(|line| line.contains("E0744"))
        .map(|line| serde_json::from_str(line).expect("json"))
        .expect(&text);
    let file = diag["fix"]["file"].as_str().expect(&text);
    assert!(Path::new(file).ends_with("src/kinds.shiba"), "{text}");
    assert_eq!(diag["fix"]["at"], 12, "{text}");
    let (code, text) = run(dir, &["fix"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(fs::read_to_string(&main).expect("read"), before);
    assert_eq!(
        fs::read_to_string(&kinds).expect("read"),
        "/// A kind.\n#[derive(Debug)]\npub struct K { pub n: i64 }\n"
    );
}

/// `mutex_atomic` rewrites the static and its uses in another file in
/// one unit that is checked body by body; the program runs the same.
#[test]
fn mutex_atomic_fix_spans_two_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    let state = "use std::sync::Mutex\n\npub(package) static HITS: Mutex<u64> = Mutex::new(0)\n";
    let main = "mod state\n\nfn main() {\n    let n = *state::HITS.lock()\n    \
                *state::HITS.lock() = n + 2\n    println(\"{}\", *state::HITS.lock())\n}\n";
    fs::write(dir.join("src/state.shiba"), state).expect("state");
    fs::write(dir.join("src/main.shiba"), main).expect("main");
    assert_eq!(run_stdout(dir).trim(), "2");
    let (_, text) = run(dir, &["fix"]);
    let state = fs::read_to_string(dir.join("src/state.shiba")).expect("read");
    let main = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    assert!(
        state.contains(
            "static HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0)"
        ),
        "{text}\n{state}"
    );
    assert!(
        main.contains("    state::HITS.store(n + 2)\n"),
        "{text}\n{main}"
    );
    assert!(main.contains("let n = state::HITS.load()"), "{main}");
    assert_eq!(run_stdout(dir).trim(), "2");
}

/// `fix --likely as_truncating` clamps a cast `?` cannot check; the
/// package checks, runs the same in range, and a second pass is idle.
/// `fix` rewrites every `async` form to its blocking one, and the
/// program runs.
#[test]
fn async_fix_rewrites_to_the_blocking_form() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    let source = concat!(
        "#[tokio::main]\n",
        "async fn main() {\n",
        "    let n = answer().await\n",
        "    println!(\"{}\", n)\n",
        "}\n",
        "\n",
        "async fn answer() -> i32 {\n",
        "    42\n",
        "}\n",
        "\n",
        "#[tokio::test]\n",
        "async fn adds() {\n",
        "    println!(\"adds\")\n",
        "}\n",
    );
    fs::write(dir.join("src/main.shiba"), source).expect("main");
    let (code, text) = run(dir, &["check"]);
    assert_eq!(code, 1, "{text}");
    assert_eq!(text.matches(r#""code":"E0755""#).count(), 6, "{text}");
    let (code, text) = run(dir, &["fix"]);
    assert_eq!(code, 0, "{text}");
    let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    assert!(!fixed.contains("async"), "{fixed}");
    assert!(!fixed.contains(".await"), "{fixed}");
    assert!(!fixed.contains("tokio"), "{fixed}");
    assert!(fixed.contains("#[test]\nfn adds()"), "{fixed}");
    assert_eq!(run_stdout(dir).trim(), "42");
    let (code, text) = run(dir, &["fmt", "--check"]);
    assert_eq!(code, 0, "{fixed}\n{text}");
    let (code, text) = run(dir, &["check"]);
    assert_eq!(code, 0, "{text}");
}

/// An `async` block is reported and left alone, because a block is not
/// an expression the fix can drop.
#[test]
fn an_async_block_is_reported_not_rewritten() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    let source =
        "fn main() {\n    let n = 1\n    let f = async move { n + 1 }\n    println(\"{}\", f)\n}\n";
    fs::write(dir.join("src/main.shiba"), source).expect("main");
    let (code, text) = run(dir, &["check"]);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("E0755"), "{text}");
    assert!(
        text.contains("thread::spawn"),
        "the note names the way out: {text}"
    );
    let (code, text) = run(dir, &["fix"]);
    assert_eq!(code, 1, "the block still errors: {text}");
    let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    assert!(
        fixed.contains("let f = async move { n + 1 }\n"),
        "the block is not rewritten: {fixed}"
    );
}

#[test]
fn likely_as_truncating_saturates() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("src")).expect("src");
    fs::write(
        dir.join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    let source = "fn narrow(x: i64) -> u8 {\n    (x % 1000) as u8\n}\n\n\
                  fn main() {\n    println(\"{}\", narrow(7))\n}\n";
    fs::write(dir.join("src/main.shiba"), source).expect("main");
    assert_eq!(run_stdout(dir).trim(), "7");
    let (code, text) = run(dir, &["fix"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(
        fs::read_to_string(dir.join("src/main.shiba")).expect("read"),
        source
    );
    let (code, text) = run(dir, &["fix", "--likely", "as_truncating"]);
    assert_eq!(code, 0, "{text}");
    let fixed = fs::read_to_string(dir.join("src/main.shiba")).expect("read");
    assert!(
        fixed.contains("    u8::saturating_from(x % 1000)\n"),
        "{text}\n{fixed}"
    );
    let (code, text) = run(dir, &["check"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(run_stdout(dir).trim(), "7");
    let (_, text) = run(dir, &["fix", "--likely", "as_truncating"]);
    assert!(text.contains("applied 0 fix(es)"), "{text}");
    assert_eq!(
        fs::read_to_string(dir.join("src/main.shiba")).expect("read"),
        fixed
    );
    let (code, text) = run(dir, &["fix", "--likely", "nosuch"]);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("`--likely nosuch`: no such idiom"), "{text}");
}
