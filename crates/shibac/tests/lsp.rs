//! `shibac lsp` driven over stdio.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// A server that says nothing for this long hangs. A loaded machine is slow, but not that slow.
const TIMEOUT: Duration = Duration::from_mins(5);

struct Client {
    child: Child,
    stdin: ChildStdin,
    messages: Receiver<Value>,
    next_id: i64,
}

impl Client {
    fn start(dir: &Path) -> Client {
        Client::spawn(dir, None, &[])
    }

    /// A server that publishes the accepted spellings too.
    fn canonical(dir: &Path) -> Client {
        Client::spawn(dir, None, &["--canonical"])
    }

    /// A server with `SHIBA_TIMINGS=1` whose stderr lines are collected.
    fn timed(dir: &Path) -> (Client, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        (Client::spawn(dir, Some(Arc::clone(&lines)), &[]), lines)
    }

    fn spawn(dir: &Path, timings: Option<Arc<Mutex<Vec<String>>>>, args: &[&str]) -> Client {
        Client::spawn_env(dir, timings, args, &[])
    }

    fn spawn_env(
        dir: &Path,
        timings: Option<Arc<Mutex<Vec<String>>>>,
        args: &[&str],
        env: &[(&str, &Path)],
    ) -> Client {
        let mut command = crate::shibac_cmd();
        command
            .env_remove("SHIBA_TARGET_DIR")
            .envs(env.iter().copied())
            .current_dir(dir)
            .args(args)
            .arg("lsp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        match &timings {
            Some(_) => {
                command.env("SHIBA_TIMINGS", "1").stderr(Stdio::piped());
            }
            None => {
                command.stderr(Stdio::inherit());
            }
        }
        let mut child = command.spawn().expect("spawn shibac lsp");
        if let Some(lines) = timings {
            let stderr = BufReader::new(child.stderr.take().expect("stderr"));
            std::thread::spawn(move || {
                for line in stderr.lines().map_while(Result::ok) {
                    lines
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(line);
                }
            });
        }
        let stdin = child.stdin.take().expect("stdin");
        let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let (sender, messages) = channel();
        std::thread::spawn(move || loop {
            let mut length = 0;
            loop {
                let mut line = String::new();
                if stdout.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                if let Some(value) = line.strip_prefix("Content-Length: ") {
                    length = value.parse().expect("length");
                }
            }
            let mut body = vec![0; length];
            if stdout.read_exact(&mut body).is_err() {
                return;
            }
            let value = serde_json::from_slice(&body).expect("json body");
            if sender.send(value).is_err() {
                return;
            }
        });
        Client {
            child,
            stdin,
            messages,
            next_id: 1,
        }
    }

    fn send(&mut self, message: &Value) {
        let body = message.to_string();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).expect("write");
        self.stdin.flush().expect("flush");
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let message = self.recv();
            if message["id"] == json!(id) {
                return message;
            }
        }
    }

    fn recv(&self) -> Value {
        self.messages
            .recv_timeout(TIMEOUT)
            .expect("a message from the server in time")
    }

    /// The next message, or `None` after `wait` of silence.
    fn recv_within(&self, wait: Duration) -> Option<Value> {
        self.messages.recv_timeout(wait).ok()
    }

    /// Initialize and open `uri` with `text`, returning its first diagnostics.
    fn open(&mut self, uri: &str, text: &str) -> Vec<Value> {
        client_init(self);
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": uri, "languageId": "shiba", "version": 1, "text": text}}),
        );
        self.diagnostics(uri)
    }

    /// The next diagnostics published for `uri`.
    fn diagnostics(&self, uri: &str) -> Vec<Value> {
        loop {
            let message = self.recv();
            if message["method"] == "textDocument/publishDiagnostics"
                && message["params"]["uri"] == uri
            {
                return message["params"]["diagnostics"]
                    .as_array()
                    .expect("array")
                    .clone();
            }
        }
    }
}

#[test]
fn a_body_edit_reuses_the_resident_front_end() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    let program = |body: &str| {
        format!(
            "fn helper(x: i32) -> i32 {{\n    {body}\n}}\n\nfn main() {{\n    println(\"{{}}\", helper(1))\n}}\n"
        )
    };
    fs::write(dir.path().join("src/main.shiba"), program("x + 1")).expect("main");
    let uri = file_uri(&dir.path().join("src/main.shiba"));
    let (mut client, lines) = Client::timed(dir.path());
    assert_eq!(client.open(&uri, &program("x + 1")), Vec::<Value>::new());
    // The first check has nothing to reuse; the ones after a body edit do.
    let resident_lines = || -> Vec<String> {
        lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|line| line.starts_with("resident"))
            .cloned()
            .collect()
    };
    for (version, body) in [(2, "x + 2"), (3, "x + 3")] {
        client.notify(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": uri, "version": version},
                "contentChanges": [{"text": program(body)}],
            }),
        );
        assert_eq!(client.diagnostics(&uri), Vec::<Value>::new());
        let deadline = Instant::now() + Duration::from_secs(30);
        let want = usize::try_from(version).expect("count");
        while resident_lines().len() < want && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let seen = resident_lines();
        assert_eq!(seen.len(), want, "{seen:?}");
        assert!(
            seen.last()
                .expect("a resident line")
                .contains("resolve true"),
            "the check after a body edit did not reuse the front end: {seen:?}"
        );
    }
    client.notify(
        "textDocument/didClose",
        json!({"textDocument": {"uri": uri}}),
    );
    exit(client);
}

