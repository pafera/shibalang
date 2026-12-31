//! `shibac lsp`: a language server on stdio. JSON-RPC 2.0 with
//! `Content-Length` framing; diagnostics come from the `check` path and
//! formatting from `shiba_fmt`, hover and definitions from the check's
//! index. Stdout carries protocol messages only.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use shiba_ast as ast;
use shiba_ast::visit::Visitor;
use shiba_diag::{Confidence, Diagnostic, ErrorSink, FixKind, Severity};
use shiba_driver::{
    Aborted, Emit, IndexEntry, Options, PackageFile, PackageSource, Profile, Resident, Session,
};
use shiba_fmt::{format_file, is_canonical};
use shiba_lexer::{classify_ident, tokenize, Keyword, TokenKind};
use shiba_parser::parse_file;
use shiba_resolve::ModulePath;
use shiba_span::{SourceFile, SourceMap, Span};
use target_lexicon::Triple;

use crate::cli::Globals;
use crate::context::{default_std, find_manifest, Context};

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// How long a document must stay unchanged before it is checked.
const QUIET: Duration = Duration::from_millis(200);

/// What the stdin reader hands over.
enum Input {
    Message(Vec<u8>),
    End,
    Failed(io::Error),
}

/// Serve until `exit`: 0 after `shutdown`, 1 otherwise.
pub fn serve(globals: &Globals) -> u8 {
    let (sender, inputs) = channel();
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let (next, done) = match read_message(&mut input) {
                Ok(Some(body)) => (Input::Message(body), false),
                Ok(None) => (Input::End, true),
                Err(why) => (Input::Failed(why), true),
            };
            if sender.send(next).is_err() || done {
                return;
            }
        }
    });
    let mut server = Server::new(globals);
    loop {
        let input = match server.pending.values().min() {
            Some(&due) => {
                match inputs.recv_timeout(due.saturating_duration_since(Instant::now())) {
                    Ok(input) => input,
                    Err(RecvTimeoutError::Timeout) => {
                        server.check_due();
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => Input::End,
                }
            }
            None => inputs.recv().unwrap_or(Input::End),
        };
        let body = match input {
            Input::Message(body) => body,
            Input::End => return u8::from(!server.shutdown),
            Input::Failed(why) => {
                eprintln!("shibac lsp: {why}");
                return 1;
            }
        };
        match serde_json::from_slice::<Value>(&body) {
            Ok(message) => {
                if let Some(code) = server.handle(&message) {
                    return code;
                }
            }
            Err(why) => send(&error(&Value::Null, PARSE_ERROR, &why.to_string())),
        }
    }
}

