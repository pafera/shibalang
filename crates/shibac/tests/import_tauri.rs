//! R28: a Tauri program's commands and files, against a small stand-in.

use crate::import::tree;

/// Enough of `rs_tauri` to call a command by its name.
const STAND_IN: &str = r#"use std::json::{Object, Value}

pub struct State<'a, T> {
    pub of: &'a T,
}

impl<'a, T> std::ops::Deref for State<'a, T> {
    type Target = T

    fn deref(&self) -> &T {
        self.of
    }
}

pub struct Shared {
    pub name: String,
}

pub struct Invoke {
    pub given: Object,
    pub shared: Shared,
}

impl Invoke {
    pub fn arg<T: Deserialize>(&self, key: &str) -> Result<T, Value> {
        let value = self.given.get(key).cloned().unwrap_or(Value::Null)
        std::json::from_value::<T>(&value).map_err(fn(_) { Value::String(format("no {key}")) })
    }

    pub fn state(&self) -> Result<State<'_, Shared>, Value> {
        Ok(State { of: &self.shared })
    }
}

pub struct Command {
    pub name: &'static str,
    pub run: fn(&Invoke) -> Result<Value, Value>,
    pub waits: bool,
}

impl Command {
    pub fn new(name: &'static str, run: fn(&Invoke) -> Result<Value, Value>) -> Command {
        Command { name, run, waits: false }
    }

    pub fn new_async(name: &'static str, run: fn(&Invoke) -> Result<Value, Value>) -> Command {
        Command { name, run, waits: true }
    }
}

pub struct Context {
    pub config: &'static str,
    pub version: &'static str,
    pub assets: Vec<(&'static str, &'static [u8])>,
    pub capabilities: Vec<&'static str>,
}

impl Context {
    pub fn new(config: &'static str, version: &'static str, assets: Vec<(&'static str, &'static [u8])>, capabilities: Vec<&'static str>) -> Context {
        Context { config, version, assets, capabilities }
    }
}

pub fn answer(list: Vec<Command>, name: &str, given: &str) -> String {
    let Ok(Value::Object(given)) = std::json::from_str::<Value>(given) else {
        return "not an object"
    }
    let request = Invoke { given, shared: Shared { name: "it" } }
    for command in list {
        if command.name == name {
            let (kind, value) = match (command.run)(&request) {
                Ok(value) => ("ok", value)
                Err(value) => ("err", value)
            }
            return format("{} {} {}", kind, std::json::to_string(&value), command.waits)
        }
    }
    "none"
}
"#;

const MAIN: &str = r##"mod jobs;