#[test]
fn lsp_reports_diagnostics_formats_and_exits() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    let good = "fn main() {}\n";
    fs::write(dir.path().join("src/main.shiba"), good).expect("main");
    let uri = file_uri(&dir.path().join("src/main.shiba"));
    let mut client = Client::start(dir.path());

    let init = client.request(
        "initialize",
        json!({"processId": null, "rootUri": null, "capabilities": {}}),
    );
    let caps = &init["result"]["capabilities"];
    assert_eq!(caps["textDocumentSync"]["change"], 1, "{init}");
    assert_eq!(caps["documentFormattingProvider"], true, "{init}");
    client.notify("initialized", json!({}));

    assert_eq!(caps["hoverProvider"], true, "{init}");
    assert_eq!(caps["definitionProvider"], true, "{init}");
    let unknown = client.request("textDocument/semanticTokens/full", json!({}));
    assert_eq!(unknown["error"]["code"], -32601, "{unknown}");

    let broken = "fn main() {\n    let x: i32 = true\n}\n";
    client.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "shiba", "version": 1, "text": broken}}),
    );
    let diags = client.diagnostics(&uri);
    let diag = diags
        .iter()
        .find(|diag| diag["code"] == "E0710")
        .unwrap_or_else(|| panic!("no E0710 in {diags:?}"));
    assert_eq!(diag["severity"], 1);
    assert_eq!(diag["source"], "shibac");
    assert_eq!(
        diag["range"],
        json!({"start": {"line": 1, "character": 17}, "end": {"line": 1, "character": 21}})
    );

    client.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 2}, "contentChanges": [{"text": good}]}),
    );
    assert_eq!(client.diagnostics(&uri), Vec::<Value>::new());

    let messy = "fn main(){\nreturn\n}\n";
    client.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": uri, "version": 3}, "contentChanges": [{"text": messy}]}),
    );
    client.diagnostics(&uri);
    let edits = client.request(
        "textDocument/formatting",
        json!({"textDocument": {"uri": uri}, "options": {"tabSize": 4, "insertSpaces": true}}),
    );
    let edits = edits["result"].as_array().expect("edits").clone();
    assert_eq!(edits.len(), 1, "{edits:?}");
    // A bare `return` that ends a body is the type checker's to drop.
    assert_eq!(edits[0]["newText"], "fn main() {\n    return\n}\n");
    assert_eq!(
        edits[0]["range"],
        json!({"start": {"line": 0, "character": 0}, "end": {"line": 3, "character": 0}})
    );

    client.notify(
        "textDocument/didClose",
        json!({"textDocument": {"uri": uri}}),
    );
    assert_eq!(client.diagnostics(&uri), Vec::<Value>::new());

    let shutdown = client.request("shutdown", Value::Null);
    assert_eq!(shutdown["result"], Value::Null, "{shutdown}");
    client.notify("exit", Value::Null);
    let status = client.child.wait().expect("wait");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn lsp_answers_malformed_json_and_exits_1_without_shutdown() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut client = Client::start(dir.path());
    let body = "{not json";
    write!(client.stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).expect("write");
    client.stdin.flush().expect("flush");
    let reply = client.recv();
    assert_eq!(reply["error"]["code"], -32700, "{reply}");
    client.notify("exit", Value::Null);
    let status = client.child.wait().expect("wait");
    assert_eq!(status.code(), Some(1));
}

/// The `file:` URI of `path`: `file:///C:/x` on Windows, `file:///x` elsewhere.
fn file_uri(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if text.starts_with('/') {
        format!("file://{text}")
    } else {
        format!("file:///{text}")
    }
}

fn client_init(client: &mut Client) {
    let init = client.request(
        "initialize",
        json!({"processId": null, "rootUri": null, "capabilities": {}}),
    );
    assert!(init["result"]["capabilities"].is_object(), "{init}");
    client.notify("initialized", json!({}));
}

/// A package `app` in a tempdir whose `src/main.shiba` is `main`.
fn package(main: &str) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    let path = dir.path().join("src/main.shiba");
    fs::write(&path, main).expect("main");
    let uri = file_uri(&path);
    (dir, uri)
}

fn exit(mut client: Client) {
    client.request("shutdown", Value::Null);
    client.notify("exit", Value::Null);
    assert_eq!(client.child.wait().expect("wait").code(), Some(0));
}

const PROGRAM: &str = "/// Adds one.
fn add_one(n: u64) -> u64 {
    n + 1
}

fn main() {
    let x: u64 = add_one(2)
    let s = String::new()
    let y = x + s.len() as u64
}
";

const FIELDS: &str = "struct Point {
    x: i32
    y: i32
}

fn first_of<T>(a: T, b: T) -> T where T: Clone {
    a
}

fn main() {
    let p = Point { x: 1, y: 2 }
    let b: Box<Point> = Box::new(Point { x: 3, y: 4 })
    let a: Arc<Point> = Arc::new(Point { x: 5, y: 6 })
    let one = b.x
    let two = a.y
    let three = first_of(1, 2)
}
";

#[test]
fn lsp_finds_fields_through_box_and_deref() {
    let (dir, uri) = package(FIELDS);
    let mut client = Client::start(dir.path());
    assert_eq!(client.open(&uri, FIELDS), Vec::<Value>::new());
    let at = |line: u32, character: u32| json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}});
    let hover = |client: &mut Client, line, character| {
        let reply = client.request("textDocument/hover", at(line, character));
        reply["result"]["contents"]["value"]
            .as_str()
            .unwrap_or_else(|| panic!("no hover in {reply}"))
            .to_string()
    };

    // `x` through a `Box<Point>` and `y` through an `Arc<Point>`.
    let x = hover(&mut client, 13, 16);
    assert!(x.contains("x: i32"), "{x}");
    let y = hover(&mut client, 14, 16);
    assert!(y.contains("y: i32"), "{y}");
    let def = client.request("textDocument/definition", at(13, 16));
    assert_eq!(def["result"]["range"]["start"]["line"], 1, "{def}");

    // A generic function names its parameters and prints its bounds.
    let sig = hover(&mut client, 15, 17);
    assert!(sig.contains("fn first_of<T>(a: T, b: T) -> T"), "{sig}");
    assert!(sig.contains("where T: Clone"), "{sig}");

    exit(client);
}