/// One message body, or `None` at end of input.
fn read_message(input: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut length = None;
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let header = line.trim_end_matches(['\r', '\n']);
        if header.is_empty() {
            if length.is_some() {
                break;
            }
            continue;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let mut body = vec![0; length.unwrap_or(0)];
    input.read_exact(&mut body)?;
    Ok(Some(body))
}

fn send(message: &Value) {
    let body = message.to_string();
    let mut out = io::stdout().lock();
    let _ = write!(out, "Content-Length: {}\r\n\r\n{body}", body.len());
    let _ = out.flush();
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn notify(method: &str, params: Value) {
    send(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
}

/// An open document.
struct Doc {
    uri: String,
    text: String,
}

/// What the last check of a unit left for hover, definitions and fixes.
struct Analysis {
    sources: SourceMap,
    index: Vec<IndexEntry>,
    diagnostics: Vec<Diagnostic>,
}

/// What one check covers: a package, or a file outside any package.
enum Unit {
    Package(PathBuf),
    File(PathBuf),
}

impl Unit {
    fn of(path: &Path) -> Unit {
        let path = canon(path);
        match path.parent().and_then(find_manifest) {
            Some(root) => Unit::Package(root),
            None => Unit::File(path),
        }
    }

    fn key(&self) -> &Path {
        match self {
            Unit::Package(path) | Unit::File(path) => path,
        }
    }
}

/// One symbol of a document, before it becomes LSP JSON.
#[derive(Clone)]
struct Symbol {
    name: String,
    kind: u32,
    span: Span,
    selection: Span,
    detail: Option<String>,
    children: Vec<Symbol>,
}

/// One unit's sources and the symbols of each of its files.
type UnitSymbols = (SourceMap, Vec<(PathBuf, Vec<Symbol>)>);

/// LSP `SymbolKind` values, from the LSP specification.
const KIND_CLASS: u32 = 5;
const KIND_FIELD: u32 = 8;
const KIND_ENUM: u32 = 10;
const KIND_INTERFACE: u32 = 11;
const KIND_FUNCTION: u32 = 12;
const KIND_VARIABLE: u32 = 13;
const KIND_CONSTANT: u32 = 14;
const KIND_ENUM_MEMBER: u32 = 22;
const KIND_STRUCT: u32 = 23;
const KIND_TYPE_PARAM: u32 = 26;

/// What one check produced, and the resident state it hands back.
struct Checked {
    diagnostics: Vec<Diagnostic>,
    sources: SourceMap,
    index: Vec<IndexEntry>,
    resident: Option<Resident>,
}

struct Server {
    globals: Globals,
    /// `--target-dir` was given: it beats `initializationOptions.targetDir`.
    flagged: bool,
    /// Open documents by canonical path.
    docs: HashMap<PathBuf, Doc>,
    /// The URIs given diagnostics, by unit.
    published: HashMap<PathBuf, BTreeSet<String>>,
    /// The last analysis, by unit.
    analyses: HashMap<PathBuf, Analysis>,
    /// Per unit root, its sources and each file's symbols, dropped when
    /// the unit is checked again.
    symbols: HashMap<PathBuf, UnitSymbols>,
    /// Changed documents waiting to be checked, with when.
    pending: HashMap<String, Instant>,
    /// The front end each unit kept from its last check, so an edit to
    /// one body re-checks in resident time. Dropped with the server.
    residents: HashMap<PathBuf, Resident>,
    shutdown: bool,
}

impl Server {
    /// A server for `globals`: the target dir is flag, else env.
    fn new(globals: &Globals) -> Server {
        Server::with_env(globals, std::env::var_os("SHIBA_TARGET_DIR"))
    }

    fn with_env(globals: &Globals, env: Option<std::ffi::OsString>) -> Server {
        Server {
            flagged: globals.target_dir.is_some(),
            globals: Globals {
                target_dir: crate::context::effective_with(globals, env),
                ..globals.clone()
            },
            docs: HashMap::new(),
            published: HashMap::new(),
            analyses: HashMap::new(),
            symbols: HashMap::new(),
            residents: HashMap::new(),
            pending: HashMap::new(),
            shutdown: false,
        }
    }

    /// `initializationOptions.targetDir`: flag > this > env > default.
    fn apply_init_options(&mut self, params: &Value) {
        let dir = params["initializationOptions"]["targetDir"].as_str();
        if let Some(dir) = dir.filter(|dir| !dir.is_empty() && !self.flagged) {
            self.globals.target_dir = Some(PathBuf::from(dir));
            self.globals.target_dir = crate::context::effective_target_dir(&self.globals);
        }
    }

    /// Handle one message; `Some(code)` ends the server.
    fn handle(&mut self, message: &Value) -> Option<u8> {
        let Some(object) = message.as_object() else {
            send(&error(
                &Value::Null,
                INVALID_REQUEST,
                "not a JSON-RPC message",
            ));
            return None;
        };
        // A response to a request of ours: there are none.
        let method = object.get("method").and_then(Value::as_str)?;
        let params = object.get("params").cloned().unwrap_or(Value::Null);
        if let Some(id) = object.get("id") {
            if method == "initialize" {
                self.apply_init_options(&params);
            }
            let result = match method {
                _ if self.shutdown => {
                    send(&error(id, INVALID_REQUEST, "the server is shut down"));
                    return None;
                }
                "initialize" => json!({
                    "capabilities": {
                        "textDocumentSync": {
                            "openClose": true,
                            "change": 1,
                            "save": {"includeText": true},
                        },
                        "documentFormattingProvider": true,
                        "hoverProvider": true,
                        "definitionProvider": true,
                        "referencesProvider": true,
                        "signatureHelpProvider": {
                            "triggerCharacters": ["(", ","],
                        },
                        "completionProvider": {
                            "triggerCharacters": [".", ":"],
                        },
                        "documentSymbolProvider": true,
                        "implementationProvider": true,
                        "callHierarchyProvider": true,
                        "workspaceSymbolProvider": true,
                        "documentHighlightProvider": true,
                        "renameProvider": true,
                        "inlayHintProvider": true,
                        "codeActionProvider": {
                            "codeActionKinds": ["quickfix", "source.fixAll"],
                        },
                    },
                    "serverInfo": {"name": "shibac", "version": env!("CARGO_PKG_VERSION")},
                }),
                "shutdown" => {
                    self.shutdown = true;
                    Value::Null
                }
                "textDocument/formatting" => self.format(&params),
                "textDocument/hover" => self.hover(&params),
                "textDocument/definition" => self.definition(&params),
                "textDocument/documentSymbol" => self.document_symbol(&params),
                "textDocument/implementation" => self.implementation(&params),
                "textDocument/prepareCallHierarchy" => self.prepare_call_hierarchy(&params),
                "callHierarchy/incomingCalls" => self.incoming_calls(&params),
                "callHierarchy/outgoingCalls" => self.outgoing_calls(&params),
                "workspace/symbol" => self.workspace_symbol(&params),
                "textDocument/signatureHelp" => self.signature_help(&params),
                "textDocument/completion" => self.completion(&params),
                "textDocument/references" => self.references(&params),
                "textDocument/documentHighlight" => self.document_highlight(&params),
                "textDocument/codeAction" => self.code_action(&params),
                "textDocument/inlayHint" => self.inlay_hint(&params),
                "textDocument/rename" => match self.rename(&params) {
                    Ok(result) => result,
                    Err(message) => {
                        send(&error(id, INVALID_PARAMS, &message));
                        return None;
                    }
                },
                _ => {
                    send(&error(id, METHOD_NOT_FOUND, &format!("`{method}`")));
                    return None;
                }
            };
            send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
            return None;
        }
        let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
        match method {
            "exit" => return Some(u8::from(!self.shutdown)),
            "textDocument/didOpen" => {
                let text = params["textDocument"]["text"].as_str().unwrap_or_default();
                self.update(uri, text.to_string());
            }
            "textDocument/didChange" => {
                let changes = params["contentChanges"].as_array();
                if let Some(text) = changes
                    .and_then(|changes| changes.last())
                    .and_then(|change| change["text"].as_str())
                {
                    if self.store(uri, text.to_string()) {
                        self.pending.insert(uri.to_string(), Instant::now() + QUIET);
                    }
                }
            }
            "textDocument/didSave" => match params["text"].as_str() {
                Some(text) => self.update(uri, text.to_string()),
                None => self.check(uri),
            },
            "textDocument/didClose" => {
                self.pending.remove(uri);
                if let Some(path) = uri_to_path(uri) {
                    self.docs.remove(&canon(&path));
                }
                for uris in self.published.values_mut() {
                    uris.remove(uri);
                }
                publish(uri, Vec::new());
            }
            _ => {}
        }
        None
    }

    fn update(&mut self, uri: &str, text: String) {
        if self.store(uri, text) {
            self.check(uri);
        }
    }

    /// Keep the text of an open document; `false` when `uri` is no file.
    fn store(&mut self, uri: &str, text: String) -> bool {
        let Some(path) = uri_to_path(uri) else {
            eprintln!("shibac lsp: `{uri}` is not a file URI");
            return false;
        };
        self.docs.insert(
            canon(&path),
            Doc {
                uri: uri.to_string(),
                text,
            },
        );
        true
    }

    /// Check every document whose quiet period is over.
    fn check_due(&mut self) {
        let now = Instant::now();
        let due: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(uri, _)| uri.clone())
            .collect();
        for uri in due {
            self.check(&uri);
        }
    }

    /// Check the unit holding `uri`, with open buffers over the disk.
    fn check(&mut self, uri: &str) {
        self.pending.remove(uri);
        let Some(path) = uri_to_path(uri) else {
            return;
        };
        let unit = Unit::of(&path);
        let root = unit.key().to_path_buf();
        // The unit's last front end, handed back to the session.
        let resident = self.residents.remove(&root);
        let checked = match &unit {
            Unit::Package(package) => self.check_package(package, resident),
            Unit::File(file) => Some(self.check_file(file, resident)),
        };
        let Some(checked) = checked else {
            return;
        };
        let Checked {
            diagnostics,
            sources,
            index,
            resident,
        } = checked;
        self.keep(root.clone(), resident);
        self.symbols.remove(&root);
        self.analyses.insert(
            root.clone(),
            Analysis {
                sources: sources.clone(),
                index,
                diagnostics: diagnostics.clone(),
            },
        );
        let mut groups: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        groups.insert(uri.to_string(), Vec::new());
        // Accepted spellings stay unpublished; their fixes stay in
        // `source.fixAll`.
        let shown = diagnostics
            .iter()
            .filter(|diag| self.globals.canonical || !shiba_diag::is_accepted(diag));
        for diag in shown {
            let (target, value) = self.lsp_diagnostic(diag, &sources, uri);
            groups.entry(target).or_default().push(value);
        }
        let now: BTreeSet<String> = groups.keys().cloned().collect();
        for stale in self
            .published
            .insert(root, now.clone())
            .unwrap_or_default()
            .difference(&now)
        {
            publish(stale, Vec::new());
        }
        for (target, values) in groups {
            publish(&target, values);
        }
    }

    /// Check the package at `root`, reusing and updating `resident`.
    fn check_package(&self, root: &Path, resident: Option<Resident>) -> Option<Checked> {
        let ctx = match Context::load_at(self.globals.clone(), root.to_path_buf()) {
            Ok(ctx) => ctx,
            Err(report) => {
                return Some(Checked {
                    diagnostics: report.diagnostics,
                    sources: report.sources,
                    index: Vec::new(),
                    resident,
                })
            }
        };
        let source = match ctx.source() {
            Ok(source) => source,
            Err(report) => {
                eprintln!("shibac lsp: {}", report.text.unwrap_or_default().trim());
                return None;
            }
        };
        // An empty resident is a resident that has kept nothing yet.
        *ctx.resident.borrow_mut() = Some(resident.unwrap_or_default());
        let session = ctx.session_tolerant(
            Emit::Check,
            ctx.out_dir.clone(),
            ctx.globals.error_limit,
            true,
        );
        Some(self.run(session, source))
    }

    /// Check a file outside any package as a package of its own, with `std`.
    fn check_file(&self, path: &Path, resident: Option<Resident>) -> Checked {
        let globals = &self.globals;
        let name = path.file_stem().map_or_else(
            || "main".to_string(),
            |stem| stem.to_string_lossy().into_owned(),
        );
        let mut source = PackageSource {
            name,
            files: vec![PackageFile {
                module: ModulePath(Vec::new()),
                path: path.to_path_buf(),
                text: None,
            }],
            deps: Vec::new(),
            uses: Vec::new(),
            trees: Vec::new(),
        };
        let std_path = globals.std_path.clone().or_else(default_std);
        if let Some(std) = &std_path {
            if let Err(why) = source.add_dependency("std", std) {
                eprintln!("shibac lsp: {}: {why}", std.display());
            }
        }
        let dir = path.parent().unwrap_or(path).to_path_buf();
        let session = Session::with_resident(
            Options {
                out_dir: crate::context::target_base(globals, &dir).join("shiba"),
                root: dir,
                profile: if globals.release {
                    Profile::Release
                } else {
                    Profile::Debug
                },
                target: globals
                    .target
                    .as_deref()
                    .and_then(|text| Triple::from_str(text).ok())
                    .unwrap_or_else(Triple::host),
                std_path,
                emit: Emit::Check,
                diag_format: globals.diag_format(),
                json: false,
                strict: globals.strict,
                config: shiba_resolve::cfg::Config::default(),

                tolerant: true,
                error_limit: globals.error_limit,
                c_deps: Vec::new(),
                build_scripts: Vec::new(),
                root_script: true,
                go_deps: Vec::new(),
                zig_deps: Vec::new(),
                rust_deps: Vec::new(),
                windows: None,
                allow_unsandboxed_build: true,
                // The editor checks, it never generates code, so the profile's
                // backend cannot matter here.
                profile_spec: None,
                incremental: false,
                shared_store: false,
                replay: false,
                warnings_shown: true,
                gate: None,
            },
            Some(resident.unwrap_or_default()),
        );
        self.run(session, source)
    }

    /// Check `source` with open buffers over the disk, keeping the index.
    fn run(&self, mut session: Session, mut source: PackageSource) -> Checked {
        for file in &mut source.files {
            if let Some(doc) = self.docs.get(&canon(&file.path)) {
                file.text = Some(doc.text.clone());
            }
        }
        session.enable_index();
        if let Err(Aborted::Internal(why)) = session.compile_package(&source) {
            eprintln!("shibac lsp: {why}");
        }
        Checked {
            diagnostics: session.diagnostics().to_vec(),
            sources: session.sources().clone(),
            index: session.index().to_vec(),
            resident: session.take_resident(),
        }
    }

    /// Keep the unit's front end for its next check, and say what the
    /// check reused when `SHIBA_TIMINGS` asks.
    fn keep(&mut self, root: PathBuf, resident: Option<Resident>) {
        let Some(resident) = resident else {
            return;
        };
        if std::env::var_os("SHIBA_TIMINGS").is_some() {
            let stats = resident.stats();
            eprintln!(
                "{:<10} {} files {} read {} parsed {} resolve {} bodies {} global {}",
                "resident",
                root.display(),
                stats.files,
                stats.read,
                stats.parsed,
                stats.resolve_reused,
                stats.bodies_lowered,
                stats.global_reused
            );
        }
        let graves = resident.take_graves();
        if !graves.is_empty() {
            std::thread::spawn(move || drop(graves));
        }
        self.residents.insert(root, resident);
    }

    /// The analysis of the unit holding the document `params` names, checked
    /// first when stale, with the file index and byte offset of the position.
    fn locate(&mut self, params: &Value) -> Option<(&Analysis, usize, usize)> {
        let (analysis, file) = self.locate_file(params)?;
        let line = usize::try_from(params["position"]["line"].as_u64()?).ok()?;
        let character = usize::try_from(params["position"]["character"].as_u64()?).ok()?;
        let offset = offset(&analysis.sources.files()[file], line, character)?;
        Some((analysis, file, offset))
    }

    /// The fresh analysis of the document `params` names and that file's
    /// index in it; a request that carries a range rather than a position
    /// uses this one.
    fn locate_file(&mut self, params: &Value) -> Option<(&Analysis, usize)> {
        let uri = params["textDocument"]["uri"].as_str()?;
        let path = canon(&uri_to_path(uri)?);
        let key = Unit::of(&path).key().to_path_buf();
        if self.pending.contains_key(uri) || !self.analyses.contains_key(&key) {
            self.check(uri);
        }
        let analysis = self.analyses.get(&key)?;
        let file = analysis
            .sources
            .files()
            .iter()
            .position(|file| canon(&file.path) == path)?;
        Some((analysis, file))
    }

    /// The innermost entry at the position `params` names.
    fn entry_at(&mut self, params: &Value) -> Option<(&Analysis, &IndexEntry)> {
        let (analysis, file, offset) = self.locate(params)?;
        let entry = analysis
            .index
            .iter()
            .filter(|entry| {
                entry.span.file.0 as usize == file
                    && entry.span.lo as usize <= offset
                    && offset < entry.span.hi as usize
            })
            .min_by_key(|entry| (entry.span.len(), entry.def.is_none()))?;
        Some((analysis, entry))
    }

    /// The type or signature under the cursor, with the doc comment of what
    /// it names.
    fn hover(&mut self, params: &Value) -> Value {
        let Some((analysis, entry)) = self.entry_at(params) else {
            return Value::Null;
        };
        let Some(text) = entry.ty.as_ref().or(entry.sig.as_ref()) else {
            return Value::Null;
        };
        let mut value = format!("```shiba\n{text}\n```");
        if let Some(def) = entry.def.filter(|_| entry.sig.is_some()) {
            let docs = doc_above(analysis.sources.file(def.file), def.lo);
            if !docs.is_empty() {
                let _ = write!(value, "\n\n{docs}");
            }
        }
        let file = analysis.sources.file(entry.span.file);
        json!({
            "contents": {"kind": "markdown", "value": value},
            "range": range(file, entry.span.lo, entry.span.hi),
        })
    }

    /// Where the name under the cursor is defined.
    fn definition(&mut self, params: &Value) -> Value {
        let Some((analysis, entry)) = self.entry_at(params) else {
            return Value::Null;
        };
        let Some(def) = entry.def else {
            return Value::Null;
        };
        let file = analysis.sources.file(def.file);
        let (range, path) = (range(file, def.lo, def.hi), file.path.clone());
        json!({"uri": self.uri_of(&path), "range": range})
    }

    /// The call whose argument list holds the cursor, and how many
    /// arguments precede it.
    ///
    /// An index entry with a signature is a callee; the text right after it
    /// is `(`, and the cursor inside the matching parens is an argument.
    fn signature_help(&mut self, params: &Value) -> Value {
        let Some((analysis, file, at)) = self.locate(params) else {
            return Value::Null;
        };
        let sources = analysis.sources.clone();
        let index = analysis.index.clone();
        let source = &sources.files()[file];
        let text = &*source.text;
        let mut best: Option<(u32, String, usize)> = None;
        for entry in &index {
            // Only a function has a signature; a field's entry carries its type.
            let Some(sig) = entry.sig.as_ref().filter(|sig| sig_name(sig).is_some()) else {
                continue;
            };
            if entry.span.file.0 as usize != file || (entry.span.hi as usize) > at {
                continue;
            }
            let open = text[entry.span.hi as usize..]
                .find(|c: char| !c.is_whitespace())
                .map(|at| entry.span.hi as usize + at);
            if open.is_none_or(|open| text.as_bytes().get(open) != Some(&b'(')) {
                continue;
            }
            let Some(open) = open else { continue };
            let Some(close) = matching_paren(text, open) else {
                continue;
            };
            if at < open || at > close {
                continue;
            }
            let commas = commas_between(text, open, at);
            if best.as_ref().is_none_or(|(lo, _, _)| entry.span.lo > *lo) {
                best = Some((entry.span.lo, sig.clone(), commas));
            }
        }
        let Some((_, sig, active)) = best else {
            return Value::Null;
        };
        // A method's signature is its `impl` line and then the `fn` line.
        let label = sig
            .lines()
            .last()
            .unwrap_or(sig.as_str())
            .trim()
            .to_string();
        let name = sig_name(&sig).map_or_else(|| label.clone(), |(_, name)| name);
        let parameters: Vec<Value> = label
            .split_once('(')
            .and_then(|(_, rest)| rest.rsplit_once(')'))
            .map(|(inside, _)| split_top_level(inside))
            .unwrap_or_default()
            .into_iter()
            .map(|parameter| json!({"label": parameter}))
            .collect();
        json!({
            "signatures": [{"label": label, "parameters": parameters}],
            "activeSignature": 0,
            "activeParameter": active,
            "data": {"name": name},
        })
    }

    /// The names a `.` or `::` completion offers, else the names in
    /// scope. Each carries its signature as `detail`.
    fn completion(&mut self, params: &Value) -> Value {
        let Some((analysis, file, at)) = self.locate(params) else {
            return Value::Null;
        };
        let sources = analysis.sources.clone();
        let index = analysis.index.clone();
        let source = &sources.files()[file];
        let text = &*source.text;
        let before = &text[..at.min(text.len())];
        let trimmed = before.trim_end();
        let mut items: Vec<Value> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        let push = |items: &mut Vec<Value>,
                    seen: &mut Vec<String>,
                    label: &str,
                    kind: u32,
                    detail: Option<&str>| {
            if label.is_empty() || seen.iter().any(|name| name == label) {
                return;
            }
            seen.push(label.to_string());
            let mut value = json!({"label": label, "kind": kind});
            if let Some(detail) = detail {
                value["detail"] = json!(detail);
            }
            items.push(value);
        };
        if trimmed.ends_with('.') {
            // The receiver's type, from the entry that ends at the dot.
            let dot = trimmed.len() - 1;
            let owner = index
                .iter()
                .filter(|entry| {
                    entry.span.file.0 as usize == file && (entry.span.hi as usize) == dot
                })
                .find_map(|entry| entry.ty.as_deref())
                .map(type_name);
            if let Some(owner) = owner {
                for entry in &index {
                    let Some(sig) = &entry.sig else {
                        continue;
                    };
                    let Some((Some(ty), name)) = sig_name(sig) else {
                        continue;
                    };
                    if ty == owner {
                        let detail = sig.lines().last().unwrap_or(sig).trim();
                        push(&mut items, &mut seen, &name, KIND_FUNCTION, Some(detail));
                    }
                }
            }
        } else {
            // Locals bound before the cursor inside the enclosing function,
            // then the file's own items.
            for entry in &index {
                let (Some(ty), Some(def)) = (&entry.ty, &entry.def) else {
                    continue;
                };
                if entry.span.file.0 as usize != file || (entry.span.hi as usize) > at {
                    continue;
                }
                if def.file.0 as usize == file && def.lo == entry.span.lo {
                    let name = sources.snippet(entry.span).trim();
                    if name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                        push(&mut items, &mut seen, name, KIND_VARIABLE, Some(ty));
                    }
                }
            }
            let root = Unit::of(&source.path).key().to_path_buf();
            if let Some((_, all)) = self.unit_symbols(&root) {
                if let Some((_, symbols)) = all
                    .iter()
                    .find(|(path, _)| canon(path) == canon(&source.path))
                {
                    for symbol in symbols {
                        push(
                            &mut items,
                            &mut seen,
                            &symbol.name,
                            symbol.kind,
                            symbol.detail.as_deref(),
                        );
                    }
                }
            }
            for keyword in [
                "fn", "let", "mut", "return", "if", "else", "while", "for", "loop", "match",
                "struct", "enum", "trait", "impl", "where", "pub", "const", "static", "use",
                "import", "unsafe", "break", "continue", "true", "false",
            ] {
                push(&mut items, &mut seen, keyword, 14, None);
            }
        }
        Value::Array(items)
    }

    /// The definition a request names, its sources, and every index
    /// entry that refers to it (the declaration included when asked).
    fn reference_target(&mut self, params: &Value) -> Option<(SourceMap, Vec<Span>, bool)> {
        let (analysis, entry) = self.entry_at(params)?;
        let def = entry.def.unwrap_or(entry.span);
        let include = params["context"]["includeDeclaration"]
            .as_bool()
            .unwrap_or(true);
        let sources = analysis.sources.clone();
        // The binding's own entry is the declaration, which `include` decides.
        let declared = |span: &Span| span.file == def.file && span.lo == def.lo;
        let mut spans: Vec<Span> = analysis
            .index
            .iter()
            .filter(|other| other.def == Some(def))
            .filter(|other| include || !declared(&other.span))
            .map(|other| other.span)
            .collect();
        if include {
            spans.push(def);
        }
        spans.sort_by_key(|span| (span.file.0, span.lo));
        spans.dedup();
        Some((sources, spans, include))
    }

    /// Every method the index resolved to the same name, which is how a
    /// trait method's implementations are found.
    fn implementation(&mut self, params: &Value) -> Value {
        let Some((sources, spans, _)) = self.reference_target(params) else {
            return Value::Null;
        };
        let Some(&first) = spans.first() else {
            return Value::Null;
        };
        if first.is_dummy() || (first.file.0 as usize) >= sources.files().len() {
            return Value::Null;
        }
        let name = sources.snippet(first).trim().to_string();
        if name.is_empty() {
            return Value::Null;
        }
        let Some((_, entry)) = self.entry_at(params) else {
            return Value::Null;
        };
        let target = entry.def.unwrap_or(entry.span);
        let Some((analysis, _)) = self.locate_file(params) else {
            return Value::Null;
        };
        // The declaration under the cursor is not one of its implementations.
        let mut found: Vec<Span> = analysis
            .index
            .iter()
            .filter_map(|entry| entry.def)
            .filter(|def| *def != target)
            .filter(|def| {
                (def.file.0 as usize) < sources.files().len()
                    && sources.snippet(*def).trim() == name
            })
            .collect();
        found.sort_by_key(|span| (span.file.0, span.lo));
        found.dedup();
        let locations: Vec<Value> = found
            .into_iter()
            .map(|span| {
                let file = sources.file(span.file);
                json!({
                    "uri": self.uri_of(&file.path),
                    "range": range(file, span.lo, span.hi),
                })
            })
            .collect();
        Value::Array(locations)
    }

    /// The call-hierarchy item for the definition under the cursor.
    fn prepare_call_hierarchy(&mut self, params: &Value) -> Value {
        let Some((analysis, entry)) = self.entry_at(params) else {
            return Value::Null;
        };
        let def = entry.def.unwrap_or(entry.span);
        let sources = analysis.sources.clone();
        if def.is_dummy() || (def.file.0 as usize) >= sources.files().len() {
            return Value::Null;
        }
        let file = sources.file(def.file);
        let item = json!({
            "name": sources.snippet(def).trim(),
            "kind": KIND_FUNCTION,
            "uri": self.uri_of(&file.path),
            "range": range(file, def.lo, def.hi),
            "selectionRange": range(file, def.lo, def.hi),
            "data": {"lo": def.lo, "hi": def.hi},
        });
        Value::Array(vec![item])
    }

    /// The calls that reach the item, grouped by the function holding
    /// them.
    fn incoming_calls(&mut self, params: &Value) -> Value {
        let Some((root, target)) = self.call_item(params) else {
            return Value::Null;
        };
        let Some((sources, all)) = self.unit_symbols(&root) else {
            return Value::Null;
        };
        let Some(analysis) = self.analyses.get(&root) else {
            return Value::Null;
        };
        let mut groups: Vec<(Span, Vec<Span>)> = Vec::new();
        for entry in &analysis.index {
            if entry.def != Some(target) || entry.span == target {
                continue;
            }
            let holder = enclosing_fn(&all, entry.span).1;
            match groups.iter_mut().find(|(from, _)| *from == holder) {
                Some((_, spans)) => spans.push(entry.span),
                None => groups.push((holder, vec![entry.span])),
            }
        }
        let calls: Vec<Value> = groups
            .into_iter()
            .map(|(holder, spans)| {
                let file = sources.file(holder.file);
                let from_ranges: Vec<Value> = spans
                    .iter()
                    .filter(|span| (span.file.0 as usize) < sources.files().len())
                    .map(|span| range(sources.file(span.file), span.lo, span.hi))
                    .collect();
                json!({
                    "from": {
                        "name": sources.snippet(holder).trim(),
                        "kind": KIND_FUNCTION,
                        "uri": self.uri_of(&file.path),
                        "range": range(file, holder.lo, holder.hi),
                        "selectionRange": range(file, holder.lo, holder.hi),
                        "data": {"lo": holder.lo, "hi": holder.hi},
                    },
                    "fromRanges": from_ranges,
                })
            })
            .collect();
        Value::Array(calls)
    }

    /// The definitions the item calls.
    fn outgoing_calls(&mut self, params: &Value) -> Value {
        let Some((root, target)) = self.call_item(params) else {
            return Value::Null;
        };
        let Some((sources, all)) = self.unit_symbols(&root) else {
            return Value::Null;
        };
        let Some(analysis) = self.analyses.get(&root) else {
            return Value::Null;
        };
        // The item's body is the whole function, not just its name.
        let body = symbol_at(&all, target).map_or(target, |symbol| symbol.span);
        let groups = calls_from(&analysis.index, target, body, |def| {
            symbol_at(&all, def).is_some_and(|symbol| symbol.kind == KIND_FUNCTION)
        });
        let calls: Vec<Value> = groups
            .into_iter()
            .filter(|(to, _)| (to.file.0 as usize) < sources.files().len())
            .map(|(to, spans)| {
                let file = sources.file(to.file);
                let from_ranges: Vec<Value> = spans
                    .iter()
                    .filter(|span| (span.file.0 as usize) < sources.files().len())
                    .map(|span| range(sources.file(span.file), span.lo, span.hi))
                    .collect();
                json!({
                    "to": {
                        "name": sources.snippet(to).trim(),
                        "kind": KIND_FUNCTION,
                        "uri": self.uri_of(&file.path),
                        "range": range(file, to.lo, to.hi),
                        "selectionRange": range(file, to.lo, to.hi),
                        "data": {"lo": to.lo, "hi": to.hi},
                    },
                    "fromRanges": from_ranges,
                })
            })
            .collect();
        Value::Array(calls)
    }

    /// The unit a call-hierarchy request belongs to and the span its
    /// `data` names.
    fn call_item(&mut self, params: &Value) -> Option<(PathBuf, Span)> {
        let uri = params["item"]["uri"].as_str()?;
        let path = canon(&uri_to_path(uri)?);
        let root = Unit::of(&path).key().to_path_buf();
        let lo = u32::try_from(params["item"]["data"]["lo"].as_u64()?).ok()?;
        let hi = u32::try_from(params["item"]["data"]["hi"].as_u64()?).ok()?;
        if !self.analyses.contains_key(&root) {
            self.check(uri);
        }
        let file = self
            .analyses
            .get(&root)?
            .sources
            .files()
            .iter()
            .position(|file| canon(&file.path) == path)?;
        Some((
            root,
            Span::new(shiba_span::FileId(u32::try_from(file).ok()?), lo, hi),
        ))
    }

    /// The symbols of every file of the request's unit, cached until
    /// the next check of that unit.
    fn unit_symbols(&mut self, root: &Path) -> Option<UnitSymbols> {
        if let Some((sources, all)) = self.symbols.get(root) {
            return Some((sources.clone(), all.clone()));
        }
        let analysis = self.analyses.get(root)?;
        let mut all = Vec::new();
        for index in 0..analysis.sources.files().len() {
            let id = shiba_span::FileId(u32::try_from(index).ok()?);
            let text = analysis.sources.text(id);
            let mut sink = ErrorSink::new();
            let tokens = tokenize(id, text, &mut sink);
            let parsed = parse_file(id, text, &tokens, &mut sink);
            let path = analysis.sources.files()[index].path.clone();
            all.push((path, document_symbols(&parsed, &analysis.sources)));
        }
        let sources = analysis.sources.clone();
        self.symbols
            .insert(root.to_path_buf(), (sources.clone(), all.clone()));
        Some((sources, all))
    }

    /// The document's symbols, nested.
    fn document_symbol(&mut self, params: &Value) -> Value {
        let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
        let Some(path) = uri_to_path(uri).map(|path| canon(&path)) else {
            return Value::Null;
        };
        let root = Unit::of(&path).key().to_path_buf();
        let Some((sources, all)) = self.unit_symbols(&root) else {
            return Value::Null;
        };
        let Some((_, symbols)) = all.iter().find(|(file, _)| canon(file) == path) else {
            return Value::Null;
        };
        Value::Array(
            symbols
                .iter()
                .map(|symbol| symbol_json(symbol, &sources))
                .collect(),
        )
    }

    /// Every symbol of every analysed unit whose name matches `query`.
    fn workspace_symbol(&mut self, params: &Value) -> Value {
        let query = params["query"].as_str().unwrap_or_default().to_lowercase();
        let roots: Vec<PathBuf> = self.analyses.keys().cloned().collect();
        let mut out = Vec::new();
        for root in roots {
            let Some((sources, all)) = self.unit_symbols(&root) else {
                continue;
            };
            for (path, symbols) in &all {
                let uri = self.uri_of(path);
                for symbol in symbols {
                    flatten(symbol, &query, &sources, &uri, None, &mut out);
                }
            }
        }
        Value::Array(out)
    }

    /// Every use of the name under the cursor.
    fn references(&mut self, params: &Value) -> Value {
        let Some((sources, spans, _)) = self.reference_target(params) else {
            return Value::Null;
        };
        let locations: Vec<Value> = spans
            .into_iter()
            .filter(|span| !span.is_dummy() && (span.file.0 as usize) < sources.files().len())
            .map(|span| {
                let file = sources.file(span.file);
                json!({
                    "uri": self.uri_of(&file.path),
                    "range": range(file, span.lo, span.hi),
                })
            })
            .collect();
        Value::Array(locations)
    }

    /// The same uses, limited to the request's file, as highlights.
    fn document_highlight(&mut self, params: &Value) -> Value {
        let Some((sources, spans, _)) = self.reference_target(params) else {
            return Value::Null;
        };
        let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
        let Some(path) = uri_to_path(uri).map(|path| canon(&path)) else {
            return Value::Null;
        };
        let highlights: Vec<Value> = spans
            .into_iter()
            .filter(|span| (span.file.0 as usize) < sources.files().len())
            .filter(|span| canon(&sources.file(span.file).path) == path)
            .map(|span| {
                let file = sources.file(span.file);
                json!({"range": range(file, span.lo, span.hi), "kind": 2})
            })
            .collect();
        Value::Array(highlights)
    }

    /// The inferred types of unannotated `let` bindings in the requested
    /// range, as `: Type` hints after the binding's name.
    fn inlay_hint(&mut self, params: &Value) -> Value {
        let Some((analysis, file)) = self.locate_file(params) else {
            return Value::Null;
        };
        let sources = analysis.sources.clone();
        let index = analysis.index.clone();
        let Some(id) = u32::try_from(file).ok().map(shiba_span::FileId) else {
            return Value::Null;
        };
        let source = &sources.files()[file];
        let text = &*source.text;
        let mut sink = ErrorSink::new();
        let tokens = tokenize(id, text, &mut sink);
        let parsed = parse_file(id, text, &tokens, &mut sink);
        let mut binds = Vec::new();
        Lets(&mut binds).walk_file(&parsed);
        let at = |which: &Value| -> Option<usize> {
            let line = usize::try_from(which["line"].as_u64()?).ok()?;
            let character = usize::try_from(which["character"].as_u64()?).ok()?;
            offset(source, line, character)
        };
        let (lo, hi) = if params["range"].is_object() {
            match (at(&params["range"]["start"]), at(&params["range"]["end"])) {
                (Some(lo), Some(hi)) => (lo, hi),
                _ => return Value::Array(Vec::new()),
            }
        } else {
            (0, text.len())
        };
        binds.sort_by_key(|span| span.hi);
        binds.dedup();
        let mut hints = Vec::new();
        for span in binds {
            if span.file != id || span.hi as usize > text.len() {
                continue;
            }
            if (span.hi as usize) < lo || (span.hi as usize) > hi {
                continue;
            }
            let ty = index
                .iter()
                .filter(|entry| {
                    entry.def == Some(span)
                        && entry.span.file == id
                        && entry.span.hi == span.hi
                        && entry.span.lo <= span.lo
                })
                .find_map(|entry| entry.ty.as_deref());
            let Some(ty) = ty else { continue };
            let name = sources.snippet(span);
            let Some(shown) = ty
                .strip_prefix(name)
                .and_then(|rest| rest.strip_prefix(": "))
            else {
                continue;
            };
            hints.push(json!({
                "position": position(source, span.hi),
                "label": format!(": {shown}"),
                "kind": 1,
                "paddingLeft": false,
            }));
        }
        Value::Array(hints)
    }

    /// Renames the symbol at the request's position across every editable
    /// source of its unit; a symbol from `std` or with no definition is null.
    fn rename(&mut self, params: &Value) -> Result<Value, String> {
        let new_name = params["newName"].as_str().unwrap_or_default();
        let Some(new_kind) = name_kind(new_name) else {
            return Err(format!("`{new_name}` is not a valid shiba name"));
        };
        let Some((sources, def, spans, sig, shorthand)) = self.rename_target(params) else {
            return Ok(Value::Null);
        };
        if def.is_dummy() || (def.file.0 as usize) >= sources.files().len() {
            return Ok(Value::Null);
        }
        let def_file = sources.file(def.file);
        if !self.editable(&def_file.path) {
            return Ok(Value::Null);
        }
        let old_name = sources.snippet(def).trim();
        if name_kind(old_name).is_some_and(|old| !compatible_name(old, new_kind)) {
            return Err(format!("`{new_name}` cannot rename `{old_name}`"));
        }
        // A field's signature is `name: type`; a local has none.
        let is_field = sig.is_some_and(|sig| sig.starts_with(&format!("{old_name}:")));
        let mut ranges: Vec<(u32, u32, u32)> = Vec::new();
        for span in spans {
            if span.is_dummy() || (span.file.0 as usize) >= sources.files().len() {
                continue;
            }
            let Some((lo, hi)) = name_in(&sources, span, old_name) else {
                continue;
            };
            ranges.push((span.file.0, lo, hi));
        }
        ranges.sort_unstable();
        ranges.dedup();
        let mut changes: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for (id, lo, hi) in ranges {
            let file = sources.file(shiba_span::FileId(id));
            if !self.editable(&file.path) {
                continue;
            }
            // `P { x }` names both the field and the local.
            let punned = shorthand
                .iter()
                .any(|span| (span.file.0, span.lo, span.hi) == (id, lo, hi));
            let text = match (punned, is_field) {
                (false, _) => new_name.to_string(),
                (true, true) => format!("{new_name}: {old_name}"),
                (true, false) => format!("{old_name}: {new_name}"),
            };
            changes
                .entry(self.uri_of(&file.path))
                .or_default()
                .push(json!({
                    "range": range(file, lo, hi),
                    "newText": text,
                }));
        }
        if changes.is_empty() {
            return Ok(Value::Null);
        }
        Ok(json!({"changes": changes}))
    }

    /// The definition under the cursor, its sources, every index span naming
    /// it (the declaration included), its signature, and the shorthand spans.
    #[allow(clippy::type_complexity)]
    fn rename_target(
        &mut self,
        params: &Value,
    ) -> Option<(SourceMap, Span, Vec<Span>, Option<String>, Vec<Span>)> {
        let (analysis, entry) = self.entry_at(params)?;
        let def = entry.def?;
        let sources = analysis.sources.clone();
        let mut spans: Vec<Span> = analysis
            .index
            .iter()
            .filter(|other| other.def == Some(def))
            .map(|other| other.span)
            .collect();
        spans.push(def);
        let shorthand = analysis
            .index
            .iter()
            .filter(|other| other.shorthand)
            .map(|other| other.span)
            .collect();
        Some((sources, def, spans, entry.sig.clone(), shorthand))
    }

    /// Whether `path` is a source the editor may edit: not `std`, and inside
    /// its unit's package (or the lone file itself).
    fn editable(&self, path: &Path) -> bool {
        let path = canon(path);
        if let Some(std) = self.globals.std_path.clone().or_else(default_std) {
            if path.starts_with(canon(&std)) {
                return false;
            }
        }
        match Unit::of(&path) {
            Unit::Package(root) => path.starts_with(canon(&root)),
            Unit::File(file) => path == canon(&file),
        }
    }

    /// The quick fixes overlapping the requested range, plus the file's
    /// `source.fixAll`.
    fn code_action(&mut self, params: &Value) -> Value {
        let Some((analysis, file)) = self.locate_file(params) else {
            return Value::Null;
        };
        let sources = analysis.sources.clone();
        let diagnostics = analysis.diagnostics.clone();
        let at = |which: &Value| -> Option<usize> {
            let line = usize::try_from(which["line"].as_u64()?).ok()?;
            let character = usize::try_from(which["character"].as_u64()?).ok()?;
            offset(&sources.files()[file], line, character)
        };
        let (Some(lo), Some(hi)) = (at(&params["range"]["start"]), at(&params["range"]["end"]))
        else {
            return Value::Null;
        };
        let mut actions = Vec::new();
        for diag in &diagnostics {
            let Some((span, _)) = diag.spans.first() else {
                continue;
            };
            if span.is_dummy()
                || span.file.0 as usize != file
                || (span.hi as usize) < lo
                || (span.lo as usize) > hi
            {
                continue;
            }
            if let Some(action) = self.quick_fix(diag, &sources) {
                actions.push(action);
            }
        }
        if let Some(action) = self.fix_all(&diagnostics, &sources, file) {
            actions.push(action);
        }
        Value::Array(actions)
    }

    /// One diagnostic's certain fixes as a single edit.
    fn quick_fix(&self, diag: &Diagnostic, sources: &SourceMap) -> Option<Value> {
        let certain: Vec<&shiba_diag::Fix> = diag
            .fixes
            .iter()
            .filter(|fix| fix.confidence == Confidence::Certain)
            .collect();
        let first = *certain.first()?;
        let mut changes: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for fix in &certain {
            if fix.span.is_dummy() || (fix.span.file.0 as usize) >= sources.files().len() {
                return None;
            }
            let source = sources.file(fix.span.file);
            changes
                .entry(self.uri_of(&source.path))
                .or_default()
                .push(text_edit(
                    source,
                    fix.span.lo,
                    fix.span.hi,
                    fix.kind,
                    &fix.text,
                ));
        }
        let lsp = self.lsp_diagnostic(diag, sources, "").1;
        Some(json!({
            "title": format!("{}: {}", diag.code.as_str(), fix_title(first)),
            "kind": "quickfix",
            "isPreferred": true,
            "diagnostics": [lsp],
            "edit": {"changes": changes},
        }))
    }

    /// Every certain fix in `file`, as one `source.fixAll` action.
    fn fix_all(
        &self,
        diagnostics: &[Diagnostic],
        sources: &SourceMap,
        file: usize,
    ) -> Option<Value> {
        let edits: Vec<crate::tools::Edit> =
            crate::tools::certain_edits(diagnostics, sources, &|_| true)
                .into_iter()
                .filter(|edit| edit.file.0 as usize == file)
                .collect();
        if edits.is_empty() {
            return None;
        }
        let mut changes: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for edit in edits {
            let source = sources.file(edit.file);
            changes
                .entry(self.uri_of(&source.path))
                .or_default()
                .push(text_edit(source, edit.lo, edit.hi, edit.kind, &edit.text));
        }
        Some(json!({
            "title": "shibac: apply every certain fix",
            "kind": "source.fixAll",
            "isPreferred": false,
            "edit": {"changes": changes},
        }))
    }

    /// The URI a diagnostic belongs to and its LSP form; spanless ones go on `fallback`.
    fn lsp_diagnostic(
        &self,
        diag: &Diagnostic,
        sources: &SourceMap,
        fallback: &str,
    ) -> (String, Value) {
        let zero =
            json!({"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}});
        let primary = diag.spans.first();
        let (uri, place) = match primary {
            Some((span, _))
                if !span.is_dummy() && (span.file.0 as usize) < sources.files().len() =>
            {
                let file = sources.file(span.file);
                (self.uri_of(&file.path), range(file, span.lo, span.hi))
            }
            _ => (fallback.to_string(), zero),
        };
        let mut message = diag.message.clone();
        if let Some((_, Some(label))) = primary {
            let _ = write!(message, "\n{label}");
        }
        for (key, value) in &diag.extra {
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_string);
            let _ = write!(message, "\nnote: {key}: {text}");
        }
        if let Some(fix) = diag.fixes.first() {
            let _ = match fix.kind {
                FixKind::Delete => write!(message, "\nhelp: delete this"),
                FixKind::Insert => write!(message, "\nhelp: insert `{}`", fix.text.trim()),
                FixKind::Replace => write!(message, "\nhelp: replace with `{}`", fix.text.trim()),
                FixKind::Create => write!(
                    message,
                    "\nhelp: create `{}`",
                    fix.path.as_deref().unwrap_or("a file")
                ),
            };
        }
        let related: Vec<Value> = diag
            .spans
            .iter()
            .skip(1)
            .filter(|(span, _)| {
                !span.is_dummy() && (span.file.0 as usize) < sources.files().len()
            })
            .filter_map(|(span, label)| {
                let file = sources.file(span.file);
                Some(json!({
                    "location": {"uri": self.uri_of(&file.path), "range": range(file, span.lo, span.hi)},
                    "message": label.as_ref()?,
                }))
            })
            .collect();
        let severity = match diag.severity {
            Severity::Error => 1,
            Severity::Warning => 2,
            Severity::Note => 3,
        };
        // A client that never asks for code actions still sees the fix,
        // and `codeDescription` names the command that explains the code.
        let fixes: Vec<Value> = diag
            .fixes
            .iter()
            .map(|fix| {
                json!({
                    "title": fix_title(fix),
                    "kind": fix.kind.as_str(),
                    "confidence": fix.confidence.as_str(),
                    "text": fix.text,
                })
            })
            .collect();
        let mut value = json!({
            "range": place,
            "severity": severity,
            "code": diag.code.as_str(),
            "codeDescription": {"href": format!("command:shibac.explain?{}", diag.code.as_str())},
            "source": "shibac",
            "message": message,
            "data": {"fixes": fixes},
        });
        if !related.is_empty() {
            value["relatedInformation"] = Value::Array(related);
        }
        (uri, value)
    }

    /// The client's URI for an open file, else one built from `path`.
    fn uri_of(&self, path: &Path) -> String {
        match self.docs.get(&canon(path)) {
            Some(doc) => doc.uri.clone(),
            None => path_to_uri(path),
        }
    }

    /// One full-document edit, `[]` when canonical, `null` when unparsable.
    fn format(&self, params: &Value) -> Value {
        let Some(path) = params["textDocument"]["uri"].as_str().and_then(uri_to_path) else {
            return Value::Null;
        };
        let text = match self.docs.get(&canon(&path)) {
            Some(doc) => doc.text.clone(),
            None => match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(_) => return Value::Null,
            },
        };
        let mut sources = SourceMap::new();
        let mut sink = ErrorSink::new();
        let id = sources.add_file(&path, text.clone());
        let tokens = tokenize(id, sources.text(id), &mut sink);
        let parsed = parse_file(id, sources.text(id), &tokens, &mut sink);
        if sink.has_errors() {
            return Value::Null;
        }
        if is_canonical(&parsed, &sources, &text) {
            return json!([]);
        }
        let formatted = format_file(&parsed, &sources);
        let file = sources.file(id);
        json!([{"range": range(file, 0, text.len() as u32), "newText": formatted}])
    }
}

/// The owner and the name a signature names: `fn Point::total(&self)`
/// is `("Point", "total")`, and `impl Point` + `fn total(&self)` is too.
fn sig_name(sig: &str) -> Option<(Option<String>, String)> {
    let mut lines = sig.lines().rev();
    let head = lines.next()?.trim().strip_prefix("fn ")?;
    let name = head.split_once('(')?.0.trim();
    if let Some((owner, name)) = name.split_once("::") {
        return Some((Some(owner.to_string()), name.to_string()));
    }
    let owner = lines
        .find_map(|line| line.trim().strip_prefix("impl "))
        .map(type_name);
    Some((owner, name.to_string()))
}

/// The offset of the `)` that closes the `(` at `open`.
fn matching_paren(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (at, c) in text[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(open + at);
                }
            }
            _ => {}
        }
    }
    None
}