fn main() {
    let context: tauri::Context = tauri::generate_context!();
    println!("{} {}", context.version, context.config.trim());
    for (name, bytes) in &context.assets {
        println!("{name} {}", bytes.len());
    }
    println!("{}", context.capabilities.len());
    for (name, given) in [
        ("add", r#"{"firstOne": 1, "second": 2}"#),
        ("add", r#"{"second": 2}"#),
        ("save", r#"{"stopAll": true, "path": "a"}"#),
        ("save", r#"{"path": ""}"#),
        ("hello", "{}"),
    ] {
        let list = tauri::generate_handler![jobs::add, jobs::save, jobs::greet];
        println!("{}", tauri::answer(list, name, given));
    }
}
"##;

const JOBS: &str = r#"use tauri::State;

type Out<T> = Result<T, String>;

/// Adds.
#[tauri::command]
pub fn add(first_one: i64, second: i64) -> i64 {
    first_one + second
}

#[tauri::command]
pub async fn save(state: State<'_, tauri::Shared>, stop_all: Option<bool>, path: String) -> Out<()> {
    if path.is_empty() {
        return Err(format!("{} {stop_all:?}", state.name));
    }
    Ok(())
}

#[tauri::command(rename = "hello")]
pub fn greet() -> Option<String> {
    None
}
"#;

#[test]
fn commands_and_files_of_a_tauri_program() {
    let dir = tree(&[
        (
            "home/packages/rs_tauri/shiba.toml",
            "[package]\nname = \"rs_tauri\"\nversion = \"0.1.0\"\nedition = \"2026\"\n",
        ),
        ("home/packages/rs_tauri/src/lib.shiba", STAND_IN),
        (
            "rs/app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"1.2.3\"\nedition = \"2021\"\n[dependencies]\ntauri = \"2\"\n",
        ),
        ("rs/app/src/main.rs", MAIN),
        ("rs/app/src/jobs.rs", JOBS),
        ("rs/app/tauri.conf.json", "{\"build\": {\"frontendDist\": \"../dist\"}}\n"),
        ("rs/app/tauri.macos.conf.json", "{}\n"),
        ("rs/app/capabilities/default.json", "{}\n"),
        ("rs/dist/index.html", "<p>\n"),
        ("rs/dist/assets/a.js", "1\n"),
        ("rs/Cargo.toml", "[workspace]\nmembers = [\"app\"]\n"),
    ]);
    // The packages beside std are the bundled ones, so std goes beside the stand-in.
    let std = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    let std = std.canonicalize().expect("std");
    let beside = dir.path().join("home").join("std");
    #[cfg(unix)]
    std::os::unix::fs::symlink(std, &beside).expect("link");
    // A symlink needs Developer Mode on Windows.
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&beside)
        .arg(std.to_string_lossy().trim_start_matches(r"\\?\"))
        .status()
        .expect("mklink")
        .success());
    let shibac = |at: &str, args: &[&str]| {
        let output = crate::shibac_cmd()
            .current_dir(dir.path().join(at))
            .env("SHIBA_HOME", dir.path().join("home"))
            .arg("--std-path")
            .arg(&beside)
            .args(args)
            .output()
            .expect("run shibac");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}{errors}");
        text
    };
    shibac("", &["import", "rs", "out"]);
    assert_eq!(
        shibac("out/app", &["run"]),
        "1.2.3 {\"build\": {\"frontendDist\": \"../dist\"}}\nassets/a.js 2\nindex.html 4\n1\n\
         ok 3 false\nerr \"no firstOne\" false\nok null true\nerr \"it None\" true\nok null false\n"
    );
    let port = std::fs::read_to_string(dir.path().join("out/PORT.md")).expect("PORT.md");
    for wanted in [
        "the front end is the files `../dist` had",
        "`tauri.macos.conf.json`: its changes",
    ] {
        assert!(port.contains(wanted), "no {wanted} in {port}");
    }
    // Without the front end the program still builds.
    std::fs::remove_dir_all(dir.path().join("rs/dist")).expect("remove dist");
    shibac("", &["import", "rs", "bare"]);
    let output = shibac("bare/app", &["run"]);
    assert!(!output.contains("index.html"), "{output}");
    let port = std::fs::read_to_string(dir.path().join("bare/PORT.md")).expect("PORT.md");
    assert!(
        port.contains("the front end is empty, as `../dist`"),
        "{port}"
    );
}

#[test]
fn a_front_end_outside_is_found_from_every_thread() {
    let mut files = vec![
        ("rs/Cargo.toml".to_string(), "[package]\nname = \"app\"\nversion = \"1.0.0\"\nedition = \"2021\"\n[dependencies]\ntauri = \"2\"\n".to_string()),
        ("rs/tauri.conf.json".to_string(), "{\"build\": {\"frontendDist\": \"../dist\"}}\n".to_string()),
        ("dist/index.html".to_string(), "<p>\n".to_string()),
    ];
    let mut main: String = (0..60).map(|at| format!("mod m{at};\n")).collect();
    main.push_str("fn main() {\n    tauri::Builder::default()\n        .run(tauri::generate_context!())\n        .expect(\"run\");\n}\n");
    files.push(("rs/src/main.rs".to_string(), main));
    files.extend((0..60).map(|at| (format!("rs/src/m{at}.rs"), format!("pub fn f{at}() {{}}\n"))));
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    let dir = tree(&files);
    let output = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(["import", "--no-check", "--with", "dist", "rs", "out"])
        .output()
        .expect("run shibac");
    assert!(output.status.success(), "{output:?}");
    let main = std::fs::read_to_string(dir.path().join("out/src/main.shiba")).expect("main");
    assert!(main.contains("index.html"), "{main}");
}