#[test]
fn lsp_hovers_types_and_finds_definitions() {
    let (dir, uri) = package(PROGRAM);
    let mut client = Client::start(dir.path());
    assert_eq!(client.open(&uri, PROGRAM), Vec::<Value>::new());
    let at = |line: u32, character: u32| json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}});
    let hover = |client: &mut Client, line, character| {
        let reply = client.request("textDocument/hover", at(line, character));
        reply["result"]["contents"]["value"]
            .as_str()
            .unwrap_or_else(|| panic!("no hover in {reply}"))
            .to_string()
    };

    // `x` in `let y = x + ...`
    let x = hover(&mut client, 8, 12);
    assert!(x.contains("x: u64"), "{x}");
    // `s` where it is bound
    let s = hover(&mut client, 7, 8);
    assert!(s.contains("String"), "{s}");
    // `add_one` at its call: signature and doc comment
    let call = hover(&mut client, 6, 18);
    assert!(call.contains("fn add_one(n: u64) -> u64"), "{call}");
    assert!(call.contains("Adds one."), "{call}");
    // Whitespace has nothing.
    let blank = client.request("textDocument/hover", at(4, 0));
    assert_eq!(blank["result"], Value::Null, "{blank}");

    let def = client.request("textDocument/definition", at(8, 12));
    assert_eq!(def["result"]["uri"], uri, "{def}");
    assert_eq!(def["result"]["range"]["start"]["line"], 6, "{def}");
    let def = client.request("textDocument/definition", at(6, 18));
    assert_eq!(def["result"]["uri"], uri, "{def}");
    assert_eq!(
        def["result"]["range"],
        json!({"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 10}}),
        "{def}"
    );
    // `len` is defined in `std`.
    let def = client.request("textDocument/definition", at(8, 18));
    let target = def["result"]["uri"].as_str().unwrap_or_default();
    assert!(target.contains("/std/src/"), "{def}");

    exit(client);
}

#[test]
fn lsp_debounces_changes() {
    let good = "fn main() {}\n";
    let (dir, uri) = package(good);
    let mut client = Client::start(dir.path());
    assert_eq!(client.open(&uri, good), Vec::<Value>::new());

    // Version `v` puts the error on line `v`.
    let changes = 5;
    for version in 1..=changes {
        let mut text = String::from("fn main() {\n");
        for _ in 1..version {
            text.push_str("    let _ = 1\n");
        }
        text.push_str("    let x: i32 = true\n}\n");
        client.notify(
            "textDocument/didChange",
            json!({"textDocument": {"uri": uri, "version": version + 1}, "contentChanges": [{"text": text}]}),
        );
    }
    let mut published = vec![client.diagnostics(&uri)];
    while let Some(message) = client.recv_within(Duration::from_millis(1500)) {
        if message["method"] == "textDocument/publishDiagnostics" && message["params"]["uri"] == uri
        {
            let diags = message["params"]["diagnostics"].as_array().expect("array");
            published.push(diags.clone());
        }
    }
    assert!(published.len() < changes, "{published:?}");
    let last = published.last().expect("a publish");
    assert_eq!(last.len(), 1, "{last:?}");
    assert_eq!(last[0]["code"], "E0710");
    assert_eq!(last[0]["range"]["start"]["line"], changes, "{last:?}");

    exit(client);
}

#[test]
fn lsp_checks_a_file_outside_any_package() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("loose.shiba");
    let text = "fn main() {\n    let x: i32 = true\n}\n";
    fs::write(&path, text).expect("file");
    let uri = file_uri(&path);
    let mut client = Client::start(dir.path());
    let diags = client.open(&uri, text);
    assert!(
        diags.iter().any(|diag| diag["code"] == "E0710"),
        "{diags:?}"
    );

    let hover = client.request(
        "textDocument/hover",
        json!({"textDocument": {"uri": uri}, "position": {"line": 1, "character": 8}}),
    );
    assert!(
        hover["result"]["contents"]["value"]
            .as_str()
            .is_some_and(|value| value.contains("i32")),
        "{hover}"
    );
    exit(client);
}

/// A file that does not compile still answers hover and definition: the
/// editor's index is built from what did check, not from nothing.
const BROKEN: &str = "fn good(n: i32) -> i32 {
    n + 1
}

fn syntax_error() {
    let x = = 1
}

fn type_error() {
    let wrong: i32 = true
}

fn main() {
    let ok: i32 = good(2)
}
";

#[test]
fn lsp_indexes_a_package_with_errors() {
    let (dir, uri) = package(BROKEN);
    let mut client = Client::start(dir.path());
    let diags = client.open(&uri, BROKEN);
    // The syntax error is reported; hover still answers, which is the point.
    assert!(
        diags.iter().any(|diag| diag["code"] == "E0010"),
        "{diags:?}"
    );
    let at = |line: u32, character: u32| json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}});
    let hover = |client: &mut Client, line, character| {
        let reply = client.request("textDocument/hover", at(line, character));
        reply["result"]["contents"]["value"]
            .as_str()
            .unwrap_or_else(|| panic!("no hover at {line}:{character} in {reply}"))
            .to_string()
    };

    // `good` at its call site: a signature, though another fn has a syntax
    // error and a third a type error.
    let sig = hover(&mut client, 13, 18);
    assert!(sig.contains("fn good(n: i32) -> i32"), "{sig}");
    // The local in the function that does check.
    let ok = hover(&mut client, 13, 8);
    assert!(ok.contains("i32"), "{ok}");
    let def = client.request("textDocument/definition", at(13, 18));
    assert_eq!(def["result"]["range"]["start"]["line"], 0, "{def}");
    exit(client);
}

const SHORTHAND: &str = "struct Point {
    x: i32
}