/// How many top-level commas lie between `open` and `at`.
fn commas_between(text: &str, open: usize, at: usize) -> usize {
    let mut depth = 0usize;
    let mut count = 0usize;
    for c in text[open..at].chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 1 => count += 1,
            _ => {}
        }
    }
    count
}

/// `a: i32, b: i32` as `["a: i32", "b: i32"]`.
fn split_top_level(inside: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (at, c) in inside.char_indices() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' | '>' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(inside[start..at].trim().to_string());
                start = at + 1;
            }
            _ => {}
        }
    }
    let last = inside[start..].trim();
    if !last.is_empty() {
        parts.push(last.to_string());
    }
    parts.into_iter().filter(|part| !part.is_empty()).collect()
}

/// A type as its owner name: `&Point` is `Point`, `Vec<T>` is `Vec`.
fn type_name(ty: &str) -> String {
    // A binding's entry is `name: type`, a field's is `field: type`.
    let ty = ty.trim();
    let ty = ty.rsplit_once(": ").map_or(ty, |(_, ty)| ty);
    let ty = ty
        .strip_prefix('&')
        .map_or(ty, |rest| rest.trim_start_matches("mut").trim());
    let ty = ty.split('<').next().unwrap_or(ty).trim();
    ty.rsplit("::").next().unwrap_or(ty).trim().to_string()
}

