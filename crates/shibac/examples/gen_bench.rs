//! Writes a synthetic package big enough to time the compiler on.
//!
//! ```text
//! cargo run -p shibac --example gen_bench -- bench/generated
//! ```

use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

/// How many modules the generated package holds.
const MODULES: usize = 1000;

fn main() {
    let mut args = std::env::args().skip(1);
    let out = PathBuf::from(args.next().unwrap_or_else(|| "bench/generated".to_string()));
    let shape = args.next().unwrap_or_else(|| "plain".to_string());
    if shape == "server" {
        generate_server(&out);
        return;
    }
    let src = out.join("src");
    fs::create_dir_all(&src).expect("create the source directory");
    fs::write(
        out.join("shiba.toml"),
        "[package]\nname = \"bench\"\nversion = \"0.1.0\"\n",
    )
    .expect("write the manifest");
    fs::write(src.join("main.shiba"), MAIN).expect("write the root module");
    for index in 0..MODULES {
        let name = format!("m{index:04}");
        fs::write(src.join(format!("{name}.shiba")), module(&name)).expect("write a module");
    }
    println!("wrote {MODULES} modules to {}", out.display());
}

/// The root module, which keeps the package a program `build` can link.
/// It calls `m0500::count_tom0500` so an edit to that body reaches codegen.
const MAIN: &str =
    "use std::process\n\nfn main() {\n    m0500::count_tom0500(10)\n    process::exit(0)\n}\n";

/// One module's source: structs, an impl, an enum, a generic fn, matches.
fn module(name: &str) -> String {
    let mut text = String::with_capacity(4096);
    writeln!(text, "//! Module {name}.").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// A counter that stops at a limit.").expect("write");
    writeln!(text, "pub struct Holder{name} {{").expect("write");
    writeln!(text, "    value: i32").expect("write");
    writeln!(text, "    count: i32").expect("write");
    writeln!(text, "    limit: i32").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "impl Holder{name} {{").expect("write");
    writeln!(
        text,
        "    /// A holder of `value` that stops counting at `limit`."
    )
    .expect("write");
    writeln!(
        text,
        "    pub fn new(value: i32, limit: i32) -> Holder{name} {{"
    )
    .expect("write");
    writeln!(
        text,
        "        return Holder{name} {{ value: value, count: 0, limit: limit }}"
    )
    .expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "    /// Count one more and return the running total.").expect("write");
    writeln!(text, "    pub fn bump(&mut self) -> i32 {{").expect("write");
    writeln!(text, "        self.count = self.count + 1").expect("write");
    writeln!(text, "        return self.value + self.count").expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "    /// Whether the count is still under the limit.").expect("write");
    writeln!(text, "    pub fn under_limit(&self) -> bool {{").expect("write");
    writeln!(text, "        return self.count < self.limit").expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// Three shapes a value can take.").expect("write");
    writeln!(text, "pub enum Kind{name} {{").expect("write");
    writeln!(text, "    Empty").expect("write");
    writeln!(text, "    One(i32)").expect("write");
    writeln!(text, "    Pair {{").expect("write");
    writeln!(text, "        left: i32").expect("write");
    writeln!(text, "        right: i32").expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// The value a shape stands for.").expect("write");
    writeln!(text, "pub fn classify{name}(kind: Kind{name}) -> i32 {{").expect("write");
    writeln!(text, "    match kind {{").expect("write");
    writeln!(text, "        Kind{name}::Empty => {{").expect("write");
    writeln!(text, "            return 0").expect("write");
    writeln!(text, "        }}").expect("write");
    writeln!(text, "        Kind{name}::One(value) => {{").expect("write");
    writeln!(text, "            return value").expect("write");
    writeln!(text, "        }}").expect("write");
    writeln!(
        text,
        "        Kind{name}::Pair {{ left: left, right: right }} => {{"
    )
    .expect("write");
    writeln!(text, "            return left + right").expect("write");
    writeln!(text, "        }}").expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// The larger of two numbers.").expect("write");
    writeln!(
        text,
        "pub fn largest{name}(left: i32, right: i32) -> i32 {{"
    )
    .expect("write");
    writeln!(text, "    if left > right {{").expect("write");
    writeln!(text, "        return left").expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(text, "    return right").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// The value handed in.").expect("write");
    writeln!(text, "pub fn identity{name}<T>(value: T) -> T {{").expect("write");
    writeln!(text, "    return value").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// Add the even numbers below `limit`.").expect("write");
    writeln!(text, "pub fn count_to{name}(limit: i32) -> i32 {{").expect("write");
    writeln!(text, "    let mut total = 0").expect("write");
    writeln!(text, "    let mut index = 0").expect("write");
    writeln!(text, "    while index < limit {{").expect("write");
    writeln!(text, "        if index % 2 == 0 {{").expect("write");
    writeln!(text, "            total = total + index").expect("write");
    writeln!(text, "        }} else {{").expect("write");
    writeln!(text, "            total = total - 1").expect("write");
    writeln!(text, "        }}").expect("write");
    writeln!(text, "        index = index + 1").expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(text, "    return total").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// A word for the size of `value`.").expect("write");
    writeln!(text, "pub fn describe{name}(value: i32) -> &'static str {{").expect("write");
    writeln!(text, "    match value {{").expect("write");
    writeln!(text, "        0 => {{").expect("write");
    writeln!(text, "            return \"zero\"").expect("write");
    writeln!(text, "        }}").expect("write");
    writeln!(text, "        other if other < 0 => {{").expect("write");
    writeln!(text, "            return \"negative\"").expect("write");
    writeln!(text, "        }}").expect("write");
    writeln!(text, "        other if other < 10 => {{").expect("write");
    writeln!(text, "            return \"small\"").expect("write");
    writeln!(text, "        }}").expect("write");
    writeln!(text, "        _ => {{").expect("write");
    writeln!(text, "            return \"large\"").expect("write");
    writeln!(text, "        }}").expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// Sum a pair of shapes.").expect("write");
    writeln!(
        text,
        "pub fn sum{name}(first: Kind{name}, second: Kind{name}) -> i32 {{"
    )
    .expect("write");
    writeln!(text, "    let left = classify{name}(first)").expect("write");
    writeln!(text, "    let right = classify{name}(second)").expect("write");
    writeln!(text, "    return left + right").expect("write");
    writeln!(text, "}}").expect("write");
    text
}