fn main() {
    let x = &1
    let p = Point { x: x + 1 }
    println(\"{}\", p.x)
}
";

#[test]
fn lsp_offers_the_certain_fix_as_a_code_action() {
    let (dir, uri) = package(SHORTHAND);
    let mut client = Client::canonical(dir.path());
    let diagnostics = client.open(&uri, SHORTHAND);
    let warning = diagnostics
        .iter()
        .find(|diag| diag["code"] == "W0006")
        .unwrap_or_else(|| panic!("no W0006 in {diagnostics:?}"));
    // The fix travels with the diagnostic, so a client that never asks for a
    // code action still sees it.
    assert_eq!(warning["data"]["fixes"][0]["confidence"], "certain");
    assert_eq!(warning["data"]["fixes"][0]["text"], "*");
    assert_eq!(
        warning["codeDescription"]["href"],
        "command:shibac.explain?W0006"
    );
    let range = warning["range"].clone();
    let reply = client.request(
        "textDocument/codeAction",
        json!({"textDocument": {"uri": uri}, "range": range, "context": {"diagnostics": []}}),
    );
    let actions = reply["result"]
        .as_array()
        .unwrap_or_else(|| panic!("no actions in {reply}"));
    let quick: Vec<&Value> = actions
        .iter()
        .filter(|action| action["kind"] == "quickfix")
        .collect();
    assert_eq!(quick.len(), 1, "{actions:?}");
    assert_eq!(quick[0]["title"], "W0006: insert `*`");
    assert_eq!(quick[0]["isPreferred"], true);
    let changes = &quick[0]["edit"]["changes"][&uri];
    assert_eq!(changes[0]["newText"], "*", "{changes}");
    assert_eq!(
        changes[0]["range"]["start"], changes[0]["range"]["end"],
        "an insert is an empty range: {changes}"
    );
    // The whole file's certain fixes are one more action.
    let all = actions
        .iter()
        .find(|action| action["kind"] == "source.fixAll")
        .unwrap_or_else(|| panic!("no source.fixAll in {actions:?}"));
    assert_eq!(all["edit"]["changes"][&uri][0]["newText"], "*");
    exit(client);
}

/// An accepted spelling is not published, but `source.fixAll` still
/// carries its fix.
#[test]
fn lsp_leaves_accepted_spellings_unpublished() {
    let (dir, uri) = package(SHORTHAND);
    let mut client = Client::start(dir.path());
    let diagnostics = client.open(&uri, SHORTHAND);
    assert!(
        diagnostics.iter().all(|diag| diag["code"] != "W0006"),
        "{diagnostics:?}"
    );
    let reply = client.request(
        "textDocument/codeAction",
        json!({
            "textDocument": {"uri": uri},
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
            "context": {"diagnostics": []}
        }),
    );
    let actions = reply["result"]
        .as_array()
        .unwrap_or_else(|| panic!("no actions in {reply}"));
    let all = actions
        .iter()
        .find(|action| action["kind"] == "source.fixAll")
        .unwrap_or_else(|| panic!("no source.fixAll in {actions:?}"));
    assert_eq!(all["edit"]["changes"][&uri][0]["newText"], "*");
    exit(client);
}

const TRUNCATING: &str = "struct AppError {
    message: String
}

impl AppError {
    fn new(message: String) -> AppError {
        AppError { message: message }
    }
}

fn first(x: u64) -> Result<u32, AppError> {
    Ok(x as u32)
}

fn second(x: u64) -> Result<u8, AppError> {
    Ok(x as u8)
}

fn main() {
    println(\"{} {}\", first(1).is_ok(), second(2).is_ok())
}
";

/// A cast may mean the value it gives, so `source.fixAll` leaves it.
#[test]
fn lsp_fix_all_leaves_casts() {
    let (dir, uri) = package(TRUNCATING);
    let mut client = Client::start(dir.path());
    let diagnostics = client.open(&uri, TRUNCATING);
    let sites = diagnostics
        .iter()
        .filter(|diag| diag["code"] == "W0008")
        .count();
    assert_eq!(sites, 2, "{diagnostics:?}");
    let reply = client.request(
        "textDocument/codeAction",
        json!({
            "textDocument": {"uri": uri},
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
            "context": {"diagnostics": []}
        }),
    );
    let actions = reply["result"]
        .as_array()
        .unwrap_or_else(|| panic!("no actions in {reply}"));
    assert!(
        actions
            .iter()
            .all(|action| action["kind"] != "source.fixAll"),
        "{actions:?}"
    );
    exit(client);
}

const USES: &str = "struct Point {
    x: i32
    y: i32
}

impl Point {
    /// The sum of the coordinates.
    fn total(&self) -> i32 {
        self.x + self.y
    }
}

fn main() {
    let p = Point { x: 1, y: 2 }
    let first = p.x
    let second = p.x
    let sum = p.total()
    println(\"{first} {second} {sum}\")
}
";

#[test]
fn lsp_finds_references_and_highlights() {
    let (dir, uri) = package(USES);
    let mut client = Client::start(dir.path());
    assert_eq!(client.open(&uri, USES), Vec::<Value>::new());
    let at = |line: u32, character: u32| json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}});
    let count = |client: &mut Client, line: u32, character: u32, include: bool| {
        let reply = client.request(
            "textDocument/references",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": line, "character": character},
                "context": {"includeDeclaration": include},
            }),
        );
        reply["result"]
            .as_array()
            .unwrap_or_else(|| panic!("no references in {reply}"))
            .len()
    };
    // `p` is bound on line 13 and read on 14, 15 and 16.
    assert_eq!(count(&mut client, 13, 8, true), 4);
    assert_eq!(count(&mut client, 13, 8, false), 3);
    // Field `x`: its declaration, the struct literal, two reads and `self.x`.
    assert_eq!(count(&mut client, 14, 18, true), 5);
    assert_eq!(count(&mut client, 14, 18, false), 4);
    // `total` is defined once and called once.
    let method = client.request("textDocument/references", at(16, 16));
    let list = method["result"].as_array().expect("references");
    assert_eq!(list.len(), 2, "the definition and the call: {method}");
    let def_line = list
        .iter()
        .map(|location| location["range"]["start"]["line"].as_u64().unwrap())
        .min();
    assert_eq!(def_line, Some(7), "{method}");
    // Highlights stay in the file and are all reads.
    let highlight = client.request("textDocument/documentHighlight", at(13, 8));
    let list = highlight["result"].as_array().expect("highlights");
    assert!(list.iter().all(|item| item["kind"] == 2), "{highlight}");
    assert_eq!(list.len(), 4, "{highlight}");
    // A blank has no references.
    let blank = client.request("textDocument/references", at(4, 0));
    assert_eq!(blank["result"], Value::Null, "{blank}");
    exit(client);
}

const SHAPES: &str = "/// A point.
struct Point {
    x: i32
    y: i32
}

enum Shape {
    Circle(i32)
    Empty
}

trait Area {
    fn area(&self) -> i32
}

const LIMIT: i32 = 10

impl Point {
    /// The sum of the coordinates.
    fn total(&self) -> i32 {
        self.x + self.y
    }
}