/// The names `let` binds in patterns with no type annotation.
struct Lets<'a>(&'a mut Vec<Span>);

impl<'ast> Visitor<'ast> for Lets<'_> {
    fn walk_stmt(&mut self, stmt: &'ast ast::Stmt) {
        match &stmt.kind {
            ast::StmtKind::Let(pat, ty, value) => {
                if ty.is_none() && value.is_some() {
                    bind_spans(pat, self.0);
                }
                self.walk_pattern(pat);
                if let Some(value) = value {
                    self.walk_expr(value);
                }
            }
            ast::StmtKind::Expr(expr) => self.walk_expr(expr),
            ast::StmtKind::Item(item) => self.walk_item(item),
        }
    }
}

/// The name spans a pattern binds.
fn bind_spans(pat: &ast::Pattern, out: &mut Vec<Span>) {
    match &pat.kind {
        ast::PatKind::Bind(_, _, name, sub) => {
            out.push(name.span);
            if let Some(sub) = sub {
                bind_spans(sub, out);
            }
        }
        ast::PatKind::Tuple(pats) | ast::PatKind::Slice(pats) | ast::PatKind::Or(pats) => {
            for pat in pats {
                bind_spans(pat, out);
            }
        }
        ast::PatKind::TupleStruct(_, pats) => {
            for pat in pats {
                bind_spans(pat, out);
            }
        }
        ast::PatKind::Struct(_, fields, _) => {
            for (_, pat) in fields {
                bind_spans(pat, out);
            }
        }
        ast::PatKind::Range(lo, hi, _) => {
            bind_spans(lo, out);
            bind_spans(hi, out);
        }
        ast::PatKind::Ref(_, inner) => bind_spans(inner, out),
        ast::PatKind::Wild | ast::PatKind::Lit(_) | ast::PatKind::Path(_) | ast::PatKind::Rest => {}
    }
}

