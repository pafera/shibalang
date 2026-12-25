//! `shibac import --run-macros`: builds a proc-macro crate of the project with
//! cargo, in a temporary directory, and keeps what its derives write.

use std::fmt::Write;
use std::fs;
use std::path::Path;
use std::process::Command;

use shiba_rsimport::{MacroCrate, Written};
use toml::{Table, Value};

/// Starts the file of a derive that panicked.
const PANIC: &str = "!panic ";

/// What each `(derive, item)` of `asked` gives.
pub fn run(given: &MacroCrate<'_>, asked: &[(String, String)]) -> Result<Vec<Written>, String> {
    let dir = tempfile::Builder::new()
        .prefix("shibac-macros-")
        .tempdir()
        .map_err(|why| why.to_string())?;
    let at = dir.path();
    let show = |path: &Path, why: std::io::Error| format!("`{}`: {why}", path.display());
    let put = |path: &Path, text: &str| fs::write(path, text).map_err(|why| show(path, why));

    let own = given.source.join(given.dir);
    copy(&own, &at.join("macros"))?;
    put(&at.join("Cargo.toml"), &workspace(given.source)?)?;
    let manifest = at.join("macros/Cargo.toml");
    let text = fs::read_to_string(&manifest).map_err(|why| show(&manifest, why))?;
    let mut table: Table = text.parse().map_err(|why| format!("{why}"))?;
    table.remove("workspace");
    for key in ["dev-dependencies", "bench", "test", "example", "bin"] {
        table.remove(key);
    }
    absolute(&mut table, &own);
    put(&manifest, &table.to_string())?;
    // The same versions as the project's, where the cache has them.
    let _ = fs::copy(given.source.join("Cargo.lock"), at.join("Cargo.lock"));

    // A crate can call its own macros as functions, and only there.
    let lib = given.lib.strip_prefix(given.dir).unwrap_or(given.lib);
    let lib = at.join("macros").join(lib);
    let mut text = fs::read_to_string(&lib).map_err(|why| show(&lib, why))?;
    let _ = write!(
        text,
        "\n#[proc_macro]\n#[allow(warnings, clippy::all)]\n\
         pub fn __shibac_capture(input: ::proc_macro::TokenStream) -> ::proc_macro::TokenStream {{\n\
         let mut trees = input.into_iter();\n\
         let number = trees.next().expect(\"a number\").to_string();\n\
         let name = trees.next().expect(\"a name\").to_string();\n\
         let Some(::proc_macro::TokenTree::Group(item)) = trees.next() else {{ panic!(\"no item\") }};\n\
         let made = ::std::panic::catch_unwind(|| match name.as_str() {{\n"
    );
    for (name, function) in &given.derives {
        let _ = writeln!(text, "{name:?} => {function}(item.stream()).to_string(),");
    }
    let _ = write!(
        text,
        "_ => panic!(\"no such derive\"),\n}});\n\
         let made = made.unwrap_or_else(|why| {{\n\
         let why = why.downcast_ref::<String>().cloned()\
         .or_else(|| why.downcast_ref::<&str>().map(|why| why.to_string())).unwrap_or_default();\n\
         format!(\"{PANIC}{{why}}\")\n}});\n\
         let out = ::std::env::var(\"SHIBAC_MACROS_OUT\").expect(\"a directory\");\n\
         ::std::fs::write(::std::path::Path::new(&out).join(number), made).expect(\"write\");\n\
         ::proc_macro::TokenStream::new()\n}}\n"
    );
    put(&lib, &text)?;

    let probe = at.join("probe/src");
    fs::create_dir_all(&probe).map_err(|why| show(&probe, why))?;
    let mut dependency = Table::new();
    dependency.insert("package".into(), given.package.into());
    dependency.insert("path".into(), "../macros".into());
    put(
        &at.join("probe/Cargo.toml"),
        &format!(
            "[package]\nname = \"shibac-macros-probe\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n\
             [dependencies.shibac_macros]\n{dependency}"
        ),
    )?;
    let mut text = String::from("fn main() {}\n");
    for (number, (name, item)) in asked.iter().enumerate() {
        let _ = writeln!(
            text,
            "shibac_macros::__shibac_capture! {{ {number} {name} {{ {item}\n}} }}"
        );
    }
    put(&probe.join("main.rs"), &text)?;

    let out = at.join("out");
    fs::create_dir(&out).map_err(|why| show(&out, why))?;
    let build = |offline: bool| {
        let mut command = Command::new("cargo");
        command
            .current_dir(at)
            .args(["check", "--quiet", "--package", "shibac-macros-probe"])
            .args(offline.then_some("--offline"))
            .env("CARGO_TARGET_DIR", at.join("target"))
            .env("SHIBAC_MACROS_OUT", &out)
            .env("RUSTFLAGS", "--cap-lints allow")
            .env_remove("CARGO_ENCODED_RUSTFLAGS");
        command.output().map_err(|why| format!("`cargo`: {why}"))
    };
    let mut done = build(true)?;
    if !done.status.success() {
        done = build(false)?;
    }
    if !done.status.success() {
        let text = String::from_utf8_lossy(&done.stderr);
        let line = text.lines().find(|line| line.starts_with("error"));
        return Err(line.unwrap_or("cargo failed").to_string());
    }
    let read = |number: usize| {
        let text = fs::read_to_string(out.join(number.to_string()))
            .map_err(|_| "it was not run".to_string())?;
        match text.strip_prefix(PANIC) {
            Some(why) => Err(format!("it panicked: {why}")),
            None if text.contains("compile_error") => Err(format!("it refuses the type: {text}")),
            None => Ok(text),
        }
    };
    Ok((0..asked.len()).map(read).collect())
}