fn main() {
    let p = Point { x: 1, y: 2 }
    println(\"{}\", p.total())
}
";

#[test]
fn lsp_lists_document_and_workspace_symbols() {
    let (dir, uri) = package(SHAPES);
    let mut client = Client::start(dir.path());
    assert_eq!(client.open(&uri, SHAPES), Vec::<Value>::new());
    let reply = client.request(
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": uri}}),
    );
    let symbols = reply["result"]
        .as_array()
        .unwrap_or_else(|| panic!("no symbols in {reply}"));
    let names: Vec<&str> = symbols
        .iter()
        .filter_map(|symbol| symbol["name"].as_str())
        .collect();
    assert_eq!(names, ["Point", "Shape", "Area", "LIMIT", "Point", "main"]);
    // A struct's fields are children with the Field kind.
    let point = &symbols[0];
    assert_eq!(point["kind"], 23);
    let fields = point["children"].as_array().expect("fields");
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0]["name"], "x");
    assert_eq!(fields[0]["kind"], 8);
    assert!(fields[0]["detail"]
        .as_str()
        .unwrap_or_default()
        .contains("i32"));
    // An enum's variants are EnumMember children.
    let shape = &symbols[1];
    assert_eq!(shape["kind"], 10);
    assert_eq!(shape["children"][0]["name"], "Circle");
    assert_eq!(shape["children"][0]["kind"], 22);
    // A trait's members are children; the impl's methods too.
    assert_eq!(symbols[2]["kind"], 11);
    assert_eq!(symbols[2]["children"][0]["name"], "area");
    assert_eq!(symbols[4]["kind"], 5);
    assert_eq!(symbols[4]["children"][0]["name"], "total");
    // The selection range is the name, inside the item's range.
    let selection = &symbols[0]["selectionRange"];
    assert_eq!(selection["start"]["line"], 1, "{reply}");
    assert!(
        selection["end"]["character"].as_u64().unwrap()
            > selection["start"]["character"].as_u64().unwrap()
    );

    // `workspace/symbol` searches every analysed unit.
    let reply = client.request("workspace/symbol", json!({"query": "tot"}));
    let found = reply["result"]
        .as_array()
        .unwrap_or_else(|| panic!("no workspace symbols in {reply}"));
    // The query is a substring match, so `std` may answer with a name of its
    // own (`SpaceInfo::total`); the fixture's `total` is the one here.
    let mine: Vec<&serde_json::Value> = found
        .iter()
        .filter(|symbol| symbol["location"]["uri"] == uri)
        .collect();
    assert_eq!(mine.len(), 1, "{reply}");
    assert_eq!(mine[0]["name"], "total");
    assert_eq!(mine[0]["kind"], 12);
    assert_eq!(mine[0]["containerName"], "Point");
    let reply = client.request("workspace/symbol", json!({"query": "ZZZ"}));
    assert_eq!(reply["result"], json!([]), "{reply}");
    exit(client);
}

const AREAS: &str = "trait Area {
    fn area(&self) -> i32
}

struct Square {
    side: i32
}

impl Area for Square {
    fn area(&self) -> i32 {
        self.side * self.side
    }
}

struct Rect {
    w: i32
    h: i32
}

impl Area for Rect {
    fn area(&self) -> i32 {
        self.w * self.h
    }
}

fn measure(s: &Square) -> i32 {
    s.area()
}

fn main() {
    let s = Square { side: 2 }
    let r = Rect { w: 2, h: 3 }
    let a = measure(&s)
    println(\"{a} {} {}\", r.area(), s.area())
}
";

#[test]
fn lsp_finds_implementations_and_call_hierarchy() {
    let (dir, uri) = package(AREAS);
    let mut client = Client::start(dir.path());
    assert_eq!(client.open(&uri, AREAS), Vec::<Value>::new());
    let at = |line: u32, character: u32| json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}});

    // The trait's `area` is implemented twice.
    let reply = client.request("textDocument/implementation", at(1, 7));
    let found = reply["result"]
        .as_array()
        .unwrap_or_else(|| panic!("no implementations in {reply}"));
    assert_eq!(found.len(), 2, "{reply}");
    let lines: Vec<u64> = found
        .iter()
        .map(|location| location["range"]["start"]["line"].as_u64().unwrap())
        .collect();
    assert_eq!(lines, [9, 20], "{reply}");

    // `measure` is called once, from `main`.
    let reply = client.request("textDocument/prepareCallHierarchy", at(25, 3));
    let items = reply["result"]
        .as_array()
        .unwrap_or_else(|| panic!("no call item in {reply}"));
    assert_eq!(items[0]["name"], "measure", "{reply}");
    let item = items[0].clone();
    let reply = client.request("callHierarchy/incomingCalls", json!({"item": item.clone()}));
    let calls = reply["result"]
        .as_array()
        .unwrap_or_else(|| panic!("no incoming calls in {reply}"));
    assert_eq!(calls.len(), 1, "item {item} reply {reply}");
    assert_eq!(calls[0]["from"]["name"], "main", "{reply}");
    assert_eq!(calls[0]["fromRanges"][0]["start"]["line"], 32, "{reply}");

    // `measure` calls `area` once.
    let reply = client.request("textDocument/prepareCallHierarchy", at(25, 3));
    let item = reply["result"][0].clone();
    let reply = client.request("callHierarchy/outgoingCalls", json!({"item": item}));
    let calls = reply["result"]
        .as_array()
        .unwrap_or_else(|| panic!("no outgoing calls in {reply}"));
    assert_eq!(calls.len(), 1, "{reply}");
    assert_eq!(calls[0]["to"]["name"], "area", "{reply}");
    assert_eq!(calls[0]["fromRanges"][0]["start"]["line"], 26, "{reply}");
    exit(client);
}

const CALLS: &str = "/// Adds two numbers.
fn add(a: i32, b: i32) -> i32 {
    a + b
}

struct Point {
    x: i32
    y: i32
}

impl Point {
    /// The sum of the coordinates.
    fn total(&self, scale: i32) -> i32 {
        (self.x + self.y) * scale
    }
}