/// Which namespace a valid shiba name belongs to, as the lexer classifies it.
#[derive(Clone, Copy)]
enum NameKind {
    Value,
    Type,
    Const,
}

/// The namespace of `name` when it is a valid shiba identifier, else `None`.
fn name_kind(name: &str) -> Option<NameKind> {
    if name.is_empty() || name == "_" || Keyword::from_name(name).is_some() {
        return None;
    }
    let first = name.chars().next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some(match classify_ident(name) {
        TokenKind::ConstIdent => NameKind::Const,
        TokenKind::TypeIdent => NameKind::Type,
        TokenKind::Ident => {
            // `violates_case`: a lowercase name with a capital is rejected.
            if name.chars().any(|c| c.is_ascii_uppercase()) {
                return None;
            }
            NameKind::Value
        }
        _ => return None,
    })
}

/// Whether a name of `old`'s namespace may become a name of `new`'s.
fn compatible_name(old: NameKind, new: NameKind) -> bool {
    match (old, new) {
        (NameKind::Value, NameKind::Value) => true,
        (NameKind::Type, NameKind::Type) => true,
        (NameKind::Const, NameKind::Const) => true,
        // A single capital is a `TypeIdent` the parser also takes for a const.
        (NameKind::Const, NameKind::Type) => true,
        _ => false,
    }
}