/// The root manifest's shared tables, for a workspace of the two crates.
fn workspace(source: &Path) -> Result<String, String> {
    let path = source.join("Cargo.toml");
    let text = fs::read_to_string(&path).map_err(|why| format!("`{}`: {why}", path.display()))?;
    let root: Table = text.parse().map_err(|why| format!("{why}"))?;
    let shared = root.get("workspace").and_then(Value::as_table);
    let mut table = Table::new();
    for key in ["package", "dependencies", "lints", "resolver"] {
        if let Some(value) = shared.and_then(|shared| shared.get(key)) {
            table.insert(key.to_string(), value.clone());
        }
    }
    absolute(&mut table, source);
    let members = ["macros", "probe"].map(Value::from).to_vec();
    table.insert("members".into(), Value::Array(members));
    let mut whole = Table::new();
    whole.insert("workspace".into(), Value::Table(table));
    Ok(whole.to_string())
}

/// Path dependencies are looked for from `base`, wherever the manifest is now.
fn absolute(table: &mut Table, base: &Path) {
    for kind in ["dependencies", "build-dependencies"] {
        let Some(Value::Table(list)) = table.get_mut(kind) else {
            continue;
        };
        for (_, dependency) in list.iter_mut() {
            if let Some(Value::String(path)) = dependency.get_mut("path") {
                *path = base.join(&*path).to_string_lossy().into_owned();
            }
        }
    }
}

/// The files of a crate, but no build output, links or hidden ones.
fn copy(from: &Path, to: &Path) -> Result<(), String> {
    let show = |path: &Path, why: std::io::Error| format!("`{}`: {why}", path.display());
    fs::create_dir_all(to).map_err(|why| show(to, why))?;
    for entry in fs::read_dir(from).map_err(|why| show(from, why))? {
        let entry = entry.map_err(|why| show(from, why))?;
        let name = entry.file_name();
        let kind = entry.file_type().map_err(|why| show(from, why))?;
        if name == "target" || name.to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            copy(&path, &to.join(&name))?;
        } else if kind.is_file() {
            fs::copy(&path, to.join(&name)).map_err(|why| show(&path, why))?;
        }
    }
    Ok(())
}