fn main() {
    let p = Point { x: 1, y: 2 }
    let sum = add(1, 2)
    let big = p.total(3)
    println(\"{} {}\", sum + 1, big + 1)
}
";

#[test]
fn lsp_offers_signatures_and_completions() {
    let (dir, uri) = package(CALLS);
    let mut client = Client::start(dir.path());
    assert_eq!(client.open(&uri, CALLS), Vec::<Value>::new());
    let at = |line: u32, character: u32| json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}});
    // Inside `add(1, 2)`, after the comma: the second parameter is active.
    let reply = client.request("textDocument/signatureHelp", at(19, 21));
    let signature = &reply["result"]["signatures"][0];
    assert!(
        signature["label"]
            .as_str()
            .unwrap_or_default()
            .starts_with("fn add(a: i32, b: i32)"),
        "{reply}"
    );
    assert_eq!(reply["result"]["activeParameter"], 1, "{reply}");
    assert_eq!(signature["parameters"][0]["label"], "a: i32", "{reply}");
    // Before the comma, the first parameter is.
    let reply = client.request("textDocument/signatureHelp", at(19, 19));
    assert_eq!(reply["result"]["activeParameter"], 0, "{reply}");
    // A method call reports its own signature.
    let reply = client.request("textDocument/signatureHelp", at(20, 22));
    assert!(
        reply["result"]["signatures"][0]["label"]
            .as_str()
            .unwrap_or_default()
            .contains("fn total(self: &Point, scale: i32) -> i32"),
        "{reply}"
    );
    // Outside a call there is no signature.
    let reply = client.request("textDocument/signatureHelp", at(4, 0));
    assert_eq!(reply["result"], Value::Null, "{reply}");

    // After `.` the receiver's methods are offered.
    let dot = CALLS.lines().nth(20).unwrap().find("p.total").unwrap() + 2;
    let reply = client.request(
        "textDocument/completion",
        at(20, u32::try_from(dot).unwrap()),
    );
    let items = reply["result"].as_array().expect("completions");
    let total = items
        .iter()
        .find(|item| item["label"] == "total")
        .unwrap_or_else(|| panic!("no `total` in {reply}"));
    assert!(total["detail"]
        .as_str()
        .unwrap_or_default()
        .contains("fn total("));
    // In an expression, the locals and the file's items are offered.
    let reply = client.request("textDocument/completion", at(21, 24));
    let items = reply["result"].as_array().expect("completions");
    for name in ["add", "Point", "p", "sum", "return"] {
        assert!(
            items.iter().any(|item| item["label"] == name),
            "{name} missing from {reply}"
        );
    }
    exit(client);
}

/// One session the way a coding agent uses it — find the symbol, read the fix,
/// apply it, and end with no diagnostics.
#[test]
fn lsp_serves_a_whole_agent_session() {
    let broken = "struct Point {
    x: i32
}

fn main() {
    let x = &1
    let p = Point { x: x + 1 }
    println(\"{}\", p.x)
}
";
    let fixed = "struct Point {
    x: i32
}

fn main() {
    let x = &1
    let p = Point { x: *x + 1 }
    println(\"{}\", p.x)
}
";
    let (dir, uri) = package(broken);
    let mut client = Client::canonical(dir.path());
    let diagnostics = client.open(&uri, broken);
    let warning = diagnostics
        .iter()
        .find(|diag| diag["code"] == "W0006")
        .unwrap_or_else(|| panic!("no W0006 in {diagnostics:?}"));

    // The symbol is where the agent expects it.
    let reply = client.request(
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": uri}}),
    );
    assert_eq!(reply["result"][0]["name"], "Point", "{reply}");
    // The fix is on the diagnostic, and the code action carries the edit.
    let reply = client.request(
        "textDocument/codeAction",
        json!({
            "textDocument": {"uri": uri},
            "range": warning["range"],
            "context": {"diagnostics": []},
        }),
    );
    let action = reply["result"]
        .as_array()
        .and_then(|actions| actions.iter().find(|action| action["kind"] == "quickfix"))
        .unwrap_or_else(|| panic!("no quickfix in {reply}"))
        .clone();
    let edit = &action["edit"]["changes"][&uri][0];
    assert_eq!(edit["newText"], "*", "{action}");

    // Apply it the way a client does and re-open: the file is clean.
    let at = edit["range"]["start"]["character"].as_u64().unwrap() as usize;
    let line = CALLS_FIX_LINE;
    let mut text = broken.to_string();
    let offset = text
        .lines()
        .take(line)
        .map(|line| line.len() + 1)
        .sum::<usize>()
        + at;
    text.insert(offset, '*');
    assert_eq!(text, fixed, "the edit lands where the fix says");
    let diagnostics = client.open(&uri, &text);
    assert!(
        diagnostics.is_empty(),
        "the fixed program still reports {diagnostics:?}"
    );
    // The server kept working after the edit.
    let reply = client.request(
        "textDocument/references",
        json!({
            "textDocument": {"uri": uri},
            "position": {"line": 5, "character": 8},
            "context": {"includeDeclaration": true},
        }),
    );
    assert!(reply["result"].is_array(), "{reply}");
    exit(client);
}

/// The 0-based line of `Point { x }` in the session program above.
const CALLS_FIX_LINE: usize = 6;

/// A session started with the flag, the env or initializationOptions
/// works as before. (The session writes nothing there; `lsp.rs`'s unit tests
/// pin which dir it picks.)
#[test]
fn lsp_accepts_a_target_dir_from_flag_env_and_init_options() {
    let text = "fn main() {\n    return\n}\n";
    let (dir, uri) = package(text);
    let mut flag = Client::spawn(dir.path(), None, &["--target-dir", "df"]);
    assert!(flag.open(&uri, text).is_empty());
    exit(flag);
    let mut env = Client::spawn_env(
        dir.path(),
        None,
        &[],
        &[("SHIBA_TARGET_DIR", Path::new("de"))],
    );
    assert!(env.open(&uri, text).is_empty());
    exit(env);
    let mut init = Client::start(dir.path());
    let reply = init.request(
        "initialize",
        json!({"processId": null, "rootUri": null, "capabilities": {},
            "initializationOptions": {"targetDir": "di"}}),
    );
    assert!(reply["result"]["capabilities"].is_object(), "{reply}");
    init.notify("initialized", json!({}));
    init.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "shiba", "version": 1, "text": text}}),
    );
    assert!(init.diagnostics(&uri).is_empty());
    exit(init);
}

const RENAMABLE: &str = "fn add_one(n: i64) -> i64 {
    n + 1
}

struct Point {
    x: i32
}