/// The range of the identifier `name` inside `span`, when `span` is wider
/// than the name itself.
fn name_in(sources: &SourceMap, span: Span, name: &str) -> Option<(u32, u32)> {
    if sources.snippet(span) == name {
        return Some((span.lo, span.hi));
    }
    let text = sources.snippet(span);
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    for (at, _) in text.match_indices(name) {
        let hi = at + name.len();
        if text[..at].chars().next_back().is_some_and(ident)
            || text[hi..].chars().next().is_some_and(ident)
        {
            continue;
        }
        return Some((span.lo + at as u32, span.lo + hi as u32));
    }
    None
}

/// Whether `outer` holds `inner`.
fn contains(outer: Span, inner: Span) -> bool {
    outer.file == inner.file && outer.lo <= inner.lo && inner.hi <= outer.hi
}

/// The innermost function of `all` that holds `span`, or `span` itself
/// when nothing does.
fn enclosing_fn(all: &[(PathBuf, Vec<Symbol>)], span: Span) -> (Span, Span) {
    let mut best = (span, span);
    let mut best_len = u32::MAX;
    fn walk(symbols: &[Symbol], span: Span, best: &mut (Span, Span), best_len: &mut u32) {
        for symbol in symbols {
            if symbol.span.file == span.file
                && symbol.span.lo <= span.lo
                && span.hi <= symbol.span.hi
                && symbol.kind == KIND_FUNCTION
            {
                let len = symbol.span.hi - symbol.span.lo;
                if len < *best_len {
                    *best = (symbol.span, symbol.selection);
                    *best_len = len;
                }
            }
            walk(&symbol.children, span, best, best_len);
        }
    }
    for (_, symbols) in all {
        walk(symbols, span, &mut best, &mut best_len);
    }
    best
}

