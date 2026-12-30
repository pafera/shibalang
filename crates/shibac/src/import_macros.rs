//! `shibac import --run-macros`: builds a proc-macro crate of the project with
//! cargo, in a temporary directory, and keeps what its derives write. It does
//! the same for a build script whose files or variables the code reads.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use shiba_rsimport::{Asked, BuildScript, Built, MacroCrate, Written};
use toml::{Table, Value};

use crate::import_values::{self, Judge};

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
    let members = users.iter().map(|place| format!("probe{place}").into());
    let members = [Value::from("macros")].into_iter().chain(members).collect();
    put(
        &at.join("Cargo.toml"),
        &workspace(given.source, given.workspace, members)?,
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
    let lock = lock_of(given.source, at)?;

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
    let cargo = |args: &[&str]| cargo(at, args, Some(&out));
    resolved(given.source, at, lock.as_deref())?;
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

/// Copies the project's lock file to `at`.
fn lock_of(source: &Path, at: &Path) -> Result<Option<String>, String> {
    let show = |path: &Path, why: std::io::Error| format!("`{}`: {why}", path.display());
    let lock = source.join("Cargo.lock");
    match fs::read_to_string(&lock) {
        Ok(text) => {
            let copy = at.join("Cargo.lock");
            fs::write(&copy, &text).map_err(|why| show(&copy, why))?;
            Ok(Some(text))
        }
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(why) => Err(show(&lock, why)),
    }
}

/// Runs cargo in `at`, which has its build output too.
fn cargo(at: &Path, args: &[&str], out: Option<&Path>) -> Result<(), String> {
    let mut cargo = Command::new("cargo");
    if let Some(out) = out {
        cargo.env("SHIBAC_MACROS_OUT", out);
    }
    let done = cargo
        .current_dir(at)
        .args(args)
        .arg("--quiet")
        .env("CARGO_TARGET_DIR", at.join("target"))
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
}

/// Resolves and downloads what the workspace in `at` needs, and runs nothing yet.
/// `lock` is the project's lock file, which must name all of it.
fn resolved(source: &Path, at: &Path, lock: Option<&str>) -> Result<(), String> {
    cargo(at, &["tree", "--offline"], None).or_else(|_| cargo(at, &["tree"], None))?;
    let made = at.join("Cargo.lock");
    let made = fs::read_to_string(&made).map_err(|why| format!("`{}`: {why}", made.display()))?;
    let known = lock.map_or(Ok(BTreeSet::new()), locked)?;
    if let Some((name, ..)) = locked(&made)?.difference(&known).next() {
        return Err(match lock {
            Some(_) => {
                format!("`{name}` would not be the one that the project's `Cargo.lock` names")
            }
            None => format!(
                "it needs `{name}`, and `{}` has no `Cargo.lock` to say which",
                source.display()
            ),
        });
    }
    Ok(())
}

/// What the package's build script writes: it is built elsewhere, and runs in a copy of
/// the package's directory, since it may write there.
pub fn build(given: &BuildScript<'_>) -> Result<Built, String> {
    let show = |path: &Path, why: std::io::Error| format!("`{}`: {why}", path.display());
    let whole = |path: &Path| {
        let path = given.source.join(path);
        shiba_pkg::physical(&path).map_err(|why| show(&path, why))
    };
    let dir = tempfile::Builder::new()
        .prefix("shibac-build-")
        .tempdir()
        .map_err(|why| why.to_string())?;
    let at = dir.path();
    let put = |path: &Path, text: &str| fs::write(path, text).map_err(|why| show(path, why));
    let own = whole(given.dir)?;
    let script = whole(given.script)?;
    let code = fs::read_to_string(&script).map_err(|why| show(&script, why))?;
    if ["env!(\"CARGO_", "env!(\"OUT_DIR", "env!(\"TARGET"]
        .iter()
        .any(|key| code.contains(key))
    {
        return Err(
            "it reads cargo's variables with `env!`; `std::env::var` can be run".to_string(),
        );
    }
    own_sources(given.source)?;
    let members = vec![Value::from("script")];
    put(
        &at.join("Cargo.toml"),
        &workspace(given.source, given.workspace, members)?,
    )?;

    let manifest = own.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).map_err(|why| show(&manifest, why))?;
    let mut table: Table = text.parse().map_err(|why| format!("{why}"))?;
    absolute(&mut table, &own);
    let mut made = Table::new();
    let mut package = Table::new();
    package.insert("name".into(), "shibac_build_script".into());
    package.insert("version".into(), "0.0.0".into());
    package.insert("edition".into(), given.edition.to_string().into());
    made.insert("package".into(), Value::Table(package));
    let mut bin = Table::new();
    bin.insert("name".into(), "shibac_build_script".into());
    bin.insert("path".into(), script.to_string_lossy().into_owned().into());
    made.insert("bin".into(), Value::Array(vec![Value::Table(bin)]));
    if let Some(needs) = table.remove("build-dependencies") {
        made.insert("dependencies".into(), needs);
    }
    let mut targets = Table::new();
    if let Some(Value::Table(all)) = table.remove("target") {
        for (name, target) in all {
            let Value::Table(mut target) = target else {
                continue;
            };
            absolute(&mut target, &own);
            if let Some(needs) = target.remove("build-dependencies") {
                let mut one = Table::new();
                one.insert("dependencies".into(), needs);
                targets.insert(name, Value::Table(one));
            }
        }
    }
    made.insert("target".into(), Value::Table(targets));
    fs::create_dir(at.join("script")).map_err(|why| show(at, why))?;
    put(&at.join("script/Cargo.toml"), &made.to_string())?;

    let lock = lock_of(given.source, at)?;
    resolved(given.source, at, lock.as_deref())?;
    cargo(at, &["build", "--offline", "--locked"], None)?;

    let out = at.join("out");
    fs::create_dir(&out).map_err(|why| show(&out, why))?;
    let name = format!("shibac_build_script{}", std::env::consts::EXE_SUFFIX);
    let program = at.join("target/debug").join(name);
    let mut command = Command::new(&program);
    let (root, git) = crate::import_tests::copied(given.source, true, &[], &[], &at.join("copy"))?;
    // Without a `/` at its end.
    let copy: PathBuf = root.join(given.dir).components().collect();
    command.current_dir(&copy).env("OUT_DIR", &out);
    variables(&mut command, given, &copy)?;
    let done = command.output().map_err(|why| why.to_string())?;
    if !done.status.success() {
        let text = String::from_utf8_lossy(&done.stderr);
        let why = text.lines().map(str::trim).find(|line| !line.is_empty());
        return Err(format!("it failed: {}", why.unwrap_or("it says no more")));
    }
    let (mut files, mut bytes) = (BTreeMap::new(), BTreeMap::new());
    written(&out, "", &mut files, &mut bytes)?;
    let real = whole(Path::new(""))?;
    let canonical = |path: &Path| shiba_pkg::physical(path).map_err(|why| show(path, why));
    // The whole one first, as it may end in the other.
    let (roots, gone) = (
        [canonical(&root)?, root],
        [canonical(at)?, at.to_path_buf()],
    );
    let mut built = Built {
        git,
        ..Built::default()
    };
    for (name, mut text) in files {
        for root in &roots {
            for (copy, real) in spelled(root).into_iter().zip(spelled(&real)) {
                text = text.replace(&copy, &real);
            }
        }
        if (gone.iter().flat_map(|at| spelled(at))).any(|at| text.contains(&at)) {
            built.gone.insert(name.clone());
        }
        built.files.insert(name, text);
    }
    // No path in one can be told from other bytes and replaced.
    for (name, bytes) in &bytes {
        let mut dirs = gone.iter().chain(&roots);
        if dirs.any(|dir| holds(bytes, dir.to_string_lossy().as_bytes())) {
            built.gone.insert(name.clone());
        }
    }
    built.bytes = bytes;

    let first = import_values::given(&done.stdout);
    let asked = |name: &String| {
        given.asked.contains(name) || built.files.values().any(|text| text.contains(name))
    };
    let first: Vec<_> = first.into_iter().filter(|(name, _)| asked(name)).collect();
    if first.is_empty() {
        return Ok(built);
    }
    // Once more without the caller's own variables, which it may not give away.
    let out = at.join("again");
    fs::create_dir(&out).map_err(|why| show(&out, why))?;
    let mut command = Command::new(&program);
    let basic =
        std::env::vars_os().filter(|(name, _)| import_values::is_basic(&name.to_string_lossy()));
    command
        .current_dir(&copy)
        .env_clear()
        .envs(basic)
        .env("OUT_DIR", &out);
    variables(&mut command, given, &copy)?;
    let done = command.output().map_err(|why| why.to_string())?;
    let then = if done.status.success() {
        import_values::given(&done.stdout)
    } else {
        BTreeMap::new()
    };
    let lossy = |text: std::ffi::OsString| text.to_string_lossy().into_owned();
    // Cargo sets those.
    let cargos = |name: &str| {
        let starts = [
            "CARGO_CFG_",
            "CARGO_FEATURE_",
            "CARGO_MANIFEST_",
            "CARGO_PKG_",
        ];
        starts.iter().any(|start| name.starts_with(start))
            || [
                "CARGO",
                "OUT_DIR",
                "DEBUG",
                "HOST",
                "NUM_JOBS",
                "OPT_LEVEL",
                "PROFILE",
                "RUSTC",
                "TARGET",
            ]
            .contains(&name)
    };
    let judge = Judge {
        shown: given.script.to_string_lossy().replace('\\', "/"),
        script: &code,
        caller: std::env::vars_os()
            .map(|(name, value)| (lossy(name), lossy(value)))
            .filter(|(name, _)| !cargos(name))
            .collect(),
        gone: gone
            .iter()
            .chain(&roots)
            .flat_map(|dir| spelled(dir))
            .collect(),
        git,
    };
    built.values = first
        .iter()
        .map(|(name, first)| {
            let then = then.get(name).map(String::as_str);
            (name.clone(), judge.value(name, first, then))
        })
        .collect();
    Ok(built)
}