// ---- the server shape ---------------------------------------------------

/// The directories the port shape spreads its modules over.
const SERVER_DIRS: [&str; 6] = ["http", "fsops", "util", "jobs", "auth", "config"];

/// Modules per directory.
const SERVER_PER_DIR: usize = 10;

/// Handler records per module: the repetition that makes each file about the
/// size of a real one.
const SERVER_RECORDS: usize = 10;

/// Writes the generated package: a nested tree, `Map`/`Vec`/`String`
/// fields, `Box<dyn Trait + Send>` tables, fn-pointer fields and a generic
/// function with a `where` bound.
fn generate_server(out: &std::path::Path) {
    let src = out.join("src");
    fs::create_dir_all(&src).expect("create the source directory");
    fs::write(
        out.join("shiba.toml"),
        "[package]\nname = \"server\"\nversion = \"0.1.0\"\n",
    )
    .expect("write the manifest");
    let mut main = String::from("use std::process\n\nfn main() {\n");
    for dir in SERVER_DIRS {
        let dir_path = src.join(dir);
        fs::create_dir_all(&dir_path).expect("create a module directory");
        fs::write(
            dir_path.join("mod.shiba"),
            format!("//! The `{dir}` modules.\n"),
        )
        .expect("write the directory module");
        for index in 0..SERVER_PER_DIR {
            let name = format!("{dir}{index:02}");
            fs::write(dir_path.join(format!("{name}.shiba")), server_module(&name))
                .expect("write a module");
        }
        writeln!(main, "    {dir}::{dir}00::run(10)").expect("write");
    }
    main.push_str("    process::exit(0)\n}\n");
    fs::write(src.join("main.shiba"), main).expect("write the root module");
    println!(
        "wrote {} modules to {}",
        SERVER_DIRS.len() * SERVER_PER_DIR,
        out.display()
    );
}

/// One module of the port shape.
fn server_module(name: &str) -> String {
    let mut text = String::with_capacity(24_000);
    writeln!(
        text,
        "//! Module {name}: one request type, the handler table and the work over them."
    )
    .expect("write");
    writeln!(text).expect("write");
    writeln!(text, "use std::collections::Map").expect("write");
    writeln!(text, "use std::string::String").expect("write");
    writeln!(text, "use std::vec::Vec").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// A request this module answers.").expect("write");
    writeln!(text, "pub struct Request{name} {{").expect("write");
    writeln!(text, "    pub id: u64").expect("write");
    writeln!(text, "    pub path: String").expect("write");
    writeln!(text, "    pub headers: Map<String, String>").expect("write");
    writeln!(text, "}}").expect("write");
    for index in 0..SERVER_RECORDS {
        server_record(&mut text, name, index);
    }
    writeln!(text, "/// A value, twice.").expect("write");
    writeln!(
        text,
        "pub fn duplicate{name}<T>(value: T) -> (T, T) where T: Clone {{"
    )
    .expect("write");
    writeln!(text, "    return (value.clone(), value)").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// The work this module does.").expect("write");
    writeln!(text, "pub fn run(limit: i64) -> i64 {{").expect("write");
    writeln!(text, "    let mut request = Request{name} {{").expect("write");
    writeln!(text, "        id: 1,").expect("write");
    writeln!(text, "        path: String::from(\"/a\"),").expect("write");
    writeln!(text, "        headers: Map::new(),").expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(
        text,
        "    request.headers.insert(String::from(\"host\"), String::from(\"here\"))"
    )
    .expect("write");
    writeln!(text, "    let table = table{name}0()").expect("write");
    writeln!(text, "    let mut total: i64 = 0").expect("write");
    writeln!(text, "    for handler in &table {{").expect("write");
    writeln!(text, "        match handler.handle(&request) {{").expect("write");
    writeln!(
        text,
        "            Reply{name}0::Done(text) => {{ total = total + text.len() as i64 }}"
    )
    .expect("write");
    writeln!(
        text,
        "            Reply{name}0::Missing => {{ total = total + 1 }}"
    )
    .expect("write");
    writeln!(
        text,
        "            Reply{name}0::Failed(code) => {{ total = total + code as i64 }}"
    )
    .expect("write");
    writeln!(text, "        }}").expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(text, "    let mut index: i64 = 0").expect("write");
    writeln!(text, "    while index < limit {{").expect("write");
    writeln!(text, "        total = total + index").expect("write");
    writeln!(text, "        index = index + 1").expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(text, "    return total").expect("write");
    writeln!(text, "}}").expect("write");
    text
}