/// The functions that `body`, of the function `target`, calls, and where. `is_function` looks
/// through the symbols of `std` too, so it is asked only about a name in `body`.
fn calls_from(
    index: &[IndexEntry],
    target: Span,
    body: Span,
    mut is_function: impl FnMut(Span) -> bool,
) -> Vec<(Span, Vec<Span>)> {
    let mut groups: Vec<(Span, Vec<Span>)> = Vec::new();
    for entry in index {
        let Some(def) = entry.def else {
            continue;
        };
        if def == target || entry.span == def || !contains(body, entry.span) {
            continue;
        }
        // A call's target is a function; a local or a type is not a call.
        if !is_function(def) {
            continue;
        }
        match groups.iter_mut().find(|(to, _)| *to == def) {
            Some((_, spans)) => spans.push(entry.span),
            None => groups.push((def, vec![entry.span])),
        }
    }
    groups
}

/// The symbol whose name span is `selection`.
fn symbol_at(all: &[(PathBuf, Vec<Symbol>)], selection: Span) -> Option<&Symbol> {
    fn walk(symbols: &[Symbol], selection: Span) -> Option<&Symbol> {
        for symbol in symbols {
            if symbol.selection == selection {
                return Some(symbol);
            }
            if let Some(found) = walk(&symbol.children, selection) {
                return Some(found);
            }
        }
        None
    }
    all.iter().find_map(|(_, symbols)| walk(symbols, selection))
}

/// The symbols a parsed file declares, nested by container.
fn document_symbols(file: &ast::File, sources: &SourceMap) -> Vec<Symbol> {
    let detail = |span: Span| {
        sources
            .snippet(span)
            .lines()
            .next()
            .map(|line| line.trim().trim_end_matches('{').trim().to_string())
    };
    let named = |name: &ast::Ident, kind: u32, span: Span, children: Vec<Symbol>| Symbol {
        name: name.name.to_string(),
        kind,
        span,
        selection: name.span,
        detail: detail(span),
        children,
    };
    let field_symbols = |fields: &[ast::Field]| -> Vec<Symbol> {
        fields
            .iter()
            .map(|field| Symbol {
                name: field.name.name.to_string(),
                kind: KIND_FIELD,
                span: field.span,
                selection: field.name.span,
                detail: detail(field.span),
                children: Vec::new(),
            })
            .collect()
    };
    let members = |items: &[ast::Item]| -> Vec<Symbol> {
        items
            .iter()
            .filter_map(|item| item_symbol(item, sources))
            .collect()
    };
    file.items
        .iter()
        .filter_map(|item| match &item.kind {
            ast::ItemKind::Struct(decl) => {
                let children = match &decl.kind {
                    ast::StructKind::Named(fields) | ast::StructKind::Tuple(fields) => {
                        field_symbols(fields)
                    }
                    ast::StructKind::Unit => Vec::new(),
                };
                Some(named(&decl.name, KIND_STRUCT, item.span, children))
            }
            ast::ItemKind::Enum(decl) => {
                let children = decl
                    .variants
                    .iter()
                    .map(|variant| {
                        let mut children = Vec::new();
                        if let ast::VariantKind::Struct(fields) = &variant.kind {
                            children = field_symbols(fields);
                        }
                        Symbol {
                            name: variant.name.name.to_string(),
                            kind: KIND_ENUM_MEMBER,
                            span: variant.span,
                            selection: variant.name.span,
                            detail: detail(variant.span),
                            children,
                        }
                    })
                    .collect();
                Some(named(&decl.name, KIND_ENUM, item.span, children))
            }
            ast::ItemKind::Trait(decl) => Some(named(
                &decl.name,
                KIND_INTERFACE,
                item.span,
                members(&decl.members),
            )),
            ast::ItemKind::Impl(decl) => {
                let owner = sources
                    .snippet(decl.self_ty.span)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let keyword = if decl.trait_.is_some() {
                    "impl for"
                } else {
                    "impl"
                };
                Some(Symbol {
                    name: owner,
                    kind: KIND_CLASS,
                    span: item.span,
                    selection: decl.self_ty.span,
                    detail: Some(format!(
                        "{keyword} {}",
                        detail(item.span).unwrap_or_default()
                    )),
                    children: members(&decl.members),
                })
            }
            _ => item_symbol(item, sources),
        })
        .collect()
}

/// One item as a symbol, without its own children (a `fn`, a `const`, ...).
fn item_symbol(item: &ast::Item, sources: &SourceMap) -> Option<Symbol> {
    let (name, kind) = match &item.kind {
        ast::ItemKind::Fn(decl) => (&decl.name, KIND_FUNCTION),
        ast::ItemKind::Const(decl) => (&decl.name, KIND_CONSTANT),
        ast::ItemKind::Static(decl) => (&decl.name, KIND_VARIABLE),
        ast::ItemKind::TypeAlias(decl) => (&decl.name, KIND_TYPE_PARAM),
        ast::ItemKind::Struct(decl) => (&decl.name, KIND_STRUCT),
        ast::ItemKind::Enum(decl) => (&decl.name, KIND_ENUM),
        ast::ItemKind::Trait(decl) => (&decl.name, KIND_INTERFACE),
        _ => return None,
    };
    let detail = sources
        .snippet(item.span)
        .lines()
        .next()
        .map(|line| line.trim().trim_end_matches('{').trim().to_string());
    Some(Symbol {
        name: name.name.to_string(),
        kind,
        span: item.span,
        selection: name.span,
        detail,
        children: Vec::new(),
    })
}

/// A document symbol as LSP JSON.
fn symbol_json(symbol: &Symbol, sources: &SourceMap) -> Value {
    let file = sources.file(symbol.span.file);
    let children: Vec<Value> = symbol
        .children
        .iter()
        .map(|child| symbol_json(child, sources))
        .collect();
    let mut value = json!({
        "name": symbol.name,
        "kind": symbol.kind,
        "range": range(file, symbol.span.lo, symbol.span.hi),
        "selectionRange": range(file, symbol.selection.lo, symbol.selection.hi),
    });
    if let Some(detail) = &symbol.detail {
        value["detail"] = json!(detail);
    }
    if !children.is_empty() {
        value["children"] = json!(children);
    }
    value
}

/// A symbol as a `workspace/symbol` result, its children flattened after it.
fn flatten(
    symbol: &Symbol,
    query: &str,
    sources: &SourceMap,
    uri: &str,
    container: Option<&str>,
    out: &mut Vec<Value>,
) {
    if query.is_empty() || symbol.name.to_lowercase().contains(query) {
        let file = sources.file(symbol.span.file);
        let mut value = json!({
            "name": symbol.name,
            "kind": symbol.kind,
            "location": {
                "uri": uri,
                "range": range(file, symbol.span.lo, symbol.span.hi),
            },
        });
        if let Some(container) = container {
            value["containerName"] = json!(container);
        }
        out.push(value);
    }
    for child in &symbol.children {
        flatten(child, query, sources, uri, Some(&symbol.name), out);
    }
}

/// A one-line description of a fix, for a code action's title.
fn fix_title(fix: &shiba_diag::Fix) -> String {
    match fix.kind {
        FixKind::Delete => "delete this".to_string(),
        FixKind::Insert => format!("insert `{}`", fix.text.trim()),
        FixKind::Replace => format!("replace with `{}`", fix.text.trim()),
        FixKind::Create => format!("create `{}`", fix.path.as_deref().unwrap_or("a file")),
    }
}

/// The LSP `TextEdit` a fix of `lo..hi` makes; an insert is an empty range.
fn text_edit(file: &SourceFile, lo: u32, hi: u32, kind: FixKind, text: &str) -> Value {
    let range = match kind {
        FixKind::Insert => range(file, lo, lo),
        FixKind::Delete | FixKind::Replace | FixKind::Create => range(file, lo, hi),
    };
    json!({"range": range, "newText": text})
}

fn publish(uri: &str, diagnostics: Vec<Value>) {
    notify(
        "textDocument/publishDiagnostics",
        json!({"uri": uri, "diagnostics": diagnostics}),
    );
}

fn range(file: &SourceFile, lo: u32, hi: u32) -> Value {
    json!({"start": position(file, lo), "end": position(file, hi.max(lo))})
}

/// The 0-based line and UTF-16 character of a byte offset.
fn position(file: &SourceFile, offset: u32) -> Value {
    let mut offset = (offset as usize).min(file.text.len());
    while !file.text.is_char_boundary(offset) {
        offset -= 1;
    }
    let line = match file.line_starts.binary_search(&(offset as u32)) {
        Ok(line) => line,
        Err(line) => line.saturating_sub(1),
    };
    let start = file.line_starts[line] as usize;
    let character = file.text[start..offset].encode_utf16().count();
    json!({"line": line, "character": character})
}

