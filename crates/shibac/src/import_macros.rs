//! `shibac import --run-macros`: builds a proc-macro crate of the project with
//! cargo, in a temporary directory, and keeps what its derives write.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::fs;
use std::path::{Component, Path};
use std::process::Command;

use shiba_rsimport::{Asked, MacroCrate, Written};
use toml::{Table, Value};

/// Starts the file of a derive that panicked.
const PANIC: &str = "!panic ";

/// What each of `asked` gives.
pub fn run(given: &MacroCrate<'_>, asked: &[Asked]) -> Result<Vec<Written>, String> {
    let dir = tempfile::Builder::new()
        .prefix("shibac-macros-")
        .tempdir()
        .map_err(|why| why.to_string())?;
    let at = dir.path();
    let show = |path: &Path, why: std::io::Error| format!("`{}`: {why}", path.display());
    let put = |path: &Path, text: &str| fs::write(path, text).map_err(|why| show(path, why));

    let own = given.source.join(given.dir);
    let users: BTreeSet<usize> = asked.iter().map(|asked| asked.user).collect();
    copy(&own, &at.join("macros"))?;
    own_sources(given.source)?;
    put(
        &at.join("Cargo.toml"),
        &workspace(given.source, given.workspace, &users)?,
    )?;
    let manifest = at.join("macros/Cargo.toml");
    let text = fs::read_to_string(&manifest).map_err(|why| show(&manifest, why))?;
    let mut table: Table = text.parse().map_err(|why| format!("{why}"))?;
    table.remove("workspace");
    for key in ["dev-dependencies", "bench", "test", "example", "bin"] {
        table.remove(key);
    }
    absolute(&mut table, &own);
    put(&manifest, &table.to_string())?;
    let lock = given.source.join("Cargo.lock");
    let lock = match fs::read_to_string(&lock) {
        Ok(text) => {
            put(&at.join("Cargo.lock"), &text)?;
            Some(text)
        }
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => None,
        Err(why) => return Err(show(&lock, why)),
    };

    // A crate can call its own macros as functions, and only there.
    // Only the copy may be written to.
    let lib = (given.lib.strip_prefix(given.dir).ok())
        .filter(|lib| {
            lib.components()
                .all(|part| matches!(part, Component::Normal(_)))
        })
        .ok_or_else(|| format!("`{}` is not in the crate's directory", given.lib.display()))?;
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

    let mut dependency = Table::new();
    dependency.insert("package".into(), given.package.into());
    dependency.insert("path".into(), "../macros".into());
    let features = given.features.iter().cloned().map(Value::from).collect();
    dependency.insert("features".into(), Value::Array(features));
    dependency.insert("default-features".into(), given.defaults.into());
    // A derive can read the name and version of the package that it runs for.
    for &place in &users {
        let user = &given.users[place];
        let probe = at.join(format!("probe{place}"));
        let src = probe.join("src");
        fs::create_dir_all(&src).map_err(|why| show(&src, why))?;
        let mut package = Table::new();
        package.insert("name".into(), user.name.as_str().into());
        package.insert("version".into(), user.version.as_str().into());
        package.insert("edition".into(), user.edition.to_string().into());
        put(
            &probe.join("Cargo.toml"),
            &format!("[package]\n{package}\n[dependencies.shibac_macros]\n{dependency}"),
        )?;
        let mut text = String::new();
        let own = |(_, asked): &(usize, &Asked)| asked.user == place;
        for (number, Asked { derive, item, .. }) in asked.iter().enumerate().filter(own) {
            let _ = writeln!(
                text,
                "shibac_macros::__shibac_capture! {{ {number} {derive} {{ {item}\n}} }}"
            );
        }
        put(&src.join("lib.rs"), &text)?;
    }

    let out = at.join("out");
    fs::create_dir(&out).map_err(|why| show(&out, why))?;
    let cargo = |args: &[&str]| {
        let done = Command::new("cargo")
            .current_dir(at)
            .args(args)
            .arg("--quiet")
            .env("CARGO_TARGET_DIR", at.join("target"))
            .env("SHIBAC_MACROS_OUT", &out)
            .env("RUSTFLAGS", "--cap-lints allow")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .output()
            .map_err(|why| format!("`cargo`: {why}"))?;
        if done.status.success() {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&done.stderr);
        let line = text.lines().find(|line| line.starts_with("error"));
        Err(line.unwrap_or("cargo failed").to_string())
    };
    // This resolves and downloads, and runs nothing yet.
    cargo(&["tree", "--offline"]).or_else(|_| cargo(&["tree"]))?;
    let made = at.join("Cargo.lock");
    let made = fs::read_to_string(&made).map_err(|why| show(&made, why))?;
    let known = lock.as_deref().map_or(Ok(BTreeSet::new()), locked)?;
    if let Some((name, ..)) = locked(&made)?.difference(&known).next() {
        return Err(match lock {
            Some(_) => {
                format!("`{name}` would not be the one that the project's `Cargo.lock` names")
            }
            None => format!(
                "it needs `{name}`, and `{}` has no `Cargo.lock` to say which",
                given.source.display()
            ),
        });
    }
    cargo(&["check", "--workspace", "--offline", "--locked"])?;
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

/// The root manifest's shared tables, for a workspace of the crates.
/// `own` is that of the macro crate, whose patches are still those of the project.
fn workspace(source: &Path, own: &Path, users: &BTreeSet<usize>) -> Result<String, String> {
    let read = |path: &Path| -> Result<Table, String> {
        let text =
            fs::read_to_string(path).map_err(|why| format!("`{}`: {why}", path.display()))?;
        text.parse().map_err(|why| format!("{why}"))
    };
    let root = read(&source.join("Cargo.toml"))?;
    let base = source.join(own);
    let other = read(&base.join("Cargo.toml"))?;
    let shared = other.get("workspace").and_then(Value::as_table);
    let mut table = Table::new();
    for key in ["package", "dependencies", "lints", "resolver"] {
        if let Some(value) = shared.and_then(|shared| shared.get(key)) {
            table.insert(key.to_string(), value.clone());
        }
    }
    absolute(&mut table, &base);
    let probes = users.iter().map(|place| format!("probe{place}").into());
    let members = [Value::from("macros")].into_iter().chain(probes).collect();
    table.insert("members".into(), Value::Array(members));
    let mut whole = Table::new();
    whole.insert("workspace".into(), Value::Table(table));
    if let Some(Value::Table(patch)) = root.get("patch") {
        let mut patch = patch.clone();
        for (_, list) in &mut patch {
            if let Value::Table(list) = list {
                rooted(list, source);
            }
        }
        whole.insert("patch".into(), Value::Table(patch));
    }
    Ok(whole.to_string())
}

/// Path dependencies are looked for from `base`, wherever the manifest is now.
fn absolute(table: &mut Table, base: &Path) {
    for kind in ["dependencies", "build-dependencies"] {
        if let Some(Value::Table(list)) = table.get_mut(kind) {
            rooted(list, base);
        }
    }
}

fn rooted(list: &mut Table, base: &Path) {
    for (_, dependency) in list.iter_mut() {
        if let Some(Value::String(path)) = dependency.get_mut("path") {
            *path = base.join(&*path).to_string_lossy().into_owned();
        }
    }
}

type Pinned = (String, String, String, String);

/// The packages of a lock file that come from outside.
fn locked(text: &str) -> Result<BTreeSet<Pinned>, String> {
    let lock: Table = text.parse().map_err(|why| format!("`Cargo.lock`: {why}"))?;
    let packages = lock.get("package").and_then(Value::as_array);
    Ok(packages
        .into_iter()
        .flatten()
        .filter(|package| package.get("source").is_some())
        .map(|package| {
            let of = |key: &str| {
                let text = package.get(key).and_then(Value::as_str);
                text.unwrap_or_default().to_string()
            };
            (of("name"), of("version"), of("source"), of("checksum"))
        })
        .collect())
}

/// Refuse a project whose crates come from where only its own directory says:
/// the build is elsewhere, and would take others of the same names.
fn own_sources(source: &Path) -> Result<(), String> {
    let refuse = |path: &Path, key: &str| {
        Err(format!(
            "`{}` has `{key}`, which `--run-macros` cannot follow",
            path.display()
        ))
    };
    let manifest = source.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).unwrap_or_default();
    let table: Table = text.parse().map_err(|why| format!("{why}"))?;
    if table.contains_key("replace") {
        return refuse(&manifest, "replace");
    }
    for dir in source.ancestors() {
        for name in [".cargo/config.toml", ".cargo/config"] {
            let path = dir.join(name);
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let table: Table = text.parse().map_err(|why| format!("{why}"))?;
            for key in ["source", "registry", "registries", "paths", "patch"] {
                if table.contains_key(key) {
                    return refuse(&path, key);
                }
            }
        }
    }
    Ok(())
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