/// One handler record: an enum, a trait, an impl of it, a fn-pointer field
/// and the boxed table that holds them.
fn server_record(text: &mut String, name: &str, index: usize) {
    writeln!(text, "/// What handler {index} answers.").expect("write");
    writeln!(text, "pub enum Reply{name}{index} {{").expect("write");
    writeln!(text, "    Done(String)").expect("write");
    writeln!(text, "    Missing").expect("write");
    writeln!(text, "    Failed(u32)").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// Anything the table can hold.").expect("write");
    writeln!(text, "pub trait Handler{name}{index} {{").expect("write");
    writeln!(
        text,
        "    fn handle(&self, request: &Request{name}) -> Reply{name}{index}"
    )
    .expect("write");
    writeln!(text, "    fn label(&self) -> &'static str").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// Answers with the path it was given.").expect("write");
    writeln!(text, "pub struct Echo{name}{index} {{").expect("write");
    writeln!(text, "    prefix: String").expect("write");
    writeln!(text, "    accept: fn(String) -> bool").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "impl Echo{name}{index} {{").expect("write");
    writeln!(text, "    /// An echo that answers every non-empty path.").expect("write");
    writeln!(text, "    pub fn new(prefix: &str) -> Echo{name}{index} {{").expect("write");
    writeln!(text, "        return Echo{name}{index} {{").expect("write");
    writeln!(text, "            prefix: String::from(prefix),").expect("write");
    writeln!(text, "            accept: accept{name}{index},").expect("write");
    writeln!(text, "        }}").expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// Whether the path is one the echo answers.").expect("write");
    writeln!(text, "fn accept{name}{index}(path: String) -> bool {{").expect("write");
    writeln!(text, "    return path.len() > 0").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "impl Handler{name}{index} for Echo{name}{index} {{").expect("write");
    writeln!(
        text,
        "    fn handle(&self, request: &Request{name}) -> Reply{name}{index} {{"
    )
    .expect("write");
    writeln!(text, "        let accept = self.accept").expect("write");
    writeln!(text, "        if !accept(request.path.clone()) {{").expect("write");
    writeln!(text, "            return Reply{name}{index}::Missing").expect("write");
    writeln!(text, "        }}").expect("write");
    writeln!(
        text,
        "        let text = format(\"{{}}{{}}\", self.prefix, request.path)"
    )
    .expect("write");
    writeln!(text, "        if text.len() > 0 {{").expect("write");
    writeln!(text, "            return Reply{name}{index}::Done(text)").expect("write");
    writeln!(text, "        }}").expect("write");
    writeln!(text, "        return Reply{name}{index}::Failed(404)").expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(text, "    fn label(&self) -> &'static str {{").expect("write");
    writeln!(text, "        return \"echo\"").expect("write");
    writeln!(text, "    }}").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
    writeln!(text, "/// The boxed handlers this module serves.").expect("write");
    writeln!(
        text,
        "pub fn table{name}{index}() -> Vec<Box<dyn Handler{name}{index} + Send>> {{"
    )
    .expect("write");
    writeln!(
        text,
        "    let mut table: Vec<Box<dyn Handler{name}{index} + Send>> = Vec::new()"
    )
    .expect("write");
    writeln!(
        text,
        "    table.push(Box::new(Echo{name}{index}::new(\"a\")))"
    )
    .expect("write");
    writeln!(
        text,
        "    table.push(Box::new(Echo{name}{index}::new(\"b\")))"
    )
    .expect("write");
    writeln!(text, "    return table").expect("write");
    writeln!(text, "}}").expect("write");
    writeln!(text).expect("write");
}