fn main() {
    let total = add_one(1)
    let y = total + 2
    let p = Point { x: 3 }
    println(\"{}\", y + p.x as i64)
}
";

/// 4.5: rename advertises itself, edits every use of a symbol in its own
/// package, refuses a name the lexer would not accept, and answers null
/// where there is no symbol.
#[test]
fn lsp_renames_a_symbol_across_its_uses() {
    let (dir, uri) = package(RENAMABLE);
    let mut client = Client::start(dir.path());
    let init = client.request(
        "initialize",
        json!({"processId": null, "rootUri": null, "capabilities": {}}),
    );
    assert_eq!(
        init["result"]["capabilities"]["renameProvider"], true,
        "{init}"
    );
    assert_eq!(
        init["result"]["capabilities"]["inlayHintProvider"], true,
        "{init}"
    );
    client.notify("initialized", json!({}));
    assert_eq!(client.open(&uri, RENAMABLE), Vec::<Value>::new());

    let at = |line: u32, character: u32| {
        json!({
            "textDocument": {"uri": uri},
            "position": {"line": line, "character": character},
            "newName": "sum",
        })
    };
    // `total` is declared on line 9 and read on line 10.
    let reply = client.request("textDocument/rename", at(10, 13));
    let edits = reply["result"]["changes"][&uri]
        .as_array()
        .unwrap_or_else(|| panic!("no edits in {reply}"))
        .clone();
    assert_eq!(edits.len(), 2, "{reply}");
    assert_eq!(edits[0]["newText"], "sum");
    assert_eq!(
        edits[0]["range"],
        json!({"start": {"line": 9, "character": 8}, "end": {"line": 9, "character": 13}}),
        "{reply}"
    );
    assert_eq!(
        edits[1]["range"],
        json!({"start": {"line": 10, "character": 12}, "end": {"line": 10, "character": 17}}),
        "{reply}"
    );

    // A function: its definition and call.
    let reply = client.request(
        "textDocument/rename",
        json!({
            "textDocument": {"uri": uri},
            "position": {"line": 9, "character": 18},
            "newName": "add_two",
        }),
    );
    let edits = reply["result"]["changes"][&uri]
        .as_array()
        .unwrap_or_else(|| panic!("no edits in {reply}"));
    assert_eq!(edits.len(), 2, "{reply}");
    assert_eq!(edits[0]["range"]["start"]["line"], 0, "{reply}");
    assert_eq!(edits[0]["range"]["start"]["character"], 3, "{reply}");
    assert_eq!(edits[1]["range"]["start"]["line"], 9, "{reply}");
    assert_eq!(edits[1]["range"]["start"]["character"], 16, "{reply}");

    // An invalid new name is -32602, and no edit is made.
    for bad in ["", "Foo", "1bad", "let", "bad name", "a-b"] {
        let reply = client.request(
            "textDocument/rename",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 10, "character": 13},
                "newName": bad,
            }),
        );
        assert_eq!(reply["error"]["code"], -32602, "{bad:?}: {reply}");
    }

    // Nothing under the cursor: null.
    let reply = client.request("textDocument/rename", at(3, 0));
    assert_eq!(reply["result"], Value::Null, "{reply}");

    // A field is renamed where the struct declares it and where it is used.
    let reply = client.request(
        "textDocument/rename",
        json!({
            "textDocument": {"uri": uri},
            "position": {"line": 11, "character": 20},
            "newName": "a",
        }),
    );
    let edits = reply["result"]["changes"][&uri]
        .as_array()
        .unwrap_or_else(|| panic!("no field edits in {reply}"));
    assert!(edits.len() >= 3, "{reply}");
    exit(client);
}

const PUNNED: &str = "struct P {
    x: i32
    y: i32
}