fn holds(bytes: &[u8], part: &[u8]) -> bool {
    bytes.windows(part.len()).any(|here| here == part)
}

/// `path` as it is, and as in a string of Rust, which is longer or the same.
fn spelled(path: &Path) -> [String; 3] {
    let path = path.to_string_lossy();
    let debug = format!("{path:?}");
    [
        path.escape_default().to_string(),
        debug[1..debug.len() - 1].to_string(),
        path.to_string(),
    ]
}

/// What cargo tells a build script.
fn variables(command: &mut Command, given: &BuildScript<'_>, own: &Path) -> Result<(), String> {
    let rustc = |args: &[&str]| {
        let done = Command::new("rustc").args(args).output();
        let done = done.map_err(|why| format!("`rustc`: {why}"))?;
        Ok::<_, String>(String::from_utf8_lossy(&done.stdout).into_owned())
    };
    let about = rustc(&["-vV"])?;
    let host = about.lines().find_map(|line| line.strip_prefix("host: "));
    let host = host.ok_or("`rustc -vV` names no host")?;
    let mut cfgs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in rustc(&["--print", "cfg"])?.lines() {
        let (key, value) = line.split_once('=').unwrap_or((line, ""));
        let list = cfgs.entry(key.to_uppercase()).or_default();
        list.push(value.trim_matches('"').to_string());
    }
    for (key, values) in cfgs {
        command.env(format!("CARGO_CFG_{key}"), values.join(","));
    }
    for name in &given.features {
        let name = name.to_uppercase().replace('-', "_");
        command.env(format!("CARGO_FEATURE_{name}"), "1");
    }
    let (short, pre) = given.version.split_once('-').unwrap_or((given.version, ""));
    let mut parts = short.split('+').next().unwrap_or("").split('.');
    for key in ["MAJOR", "MINOR", "PATCH"] {
        command.env(
            format!("CARGO_PKG_VERSION_{key}"),
            parts.next().unwrap_or("0"),
        );
    }
    command
        .env("CARGO_PKG_VERSION_PRE", pre.split('+').next().unwrap_or(""))
        .env("CARGO_PKG_VERSION", given.version)
        .env("CARGO_PKG_NAME", given.name)
        .env("CARGO_MANIFEST_DIR", own)
        .env("CARGO_MANIFEST_PATH", own.join("Cargo.toml"))
        .env("CARGO", "cargo")
        .env("RUSTC", "rustc")
        .env("HOST", host)
        .env("TARGET", host)
        .env("PROFILE", "debug")
        .env("DEBUG", "true")
        .env("OPT_LEVEL", "0")
        .env("NUM_JOBS", "1");
    Ok(())
}

/// The files below `dir`, by path: those of text, and the others.
fn written(
    dir: &Path,
    below: &str,
    files: &mut BTreeMap<String, String>,
    others: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    let show = |why: std::io::Error| format!("`{}`: {why}", dir.display());
    for entry in fs::read_dir(dir).map_err(show)? {
        let entry = entry.map_err(show)?;
        let name = format!("{below}{}", entry.file_name().to_string_lossy());
        if entry.file_type().map_err(show)?.is_dir() {
            written(&entry.path(), &format!("{name}/"), files, others)?;
        } else if let Ok(bytes) = fs::read(entry.path()) {
            match String::from_utf8(bytes) {
                Ok(text) => files.insert(name, text).is_some(),
                Err(bytes) => others.insert(name, bytes.into_bytes()).is_some(),
            };
        }
    }
    Ok(())
}

/// The root manifest's shared tables, for a workspace of the crates.
/// `own` is that of the project's crate among them, whose patches are still those of the project.
fn workspace(source: &Path, own: &Path, members: Vec<Value>) -> Result<String, String> {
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