/// The byte offset of a 0-based line and UTF-16 character.
fn offset(file: &SourceFile, line: usize, character: usize) -> Option<usize> {
    let start = *file.line_starts.get(line)? as usize;
    let mut units = 0;
    for (at, c) in file.text[start..].char_indices() {
        if units >= character || c == '\n' {
            return Some(start + at);
        }
        units += c.len_utf16();
    }
    Some(file.text.len())
}

/// The `///` lines right above the line holding `offset`, past attributes.
fn doc_above(file: &SourceFile, offset: u32) -> String {
    let line = match file.line_starts.binary_search(&offset) {
        Ok(line) => line,
        Err(line) => line.saturating_sub(1),
    };
    let mut docs = Vec::new();
    for above in (0..line).rev() {
        let start = file.line_starts[above] as usize;
        let end = file.line_starts[above + 1] as usize;
        let text = file.text[start..end].trim();
        if let Some(doc) = text.strip_prefix("///") {
            docs.push(doc.strip_prefix(' ').unwrap_or(doc));
        } else if !text.starts_with("#[") {
            break;
        }
    }
    docs.reverse();
    docs.join("\n")
}

fn canon(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// The path of a `file:` URI.
fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    if cfg!(windows) {
        if let Some(unc) = unc_of_uri(rest) {
            return Some(PathBuf::from(unc));
        }
    }
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let path = percent_decode(rest)?;
    Some(PathBuf::from(windows_drive_path(&path)))
}

/// `text` with each `%XX` replaced by its byte; `None` if that is not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// `srv/share/x` (what follows `file://`) as the UNC path `\\srv\share\x`;
/// `None` without a host, or for `localhost`.
fn unc_of_uri(rest: &str) -> Option<String> {
    let (host, path) = rest.split_once('/')?;
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    // `wsl%24` is the host `wsl$`.
    let host = percent_decode(host)?;
    let path = percent_decode(path)?;
    Some(format!(r"\\{host}\{}", path.replace('/', r"\")))
}

/// `/C:/x/y` as `C:/x/y`: a Windows `file:` URI puts a slash before the
/// drive, and editors send the colon as `%3A`, which is decoded by now.
#[cfg(windows)]
fn windows_drive_path(path: &str) -> &str {
    let bytes = path.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        &path[1..]
    } else {
        path
    }
}

#[cfg(not(windows))]
fn windows_drive_path(path: &str) -> &str {
    path
}

/// The `file:` URI of an absolute path.
fn path_to_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        windows_path_to_uri(&text)
    } else {
        format!("file://{}", percent_encode(&text, false))
    }
}

/// The URI of a Windows path: `C:\x` is `file:///C:/x`, `\\srv\share\x` and
/// `\\?\UNC\srv\share\x` are `file://srv/share/x`, and a `\\?\` prefix on a
/// drive path is dropped.
fn windows_path_to_uri(text: &str) -> String {
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\").or_else(|| {
        text.strip_prefix(r"\\")
            .filter(|rest| !rest.starts_with('?'))
    }) {
        return format!("file://{}", percent_encode(&unc.replace('\\', "/"), false));
    }
    let plain = text.strip_prefix(r"\\?\").unwrap_or(text);
    let mut slashed = plain.replace('\\', "/");
    if !slashed.starts_with('/') {
        slashed.insert(0, '/');
    }
    format!("file://{}", percent_encode(&slashed, true))
}

/// `text` with every byte but `-._~/` and alphanumerics as `%XX`; with
/// `drive`, the colon of a leading `/C:` stays.
fn percent_encode(text: &str, drive: bool) -> String {
    let mut out = String::new();
    for (at, byte) in text.bytes().enumerate() {
        let drive_colon = drive && at == 2 && byte == b':';
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) || drive_colon {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use clap::Parser;

    fn globals(args: &[&str]) -> Globals {
        Cli::try_parse_from(
            ["shibac"]
                .into_iter()
                .chain(args.iter().copied())
                .chain(["lsp"]),
        )
        .expect("parse")
        .globals
    }

    fn dir(server: &Server) -> Option<PathBuf> {
        server.globals.target_dir.clone()
    }

    fn init(server: &mut Server, dir: &str) {
        server.apply_init_options(&json!({"initializationOptions": {"targetDir": dir}}));
    }

    fn abs(rel: &str) -> PathBuf {
        std::env::current_dir().expect("cwd").join(rel)
    }

    /// It asked about every name of the package and `std`: 14 s for a small program.
    #[test]
    fn outgoing_calls_look_up_only_the_names_in_the_body() {
        let span = |lo, hi| Span::new(shiba_span::FileId(0), lo, hi);
        let entry = |at, def| IndexEntry {
            span: at,
            ty: None,
            sig: None,
            def: Some(def),
            shorthand: false,
            shape: None,
            holds: shiba_driver::Holds::default(),
        };
        let (target, body) = (span(3, 7), span(0, 100));
        let (called, local) = (span(200, 205), span(10, 11));
        let mut index = vec![
            entry(span(20, 25), called),
            entry(span(30, 35), called),
            entry(span(40, 41), local),
        ];
        index.extend((0..1000).map(|at| entry(span(1000 + at, 1001 + at), called)));
        let mut asked = 0;
        let groups = calls_from(&index, target, body, |def| {
            asked += 1;
            def == called
        });
        assert_eq!(groups, [(called, vec![span(20, 25), span(30, 35)])]);
        assert_eq!(asked, 3);
    }

    /// Flag > initializationOptions > env > default.
    #[test]
    fn target_dir_precedence() {
        let env = || Some("e".into());
        // default
        let server = Server::with_env(&globals(&[]), None);
        assert_eq!(dir(&server), None);
        // env, relative to the working directory
        let server = Server::with_env(&globals(&[]), env());
        assert_eq!(dir(&server), Some(abs("e")));
        // an empty variable is unset
        let server = Server::with_env(&globals(&[]), Some("".into()));
        assert_eq!(dir(&server), None);
        // init beats env
        let mut server = Server::with_env(&globals(&[]), env());
        init(&mut server, "i");
        assert_eq!(dir(&server), Some(abs("i")));
        // init alone beats the default
        let mut server = Server::with_env(&globals(&[]), None);
        init(&mut server, "i");
        assert_eq!(dir(&server), Some(abs("i")));
        // an empty init value changes nothing
        let mut server = Server::with_env(&globals(&[]), env());
        init(&mut server, "");
        assert_eq!(dir(&server), Some(abs("e")));
        // the flag beats init and env
        let mut server = Server::with_env(&globals(&["--target-dir", "f"]), env());
        init(&mut server, "i");
        assert_eq!(dir(&server), Some(abs("f")));
    }

    /// Two sessions of one package with different dirs share no path, and the
    /// default stays `<root>/target`.
    #[test]
    fn sessions_with_different_dirs_are_isolated() {
        // Absolute on every system: `/x/a` has no drive on Windows.
        let base_dir = std::env::temp_dir();
        let (dir_a, dir_b) = (base_dir.join("x/a"), base_dir.join("x/b"));
        let root = base_dir.join("pkg");
        let root = root.as_path();
        let a = Server::with_env(&globals(&["--target-dir", dir_a.to_str().unwrap()]), None);
        let b = Server::with_env(&globals(&["--target-dir", dir_b.to_str().unwrap()]), None);
        let plain = Server::with_env(&globals(&[]), None);
        let base = |server: &Server| crate::context::target_base(&server.globals, root);
        assert_eq!(base(&a), dir_a);
        assert_eq!(base(&b), dir_b);
        assert_eq!(base(&plain), root.join("target"));
    }

    #[test]
    fn windows_paths_become_file_uris() {
        assert_eq!(windows_path_to_uri(r"C:\x y\z"), "file:///C:/x%20y/z");
        assert_eq!(windows_path_to_uri(r"\\?\C:\x\z"), "file:///C:/x/z");
        assert_eq!(windows_path_to_uri(r"\\srv\share\x"), "file://srv/share/x");
        assert_eq!(
            windows_path_to_uri(r"\\?\UNC\srv\share\x"),
            "file://srv/share/x"
        );
    }

    #[test]
    fn a_unc_uri_is_a_unc_path_and_back() {
        assert_eq!(
            unc_of_uri("srv/share/x%20y").as_deref(),
            Some(r"\\srv\share\x y")
        );
        assert_eq!(
            unc_of_uri("wsl%24/Ubuntu/x").as_deref(),
            Some(r"\\wsl$\Ubuntu\x")
        );
        assert_eq!(unc_of_uri("localhost/x"), None);
        assert_eq!(unc_of_uri("/x"), None);
        assert_eq!(unc_of_uri("srv"), None);
        for path in [r"\\srv\share\x y\z", r"\\?\UNC\srv\share\x"] {
            let uri = windows_path_to_uri(path);
            let back = unc_of_uri(uri.strip_prefix("file://").expect("scheme"));
            assert_eq!(
                back.as_deref(),
                Some(path.replace(r"\\?\UNC\", r"\\").as_str())
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn file_uris_round_trip_on_windows() {
        for uri in ["file:///C:/x/y", "file:///c%3A/x/y", "file://srv/share/x"] {
            let path = uri_to_path(uri).expect("a path");
            let again = path_to_uri(&path);
            assert_eq!(uri_to_path(&again), Some(path), "{uri} -> {again}");
        }
        assert_eq!(
            uri_to_path("file://srv/share/x"),
            Some(PathBuf::from(r"\\srv\share\x"))
        );
        assert_eq!(uri_to_path("file:///c%3A/x"), Some(PathBuf::from("c:/x")));
    }
}