impl P {
    fn swapped(x: i32, y: i32) -> Self {
        Self { x: y, y: x }
    }
    fn same(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

fn main() {
    let x = 1
    let y = 2
    let p = P { x, y }
    let q = P::same(p.x, P::swapped(x, y).x)
    match q {
        P { x, y: 0 } => println(\"{}\", x)
        _ => {}
    }
    let P { x, y } = p
    println(\"{}\", x + y)
}
";

/// `text` with the server's edits applied, last first.
fn apply(text: &str, edits: &Value) -> String {
    let offset = |at: &Value| {
        let line = at["line"].as_u64().expect("line") as usize;
        let start: usize = text.split_inclusive('\n').take(line).map(str::len).sum();
        start + at["character"].as_u64().expect("character") as usize
    };
    let mut spans: Vec<(usize, usize, &str)> = edits
        .as_array()
        .expect("edits")
        .iter()
        .map(|edit| {
            (
                offset(&edit["range"]["start"]),
                offset(&edit["range"]["end"]),
                edit["newText"].as_str().expect("newText"),
            )
        })
        .collect();
    spans.sort_unstable();
    let mut out = text.to_string();
    for (lo, hi, new) in spans.into_iter().rev() {
        out.replace_range(lo..hi, new);
    }
    out
}

/// Renaming a local or a field used in `P { x, y }` shorthand, in a
/// literal or a pattern, leaves a program that compiles.
#[test]
fn lsp_rename_expands_field_shorthand() {
    let (dir, uri) = package(PUNNED);
    let mut client = Client::start(dir.path());
    assert_eq!(client.open(&uri, PUNNED), Vec::<Value>::new());
    // The field at its declaration; the local `x` of `main`; the pattern's
    // binding in the `match`, and in the `let`.
    for (line, character, name, expected) in [
        (1, 4, "xx", "P { xx: x, y }"),
        (15, 8, "xx", "P { x: xx, y }"),
        (20, 12, "xx", "P { x: xx, y: 0 }"),
        (23, 12, "xx", "let P { x: xx, y } = p"),
    ] {
        let reply = client.request(
            "textDocument/rename",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": line, "character": character},
                "newName": name,
            }),
        );
        let renamed = apply(PUNNED, &reply["result"]["changes"][&uri]);
        assert!(renamed.contains(expected), "{expected}: {renamed}");
        let (other, _) = package(&renamed);
        let output = crate::shibac_cmd()
            .current_dir(other.path())
            .arg("check")
            .output()
            .expect("check");
        assert!(
            output.status.success(),
            "{renamed}\n{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    exit(client);
}

const ALTERNATIVES: &str = "enum E {
    V(i32)
    W(i32)
}

fn pick(e: E) -> i32 {
    match e {
        E::V(x) | E::W(x) => x
    }
}

fn main() {
    let E::V(n) | E::W(n) = E::W(2)
    match (n, 0) {
        (x, 0) | (0, x) => println(\"{}\", x + pick(E::V(x)))
        _ => {}
    }
}
";

/// An or-pattern binding is renamed in every alternative, from any of
/// its spellings.
#[test]
fn lsp_rename_reaches_every_or_alternative() {
    let (dir, uri) = package(ALTERNATIVES);
    let mut client = Client::start(dir.path());
    assert_eq!(client.open(&uri, ALTERNATIVES), Vec::<Value>::new());
    // Each binding and a use, of the `match`, the `let` and the tuple arm.
    for (line, character, edits) in [
        (7, 13, 3),
        (7, 23, 3),
        (7, 29, 3),
        (12, 13, 3),
        (12, 23, 3),
        (14, 9, 4),
        (14, 21, 4),
        (14, 41, 4),
    ] {
        let reply = client.request(
            "textDocument/rename",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": line, "character": character},
                "newName": "renamed",
            }),
        );
        let changes = &reply["result"]["changes"][&uri];
        let renamed = apply(ALTERNATIVES, changes);
        assert_eq!(
            changes.as_array().map(Vec::len),
            Some(edits),
            "{line}:{character}: {renamed}"
        );
        let (other, _) = package(&renamed);
        let output = crate::shibac_cmd()
            .current_dir(other.path())
            .arg("check")
            .output()
            .expect("check");
        assert!(
            output.status.success(),
            "{renamed}\n{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    exit(client);
}

const HINTS: &str = "fn main() {
    let x = 1
    let s = String::new()
    let y: i64 = 2
    let z = x + 3
    let t = true
    println!(\"{}\", y + z + t as i64)
}
";

/// 4.5: inlay hints give the inferred type of unannotated `let` bindings,
/// after the name, limited to the requested range.
#[test]
fn lsp_offers_inlay_hints_for_inferred_lets() {
    let (dir, uri) = package(HINTS);
    let mut client = Client::start(dir.path());
    assert_eq!(client.open(&uri, HINTS), Vec::<Value>::new());
    let whole = json!({
        "textDocument": {"uri": uri},
        "range": {"start": {"line": 0, "character": 0}, "end": {"line": 7, "character": 0}},
    });
    let reply = client.request("textDocument/inlayHint", whole);
    let hints = reply["result"]
        .as_array()
        .unwrap_or_else(|| panic!("no hints in {reply}"))
        .clone();
    let labels: Vec<(&str, u64)> = hints
        .iter()
        .map(|hint| {
            (
                hint["label"].as_str().unwrap_or_default(),
                hint["position"]["line"].as_u64().unwrap_or_default(),
            )
        })
        .collect();
    assert!(labels.contains(&(": i64", 1)), "{hints:?}");
    assert!(labels.contains(&(": bool", 5)), "{hints:?}");
    // The annotated `y` gets no hint.
    assert!(
        !hints.iter().any(|hint| hint["position"]["line"] == 3),
        "{hints:?}"
    );
    for hint in &hints {
        assert_eq!(hint["kind"], 1, "{hint}");
        assert_eq!(hint["position"]["character"], 9, "{hint}");
    }

    // A range holding only line 1 returns only `x`'s hint.
    let reply = client.request(
        "textDocument/inlayHint",
        json!({
            "textDocument": {"uri": uri},
            "range": {"start": {"line": 1, "character": 0}, "end": {"line": 2, "character": 0}},
        }),
    );
    let hints = reply["result"].as_array().expect("hints");
    assert_eq!(hints.len(), 1, "{reply}");
    assert_eq!(hints[0]["label"], ": i64", "{reply}");
    exit(client);
}

/// 4.5: a malformed, missing or unopened document answers null or empty,
/// never a panic.
#[test]
fn lsp_rename_and_inlay_hint_survive_bad_documents() {
    let (dir, uri) = package("fn main() {\n    let x = = 1\n}\n");
    let mut client = Client::start(dir.path());
    let broken = client.open(&uri, "fn main() {\n    let x = = 1\n}\n");
    assert!(
        broken.iter().any(|diag| diag["code"] == "E0010"),
        "{broken:?}"
    );
    let reply = client.request(
        "textDocument/inlayHint",
        json!({
            "textDocument": {"uri": uri},
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 3, "character": 0}},
        }),
    );
    assert!(
        reply["result"].is_array() || reply["result"].is_null(),
        "{reply}"
    );

    let missing = file_uri(&dir.path().join("src/nothing.shiba"));
    let reply = client.request(
        "textDocument/rename",
        json!({
            "textDocument": {"uri": missing},
            "position": {"line": 0, "character": 0},
            "newName": "x",
        }),
    );
    assert_eq!(reply["result"], Value::Null, "{reply}");
    let reply = client.request(
        "textDocument/inlayHint",
        json!({
            "textDocument": {"uri": missing},
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
        }),
    );
    assert!(
        reply["result"].is_null() || reply["result"] == json!([]),
        "{reply}"
    );
    exit(client);
}

/// The editor sees the dependencies that `default` turns on, also after a change of it.
#[test]
fn lsp_knows_which_optional_dependencies_are_on() {
    let text = "fn main() {\n    b::b()\n}\n";
    let (dir, uri) = package(text);
    let write = |path: &str, text: &str| {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    };
    write(
        "b/shiba.toml",
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n",
    );
    write("b/src/lib.shiba", "pub fn b() {}\n");
    let app = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
               [dependencies]\nb = { path = \"b\", optional = true }\n";
    write("shiba.toml", app);
    let mut client = Client::start(dir.path());
    let found = client.open(&uri, text);
    assert_eq!(found[0]["code"], "E0409", "{found:?}");
    let said = found[0].to_string();
    assert!(said.contains("the feature `b` turns it on"), "{said}");
    write(
        "shiba.toml",
        &format!("{app}\n[features]\ndefault = [\"b\"]\n"),
    );
    client.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": uri, "version": 2},
            "contentChanges": [{"text": format!("{text}\n")}]
        }),
    );
    let found = client.diagnostics(&uri);
    assert!(found.is_empty(), "{found:?}");
    exit(client);
}
