//! R26: with a package for `tokio`, a future kept as a value is a closure that does its
//! work when called. A future is as lazy, so nothing starts early.

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;

use proc_macro2::TokenStream;
use quote::ToTokens;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, Pat, Stmt, Type};

use crate::behaviour::{bare, EARLY, LOST, MAYBE, RESUMED, TWICE};
use crate::edits::Edits;
use crate::names::{self, Crate};
use crate::rules::{arguments, count, range, whole_line, Rewritten};
use crate::scopes::{Called, Here, Own, Ty};
use crate::{comments, scopes, selects};

const RULE: &str = "R26 futures as closures";

/// Whether a call of `name`, of `std` or a bundled package, is what Rust waits for, not one that
/// only gives back what it was given.
#[must_use]
pub fn is_wait(name: &str, of_std: bool) -> bool {
    if of_std {
        return name == "ready" || name != "scope" && WAITS.contains(&name);
    }
    ["insert", "remove"].contains(&name) || !TAKES.contains(&name)
}

/// Whether the function `name` of a bundled package runs the futures of the function it is
/// given: that does the work when it is called.
#[must_use]
pub fn is_run(name: &str) -> bool {
    FLAT_STREAMS.contains(&name)
        || FLAT_CELLS.contains(&name)
        || ["try_unfold", "unfold"].contains(&name)
}

/// Whether the rule is on.
pub fn stands(crates: &Crate) -> bool {
    crates.standing.contains("tokio")
}

pub fn rewrite(
    text: &str,
    file: &syn::File,
    crates: &Crate,
    here: &Here<'_>,
    edits: &mut Edits,
    out: &mut Rewritten,
) {
    if !stands(crates) {
        return;
    }
    let uses = names::uses(file);
    for item in &uses {
        let of_futures = |leaf: &names::Leaf| {
            let path = leaf.path.join("::");
            [
                "std::future::Future",
                "std::future::IntoFuture",
                "std::pin::Pin",
            ]
            .contains(&path.as_str())
        };
        if !item.leaves.is_empty() && item.leaves.iter().all(of_futures) {
            edits.replace(whole_line(text, item.place.clone()), "");
        }
    }
    let mut futures = Futures {
        text,
        crates,
        here: Here {
            test: here.test.clone(),
            ..Here::new(here.calls, here.at.clone())
        },
        holders: comments::holders(file),
        scopes: Vec::new(),
        generics: Generics::default(),
        waited: BTreeSet::new(),
        handed: BTreeSet::new(),
        takes: HashMap::new(),
        settled: BTreeSet::new(),
        wanted: HashMap::new(),
        used_up: BTreeSet::new(),
        flat: BTreeSet::new(),
        once: BTreeSet::new(),
        copies: BTreeSet::new(),
        detached: BTreeSet::new(),
        own: None,
        awaited: false,
        joined: false,
        mapped: false,
        typed: BTreeSet::new(),
        boxed: false,
        edits,
        out,
    };
    futures.module(&file.items, |futures| visit::visit_file(futures, file));
}

/// What `let nap = gap();` becomes, where `gap` is `|| sleep(second)`.
const LATER: &str = "the time of this `sleep` or `timeout` runs from the `.await`, not from here";

/// The lines where the closure `name` is used other than as `name().await`.
struct Kept {
    name: String,
    lines: BTreeSet<usize>,
}

impl Kept {
    /// `name(..)`, which is awaited as soon as it is made.
    fn at_once(&mut self, value: &Expr) -> bool {
        match bare(value) {
            Expr::Call(call) if ident(&call.func).as_ref() == Some(&self.name) => {
                call.args.iter().for_each(|given| self.visit_expr(given));
                true
            }
            _ => false,
        }
    }
}

impl<'ast> Visit<'ast> for Kept {
    fn visit_expr_await(&mut self, wait: &'ast syn::ExprAwait) {
        if self.at_once(&wait.base) {
            return;
        }
        match bare(&wait.base) {
            // `timeout(limit, name()).await`
            Expr::Call(call)
                if ident_of(&call.func)
                    .is_some_and(|name| name == "timeout" || name == "timeout_at") =>
            {
                for given in &call.args {
                    if !self.at_once(given) {
                        self.visit_expr(given);
                    }
                }
            }
            other => self.visit_expr(other),
        }
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        if path.path.is_ident(&self.name) {
            self.lines.insert(path.span().start().line);
        }
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let waits = (call.path.segments.last()).is_some_and(|last| {
            ["join", "try_join", "select"]
                .iter()
                .any(|it| last.ident == it)
        });
        let given = arguments(call);
        // Beside other work the `.await` may come late.
        let only = |given: &Expr| matches!(bare(given), Expr::Call(call) if ident(&call.func).as_ref() == Some(&self.name));
        let waits = waits && given.iter().all(only);
        for given in &given {
            if !(waits && self.at_once(given)) {
                self.visit_expr(given);
            }
        }
    }
}

/// What a name or a value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A future, which is a closure now.
    Future,
    /// What gives one when called.
    Maker,
    /// What waits by itself when called.
    Work,
    /// An iterator of tasks.
    Tasks,
    Other,
}

#[derive(Debug, Clone)]
struct Name {
    kind: Kind,
    ty: Ty,
    /// Where `mut` goes, if it is not there.
    fixed: Option<usize>,
    /// Whether it is declared a `&` or `&mut`.
    refers: bool,
    /// Whether its type is written.
    typed: bool,
    /// Whether it is a closure that has values of its own, which go when it was awaited.
    owns: bool,
    /// The stream it gives, if it is a closure that gives one.
    stream: Option<Ty>,
    /// What its `Some` or `Ok` holds, and whether that is a reference.
    inside: Option<(Ty, bool)>,
    /// What a loop over it takes.
    each: Option<Ty>,
    /// Whether it is declared a `&mut`.
    lends: bool,
    /// Whether it is surely a `&`.
    shared: bool,
}

/// The type parameters of a function that are futures, that give one, and that wait.
#[derive(Debug, Default, Clone)]
struct Generics {
    futures: BTreeSet<String>,
    makers: BTreeSet<String>,
    /// Those with a bound of `AsyncFn(..)`: they wait by themselves when called.
    works: BTreeSet<String>,
}

/// What an `.await` after a call becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// Nothing: the call waits by itself.
    Runs,
    /// `()`: the call gives a closure.
    Gives,
    /// `.wait_task()`: it gives a task, or may. A compile error if it does not.
    Task,
}

/// Where a call becomes a closure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// It is used up, or kept, in this function.
    Here,
    /// It may leave the function.
    Away,
}

struct Futures<'a> {
    text: &'a str,
    crates: &'a Crate,
    here: Here<'a>,
    holders: Vec<Range<usize>>,
    scopes: Vec<HashMap<String, Name>>,
    generics: Generics,
    /// Where each `let` starts whose name is used as a future.
    waited: BTreeSet<usize>,
    /// Where the closures start that a function of the project is given: one that takes what
    /// gives a future gets just that.
    handed: BTreeSet<usize>,
    /// What each such closure takes, by where it starts, if its function says so.
    takes: HashMap<usize, Vec<Ty>>,
    /// The calls that need nothing more.
    settled: BTreeSet<(usize, usize)>,
    /// The calls given to a parameter that is a future.
    wanted: HashMap<(usize, usize), Place>,
    /// The streams of a method that waits for their end.
    used_up: BTreeSet<(usize, usize)>,
    /// What a closure given to one of `FLAT` ends with.
    flat: BTreeSet<(usize, usize)>,
    /// Those of a closure that may be called only once.
    once: BTreeSet<(usize, usize)>,
    /// Where one starts that has values of its own at each call.
    copies: BTreeSet<usize>,
    /// The calls given to what surely, or by its name, starts a task: it can borrow no local.
    detached: BTreeSet<(usize, usize)>,
    /// How the function at hand takes its `self`.
    own: Option<Own>,
    /// Whether what is at hand is waited for before the statement ends.
    awaited: bool,
    /// Whether the next call is a `sleep` or `timeout` given to `join!`.
    joined: bool,
    /// Whether the next call is the body of a closure given to `map`: it runs more than once,
    /// so it may only borrow what it does not bind.
    mapped: bool,
    /// Where each `Box::pin` starts that gets a `dyn FnOnce` type.
    typed: BTreeSet<usize>,
    /// Whether this module waits for what may be a boxed closure.
    boxed: bool,
    edits: &'a mut Edits,
    out: &'a mut Rewritten,
}

/// Whether `call`, of `path`, is of a method: `x.f()` or `T::f(x)`.
fn is_method_of(path: &[String], call: &Expr) -> bool {
    let of = path.iter().rev().nth(1);
    matches!(call, Expr::MethodCall(_)) || of.is_some_and(|of| of.starts_with(char::is_uppercase))
}

fn key(expr: &Expr) -> (usize, usize) {
    let place = range(expr);
    (place.start, place.end)
}

/// The value a block or closure body ends with.
fn tail(body: &Expr) -> &Expr {
    if let Expr::Block(block) = body {
        if let Some(Stmt::Expr(last, None)) = block.block.stmts.last() {
            return tail(last);
        }
    }
    bare(body)
}

fn ident(expr: &Expr) -> Option<String> {
    match bare(expr) {
        Expr::Path(path) => path.path.get_ident().map(ToString::to_string),
        _ => None,
    }
}

/// Whether making `expr` now or later is the same, as far as it can move or borrow.
pub fn is_pure(expr: &Expr) -> bool {
    match expr {
        Expr::Path(_) | Expr::Lit(_) | Expr::Closure(_) | Expr::Async(_) => true,
        Expr::Field(field) => is_pure(&field.base),
        Expr::Paren(inner) => is_pure(&inner.expr),
        Expr::Reference(inner) => is_pure(&inner.expr),
        Expr::Unary(inner) => is_pure(&inner.expr),
        Expr::Tuple(tuple) => tuple.elems.iter().all(is_pure),
        Expr::Array(array) => array.elems.iter().all(is_pure),
        // `Some(x)`
        Expr::Call(call) => {
            matches!(&*call.func, Expr::Path(path) if path.path.segments.last().is_some_and(
                |last| ["Some", "Ok", "Err"].iter().any(|name| last.ident == name)))
                && call.args.iter().all(is_pure)
        }
        _ => false,
    }
}

/// `Duration::from_millis(20)`
fn is_duration(expr: &Expr) -> bool {
    let Expr::Call(call) = expr else {
        return false;
    };
    matches!(&*call.func, Expr::Path(path)
        if path.path.segments.iter().rev().nth(1).is_some_and(|of| of.ident == "Duration"))
        && call.args.iter().all(is_pure)
}

/// The names of `let (a, b) = (c, d);`, each with its value.
fn future_parts(local: &syn::Local) -> Vec<(&syn::PatIdent, &Expr)> {
    let (Pat::Tuple(names), Some(init)) = (&local.pat, &local.init) else {
        return Vec::new();
    };
    let Expr::Tuple(made) = bare(&init.expr) else {
        return Vec::new();
    };
    if init.diverge.is_some() || names.elems.len() != made.elems.len() {
        return Vec::new();
    }
    let pairs = names.elems.iter().zip(&made.elems);
    let pairs = pairs.map(|(name, made)| match name {
        Pat::Ident(name) if name.subpat.is_none() && name.by_ref.is_none() => {
            Some((name, bare(made)))
        }
        _ => None,
    });
    pairs.collect::<Option<_>>().unwrap_or_default()
}

/// The `&a` of `Some(&a)`.
fn some_ref(value: &Expr) -> Option<&Expr> {
    let Expr::Call(call) = value else {
        return None;
    };
    let [inner @ Expr::Reference(_)] = Vec::from_iter(&call.args)[..] else {
        return None;
    };
    (ident(&call.func)? == "Some").then_some(inner)
}

fn is_plain(expr: &Expr) -> bool {
    matches!(expr, Expr::Path(_) | Expr::Lit(_))
}

/// Methods that may start a task, whatever else the project calls so.
const SPAWNS: [&str; 3] = ["spawn", "spawn_blocking", "spawn_local"];

/// Methods of `std` that give what was stored, or what a closure gives.
const TAKES: [&str; 39] = [
    "borrow_mut",
    "clone",
    "deref_mut",
    "expect",
    "fold",
    "get_mut",
    "get_or_insert",
    "get_or_insert_with",
    "get_unchecked_mut",
    "index_mut",
    "insert",
    "into",
    "into_inner",
    "into_mut",
    "leak",
    "map_or",
    "map_or_else",
    "or_default",
    "or_insert",
    "or_insert_with",
    "or_insert_with_key",
    "pop",
    "pop_back",
    "pop_front",
    "push_mut",
    "remove",
    "replace",
    "replace_with",
    "swap_remove",
    "take",
    "to_owned",
    "try_into",
    "unwrap",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "unwrap_unchecked",
    "with",
    "with_borrow_mut",
];

/// Crates whose own functions wait, apart from `SPAWNS` and `TAKES`. A method that the project
/// may have put on their types is not one.
const WAITING: [&str; 21] = [
    "async-stripe",
    "async-stripe-checkout",
    "async-stripe-client-core",
    "axum",
    "axum-core",
    "tower",
    "tower-http",
    "tokio",
    "tokio-util",
    "tokio-stream",
    "tokio-postgres",
    "tokio-tungstenite",
    "futures",
    "futures-util",
    "reqwest",
    "hyper",
    "mockito",
    "moka",
    "sqlx",
    "redis",
    "deadpool-redis",
];

/// Modules and types of those crates whose functions give a plain value.
const VALUE_TYPES: [&str; 6] = ["Body", "Duration", "Instant", "Url", "header", "http"];

/// Crates that name the trait `Stream`.
const STREAMS: [&str; 4] = ["futures", "futures-core", "futures-util", "tokio-stream"];

/// The methods of a stream that wait.
const STREAM_WAITS: [&str; 15] = [
    "all",
    "any",
    "collect",
    "concat",
    "count",
    "fold",
    "for_each",
    "for_each_concurrent",
    "next",
    "select_next_some",
    "try_collect",
    "try_fold",
    "try_for_each",
    "try_for_each_concurrent",
    "try_next",
];

/// What waits in `axum` and `tower`, by name.
const SERVES: [&str; 8] = [
    "call",
    "from_request",
    "from_request_parts",
    "next_field",
    "oneshot",
    "ready",
    "ready_oneshot",
    "run",
];

/// What waits in `mockito`, by name.
const MOCKS: [&str; 5] = [
    "assert_async",
    "create_async",
    "matched_async",
    "remove_async",
    "reset_async",
];

/// What waits in `axum-test`, by name, besides `close`. A request is a value that waits.
const TESTS: [&str; 12] = [
    "assert_receive_json",
    "assert_receive_json_contains",
    "assert_receive_text",
    "assert_receive_text_contains",
    "into_websocket",
    "receive_bytes",
    "receive_json",
    "receive_message",
    "receive_text",
    "send_json",
    "send_message",
    "send_text",
];

/// Methods of a request of `axum-test` that give it back.
const REQUESTS: [&str; 6] = [
    "add_cookie",
    "add_header",
    "add_query_param",
    "add_query_params",
    "form",
    "multipart",
];

/// Functions of `axum`, `tower` and `futures` that call a closure and wait for its future at once: it
/// does its work when called. Methods of the names in `FLAT_METHODS` too.
const FLAT: [(&str, &[&str]); 4] = [
    (
        "axum",
        &[
            "any",
            "connect",
            "delete",
            "fallback",
            "from_fn",
            "from_fn_with_state",
            "get",
            "head",
            "map_request",
            "map_request_with_state",
            "map_response",
            "map_response_with_state",
            "on",
            "options",
            "patch",
            "post",
            "put",
            "trace",
        ],
    ),
    ("tower", &["service_fn"]),
    ("futures", &["try_unfold", "unfold"]),
    ("futures-util", &["try_unfold", "unfold"]),
];

/// Those of `axum`'s routers and web sockets.
const FLAT_METHODS: [&str; 16] = [
    "any",
    "async_predicate",
    "connect",
    "delete",
    "fallback",
    "get",
    "head",
    "method_not_allowed_fallback",
    "on",
    "on_failed_upgrade",
    "on_upgrade",
    "options",
    "patch",
    "post",
    "put",
    "trace",
];

/// Those of the streams of `futures`.
const FLAT_STREAMS: [&str; 7] = [
    "filter",
    "filter_map",
    "fold",
    "for_each",
    "take_while",
    "then",
    "try_for_each",
];

/// Functions and methods whose stream keeps the future of its closure in Rust.
const KEEPS: [&str; 6] = [
    "filter",
    "filter_map",
    "take_while",
    "then",
    "try_unfold",
    "unfold",
];

/// Methods that wait for a stream's end.
const USED_UP: [&str; 9] = [
    "collect",
    "count",
    "fold",
    "for_each",
    "forward",
    "try_collect",
    "try_concat",
    "try_fold",
    "try_for_each",
];

const ROUND: &str = "`buffered` and `buffer_unordered` run rounds of that many futures, and a wait \
                     for the next that a `select!` or `timeout` stops loses the round: Rust goes on \
                     with it";

/// Those of the cells of `tokio`.
const FLAT_CELLS: [&str; 2] = ["get_or_init", "get_or_try_init"];

/// Methods that types of `tokio` have themselves. Only a trait's method of the name can come
/// before one.
const INHERENT: [(&str, &[&str]); 29] = [
    ("tokio::fs::DirBuilder", &["create"]),
    ("tokio::fs::DirEntry", &["file_type", "metadata"]),
    (
        "tokio::fs::File",
        &[
            "metadata",
            "set_len",
            "set_permissions",
            "sync_all",
            "sync_data",
            "try_clone",
        ],
    ),
    ("tokio::fs::OpenOptions", &["open"]),
    ("tokio::fs::ReadDir", &["next_entry"]),
    ("tokio::io::Lines", &["next_line"]),
    ("tokio::io::Split", &["next_segment"]),
    ("tokio::net::TcpListener", &["accept"]),
    (
        "tokio::process::Child",
        &["kill", "wait", "wait_with_output"],
    ),
    ("tokio::process::Command", &["output", "status"]),
    ("tokio::signal::unix::Signal", &["recv"]),
    ("tokio::sync::Barrier", &["wait"]),
    ("tokio::sync::Mutex", &["lock", "lock_owned"]),
    ("tokio::sync::Notify", &["notified"]),
    ("tokio::sync::OnceCell", &["get_or_init", "get_or_try_init"]),
    (
        "tokio::sync::RwLock",
        &["read", "read_owned", "write", "write_owned"],
    ),
    ("tokio::sync::Semaphore", &["acquire", "acquire_many"]),
    ("tokio::sync::broadcast::Receiver", &["recv"]),
    ("tokio::sync::mpsc::Receiver", &["recv", "recv_many"]),
    ("tokio::sync::mpsc::Sender", &["closed", "reserve", "send"]),
    (
        "tokio::sync::mpsc::UnboundedReceiver",
        &["recv", "recv_many"],
    ),
    ("tokio::sync::mpsc::UnboundedSender", &["closed"]),
    ("tokio::sync::watch::Receiver", &["changed", "wait_for"]),
    ("tokio::sync::watch::Sender", &["closed"]),
    ("tokio::task::JoinSet", &["join_next"]),
    ("tokio::task::LocalKey", &["scope"]),
    ("tokio::time::Interval", &["tick"]),
    (
        "tokio_util::sync::CancellationToken",
        &[
            "cancelled",
            "cancelled_owned",
            "run_until_cancelled",
            "run_until_cancelled_owned",
        ],
    ),
    ("tokio_util::task::TaskTracker", &["wait"]),
];

/// Those of `WAITS` that take `self` by value.
const VALUES: [&str; 5] = ["bytes", "commit", "json", "rollback", "text"];

/// Methods of `reqwest`, called with nothing, that take `self` by value.
const TAKEN: [&str; 4] = ["bytes", "json", "send", "text"];

/// Whether `path` is one of these.
fn is_inherent(path: &[String]) -> bool {
    let Some((name, of)) = path.split_last() else {
        return false;
    };
    let of = of.join("::");
    (INHERENT.iter()).any(|(ty, methods)| of == *ty && methods.contains(&name.as_str()))
}

/// Methods of those crates that wait, by name: no method of `std` with the name gives
/// what was stored.
const WAITS: [&str; 121] = [
    "accept",
    "acquire",
    "acquire_many",
    "acquire_many_owned",
    "acquire_owned",
    "all",
    "any",
    "batch_execute",
    "begin",
    "begin_with",
    "bytes",
    "cancel_query",
    "cancelled",
    "cancelled_owned",
    "changed",
    "chunk",
    "close",
    "closed",
    "collect",
    "commit",
    "connect",
    "connect_with",
    "copy_out",
    "count",
    "create",
    "exec_async",
    "execute",
    "fetch_all",
    "fetch_one",
    "fetch_optional",
    "file_type",
    "fill_buf",
    "flush",
    "for_each",
    "get_async_pubsub",
    "get_connection_manager",
    "get_multiplexed_async_connection",
    "get_or_init",
    "get_or_try_init",
    "into_std",
    "invoke_async",
    "iter_async",
    "join_all",
    "join_next",
    "join_next_with_id",
    "json",
    "kill",
    "load_async",
    "lock",
    "lock_owned",
    "metadata",
    "next",
    "next_entry",
    "next_line",
    "next_segment",
    "notified",
    "notified_owned",
    "open",
    "output",
    "peek",
    "peek_from",
    "ping",
    "prepare",
    "psubscribe",
    "punsubscribe",
    "query",
    "query_async",
    "query_one",
    "query_opt",
    "query_raw",
    "read",
    "read_buf",
    "read_exact",
    "read_line",
    "read_owned",
    "read_to_end",
    "read_to_string",
    "read_until",
    "readable",
    "recv",
    "recv_buf",
    "recv_from",
    "recv_many",
    "reserve",
    "reserve_many",
    "reserve_owned",
    "rewind",
    "rollback",
    "run_until_cancelled",
    "run_until_cancelled_owned",
    "scope",
    "seek",
    "send",
    "send_all",
    "send_to",
    "set_len",
    "set_permissions",
    "shutdown",
    "simple_query",
    "status",
    "stream_position",
    "subscribe",
    "sync_all",
    "sync_data",
    "text",
    "tick",
    "try_clone",
    "try_collect",
    "try_for_each",
    "try_next",
    "unsubscribe",
    "wait",
    "wait_for",
    "wait_with_output",
    "writable",
    "write",
    "write_all",
    "write_all_buf",
    "write_buf",
    "write_owned",
    "write_vectored",
];

/// The methods of `redis::AsyncCommands`.
const COMMANDS: [&str; 173] = [
    "append",
    "bit_and",
    "bit_not",
    "bit_or",
    "bit_xor",
    "bitcount",
    "bitcount_range",
    "blmove",
    "blmpop",
    "blpop",
    "brpop",
    "brpoplpush",
    "bzmpop_max",
    "bzmpop_min",
    "bzpopmax",
    "bzpopmin",
    "client_getname",
    "client_id",
    "client_setname",
    "decr",
    "del",
    "exists",
    "expire",
    "expire_at",
    "expire_time",
    "get",
    "get_del",
    "get_ex",
    "getbit",
    "getrange",
    "getset",
    "hdel",
    "hexists",
    "hexpire",
    "hexpire_at",
    "hexpire_time",
    "hget",
    "hgetall",
    "hincr",
    "hkeys",
    "hlen",
    "hpersist",
    "hpexpire",
    "hpexpire_at",
    "hpexpire_time",
    "hpttl",
    "hscan",
    "hscan_match",
    "hset",
    "hset_multiple",
    "hset_nx",
    "httl",
    "hvals",
    "incr",
    "key_type",
    "keys",
    "lindex",
    "linsert_after",
    "linsert_before",
    "llen",
    "lmove",
    "lmpop",
    "lpop",
    "lpos",
    "lpush",
    "lpush_exists",
    "lrange",
    "lrem",
    "lset",
    "ltrim",
    "mget",
    "mset",
    "mset_nx",
    "object_encoding",
    "object_freq",
    "object_idletime",
    "object_refcount",
    "persist",
    "pexpire",
    "pexpire_at",
    "pexpire_time",
    "pfadd",
    "pfcount",
    "pfmerge",
    "pset_ex",
    "pttl",
    "publish",
    "rename",
    "rename_nx",
    "rpop",
    "rpoplpush",
    "rpush",
    "rpush_exists",
    "sadd",
    "scan",
    "scan_match",
    "scan_options",
    "scard",
    "sdiff",
    "sdiffstore",
    "set",
    "set_ex",
    "set_nx",
    "set_options",
    "setbit",
    "setrange",
    "sinter",
    "sinterstore",
    "sismember",
    "smembers",
    "smismember",
    "smove",
    "spop",
    "srandmember",
    "srandmember_multiple",
    "srem",
    "sscan",
    "sscan_match",
    "strlen",
    "sunion",
    "sunionstore",
    "ttl",
    "unlink",
    "zadd",
    "zadd_multiple",
    "zcard",
    "zcount",
    "zincr",
    "zinterstore",
    "zinterstore_max",
    "zinterstore_max_weights",
    "zinterstore_min",
    "zinterstore_min_weights",
    "zinterstore_weights",
    "zlexcount",
    "zmpop_max",
    "zmpop_min",
    "zpopmax",
    "zpopmin",
    "zrandmember",
    "zrandmember_withscores",
    "zrange",
    "zrange_withscores",
    "zrangebylex",
    "zrangebylex_limit",
    "zrangebyscore",
    "zrangebyscore_limit",
    "zrangebyscore_limit_withscores",
    "zrangebyscore_withscores",
    "zrank",
    "zrem",
    "zrembylex",
    "zrembyscore",
    "zremrangebyrank",
    "zrevrange",
    "zrevrange_withscores",
    "zrevrangebylex",
    "zrevrangebylex_limit",
    "zrevrangebyscore",
    "zrevrangebyscore_limit",
    "zrevrangebyscore_limit_withscores",
    "zrevrangebyscore_withscores",
    "zrevrank",
    "zscan",
    "zscan_match",
    "zscore",
    "zscore_multiple",
    "zunionstore",
    "zunionstore_max",
    "zunionstore_max_weights",
    "zunionstore_min",
    "zunionstore_min_weights",
    "zunionstore_weights",
];

/// Whether `name` is `read_u8` or its like of `tokio::io`.
fn is_number(name: &str) -> bool {
    let of = (name.strip_prefix("read_")).or_else(|| name.strip_prefix("write_"));
    of.is_some_and(|of| {
        let of = of.strip_suffix("_le").unwrap_or(of);
        let bits = of.strip_prefix(['u', 'i', 'f']);
        bits.is_some_and(|bits| ["8", "16", "32", "64", "128"].contains(&bits))
    })
}

/// Methods that change a collection, a text or a receiver.
const ALTERS: [&str; 14] = [
    "append",
    "clear",
    "drain",
    "extend",
    "insert",
    "pop",
    "push",
    "push_back",
    "push_str",
    "remove",
    "retain",
    "truncate",
    "try_recv",
    "wait_for",
];
/// Methods of `tokio` and `tokio-util` that wait for the future they are given last.
const RUNS: [&str; 3] = ["run_until_cancelled", "run_until_cancelled_owned", "scope"];

/// Whether the future `call` makes counts or listens from then on.
fn starts_early(call: &Expr) -> bool {
    let name = match call {
        Expr::Call(call) => match &*call.func {
            Expr::Path(path) => (path.path.segments.last()).map(|last| last.ident.to_string()),
            _ => None,
        },
        Expr::MethodCall(call) => Some(call.method.to_string()),
        _ => None,
    };
    name.is_some_and(|name| {
        ["sleep", "timeout", "notified", "signal", "ctrl_c"]
            .iter()
            .any(|early| name.starts_with(early))
    })
}

/// What the body of a closure may give.
#[derive(Default)]
struct Ends<'a>(Vec<&'a Expr>);

impl<'a> Ends<'a> {
    fn block(&mut self, block: &'a syn::Block) {
        if let Some(Stmt::Expr(last, None)) = block.stmts.last() {
            self.add(last);
        }
    }

    fn add(&mut self, body: &'a Expr) {
        match bare(body) {
            Expr::Block(body) => self.block(&body.block),
            Expr::Unsafe(body) => self.block(&body.block),
            Expr::If(body) => {
                self.block(&body.then_branch);
                if let Some((_, other)) = &body.else_branch {
                    self.add(other);
                }
            }
            Expr::Match(body) => body.arms.iter().for_each(|arm| self.add(&arm.body)),
            // A visit finds these.
            Expr::Return(_) => {}
            other => self.0.push(other),
        }
    }
}

impl<'a> Visit<'a> for Ends<'a> {
    fn visit_expr_return(&mut self, given: &'a syn::ExprReturn) {
        if let Some(value) = &given.expr {
            self.add(value);
        }
        visit::visit_expr_return(self, given);
    }
    fn visit_expr_closure(&mut self, _: &'a syn::ExprClosure) {}
    fn visit_expr_async(&mut self, _: &'a syn::ExprAsync) {}
    fn visit_item(&mut self, _: &'a syn::Item) {}
}

/// The names in a closure before its `async` block, and those bound there.
struct Outer {
    block: usize,
    words: BTreeSet<String>,
    bound: BTreeSet<String>,
}

impl<'a> Visit<'a> for Outer {
    fn visit_expr_async(&mut self, block: &'a syn::ExprAsync) {
        if range(block).start != self.block {
            visit::visit_expr_async(self, block);
        }
    }
    fn visit_pat_ident(&mut self, name: &'a syn::PatIdent) {
        self.bound.insert(name.ident.to_string());
        visit::visit_pat_ident(self, name);
    }
    fn visit_expr_path(&mut self, path: &'a syn::ExprPath) {
        self.words
            .extend(path.path.get_ident().map(ToString::to_string));
    }
    fn visit_macro(&mut self, call: &'a syn::Macro) {
        names::words(call.tokens.clone(), &mut self.words);
    }
}

/// Whether `block` may change `name`, which is a `mut`: it does where it is not known to read it.
fn changes(block: &syn::Block, name: &str) -> bool {
    struct Changes<'n>(&'n str, bool);
    impl Changes<'_> {
        fn read(&mut self, value: &Expr) {
            match bare(value) {
                Expr::Path(_) => {}
                Expr::Field(of) => self.read(&of.base),
                Expr::Unary(of) => self.read(&of.expr),
                Expr::Index(of) => {
                    self.read(&of.expr);
                    self.read(&of.index);
                }
                value => self.visit_expr(value),
            }
        }
        fn names(&mut self, tokens: TokenStream) {
            let mut words = BTreeSet::new();
            names::words(tokens, &mut words);
            self.1 |= words.contains(self.0);
        }
        fn matched(&mut self, pattern: &Pat, value: &Expr) {
            let mut words = BTreeSet::new();
            names::words(pattern.to_token_stream(), &mut words);
            if words.contains("ref") {
                self.names(value.to_token_stream());
            }
            self.read(value);
        }
    }
    impl<'a> Visit<'a> for Changes<'_> {
        fn visit_expr(&mut self, expr: &'a Expr) {
            match expr {
                Expr::Path(_) => self.1 |= ident(expr).is_some_and(|name| name == self.0),
                Expr::Assign(set) => {
                    self.names(set.left.to_token_stream());
                    self.read(&set.right);
                }
                Expr::Binary(both) => {
                    if is_assign(&both.op) {
                        self.visit_expr(&both.left);
                    } else {
                        self.read(&both.left);
                    }
                    self.read(&both.right);
                }
                Expr::Reference(of) if of.mutability.is_none() => self.read(&of.expr),
                Expr::Call(call) => {
                    self.visit_expr(&call.func);
                    call.args.iter().for_each(|given| self.read(given));
                }
                Expr::MethodCall(call) => {
                    self.visit_expr(&call.receiver);
                    call.args.iter().for_each(|given| self.read(given));
                }
                Expr::Tuple(all) => all.elems.iter().for_each(|one| self.read(one)),
                Expr::Let(head) => self.matched(&head.pat, &head.expr),
                _ => visit::visit_expr(self, expr),
            }
        }
        fn visit_local(&mut self, local: &'a syn::Local) {
            if let Some(init) = &local.init {
                self.matched(&local.pat, &init.expr);
                if let Some((_, other)) = &init.diverge {
                    self.visit_expr(other);
                }
            }
        }
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            match stmt {
                Stmt::Expr(value, _) => self.read(value),
                _ => visit::visit_stmt(self, stmt),
            }
        }
        fn visit_macro(&mut self, call: &'a syn::Macro) {
            let given = arguments(call);
            let is_read = (call.path.segments.last())
                .is_some_and(|last| READS.iter().any(|name| last.ident == name));
            if is_read && !given.is_empty() {
                for given in &given {
                    self.read(given);
                }
            } else {
                self.names(call.tokens.clone());
            }
        }
    }
    let mut found = Changes(name, false);
    found.visit_block(block);
    found.1
}

/// Macros that only read what they are given.
const READS: [&str; 9] = [
    "assert",
    "assert_eq",
    "assert_ne",
    "eprint",
    "eprintln",
    "format",
    "panic",
    "print",
    "println",
];

fn is_assign(op: &syn::BinOp) -> bool {
    let text = op.to_token_stream().to_string();
    text.ends_with('=') && !["==", "!=", "<=", ">="].contains(&text.as_str())
}

/// Whether `call`, of `called`, calls what it is given and waits for its future at once.
pub fn is_flat(called: &Called, call: &Expr, crates: &Crate) -> bool {
    let standing = |name: &str| crates.standing.contains(name);
    match (called, call) {
        (Called::Outside(path), Expr::Call(_)) => {
            let from = path.first().and_then(|head| crates.package(head));
            let name = path.last().map_or("", String::as_str);
            FLAT.iter().any(|(package, names)| {
                from == Some(package) && standing(package) && names.contains(&name)
            })
        }
        (Called::Own(_), _) => false,
        (_, Expr::MethodCall(call)) => {
            let is_one = |names: &[&str]| names.iter().any(|name| call.method == name);
            standing("axum") && is_one(&FLAT_METHODS)
                || (standing("futures") || standing("futures-util")) && is_one(&FLAT_STREAMS)
                || standing("tokio-stream") && is_one(&["then"])
                || standing("tokio") && is_one(&FLAT_CELLS)
        }
        _ => false,
    }
}

/// A name, or a field of one.
fn is_place(expr: &Expr) -> bool {
    match expr {
        Expr::Path(_) => true,
        Expr::Field(field) => is_place(&field.base),
        Expr::Paren(inner) => is_place(&inner.expr),
        _ => false,
    }
}

/// Part of something else, which a copy would leave as it was: `a[0]`, `*a`, `a().b`.
fn is_part(expr: &Expr) -> bool {
    matches!(
        bare(expr),
        Expr::Index(_)
            | Expr::Field(_)
            | Expr::Unary(syn::ExprUnary {
                op: syn::UnOp::Deref(_),
                ..
            })
    )
}

/// What `value` is a part of.
pub fn root(value: &Expr) -> &Expr {
    match bare(value) {
        Expr::Field(part) => root(&part.base),
        Expr::Index(part) => root(&part.expr),
        Expr::Unary(syn::ExprUnary {
            op: syn::UnOp::Deref(_),
            expr,
            ..
        }) => root(expr),
        value => value,
    }
}

/// Whether `value` is new: borrowed, it is a temporary.
pub fn is_made(value: &Expr) -> bool {
    !matches!(
        value,
        Expr::Path(_) | Expr::Lit(_) | Expr::Reference(_) | Expr::Closure(_) | Expr::Async(_)
    )
}

/// The last name of the path `func`.
fn ident_of(func: &Expr) -> Option<&syn::Ident> {
    match bare(func) {
        Expr::Path(path) => path.path.segments.last().map(|last| &last.ident),
        _ => None,
    }
}

/// Whether `call` runs a future to its end.
fn is_block_on(call: &Expr) -> bool {
    match call {
        Expr::MethodCall(call) => call.method == "block_on",
        Expr::Call(call) => matches!(&*call.func, Expr::Path(path)
            if path.path.segments.last().is_some_and(|last| last.ident == "block_on")),
        _ => false,
    }
}

/// Whether making `value` leaves a temporary, which Rust drops when the statement ends.
fn leaves(value: &Expr) -> bool {
    struct Leaves(bool);
    impl<'ast> Visit<'ast> for Leaves {
        fn visit_expr(&mut self, value: &'ast Expr) {
            self.0 |= match value {
                Expr::MethodCall(call) => is_made(root(&call.receiver)),
                Expr::Reference(value) => is_made(root(&value.expr)),
                Expr::Field(_) | Expr::Index(_) | Expr::Unary(_) => is_made(root(value)),
                Expr::Closure(_) | Expr::Async(_) | Expr::Block(_) => return,
                _ => false,
            };
            visit::visit_expr(self, value);
        }
    }
    let mut found = Leaves(false);
    found.visit_expr(value);
    found.0
}

/// The `Output` of a bound that is `Future<Output = R>`.
fn output(bound: &syn::TypeParamBound) -> Option<(&syn::Path, &Type)> {
    let syn::TypeParamBound::Trait(bound) = bound else {
        return None;
    };
    let last = bound.path.segments.last()?;
    let syn::PathArguments::AngleBracketed(given) = &last.arguments else {
        return None;
    };
    match (last.ident == "Future", given.args.first(), given.args.len()) {
        (true, Some(syn::GenericArgument::AssocType(found)), 1) if found.ident == "Output" => {
            Some((&bound.path, &found.ty))
        }
        _ => None,
    }
}

/// The name in a bound of `AsyncFn(..)`, `AsyncFnMut(..)` or `AsyncFnOnce(..)`.
fn waits(bound: &syn::TypeParamBound) -> Option<&syn::Ident> {
    let syn::TypeParamBound::Trait(bound) = bound else {
        return None;
    };
    let last = bound.path.segments.last()?;
    let is = matches!(last.arguments, syn::PathArguments::Parenthesized(_))
        && ["AsyncFn", "AsyncFnMut", "AsyncFnOnce"]
            .iter()
            .any(|name| last.ident == name);
    is.then_some(&last.ident)
}

impl Generics {
    fn add(&mut self, generics: &syn::Generics) {
        let mut all: Vec<(String, &syn::TypeParamBound)> = Vec::new();
        for param in generics.type_params() {
            // It hides one of the `impl`.
            self.futures.remove(&param.ident.to_string());
            self.makers.remove(&param.ident.to_string());
            self.works.remove(&param.ident.to_string());
            all.extend((param.bounds.iter()).map(|bound| (param.ident.to_string(), bound)));
        }
        for rule in (generics.where_clause.iter()).flat_map(|clause| &clause.predicates) {
            if let syn::WherePredicate::Type(rule) = rule {
                let name = rule.bounded_ty.to_token_stream().to_string();
                all.extend(rule.bounds.iter().map(|bound| (name.clone(), bound)));
            }
        }
        for (name, bound) in &all {
            if output(bound).is_some() {
                self.futures.insert(name.clone());
            }
        }
        for (name, bound) in &all {
            if self.gives(bound) {
                self.makers.insert(name.clone());
            }
            if waits(bound).is_some() {
                self.works.insert(name.clone());
            }
        }
    }

    /// Whether `bound` is `Fn(..) -> F` for a future `F`.
    fn gives(&self, bound: &syn::TypeParamBound) -> bool {
        let syn::TypeParamBound::Trait(bound) = bound else {
            return false;
        };
        let given = bound.path.segments.last().map(|last| &last.arguments);
        let Some(syn::PathArguments::Parenthesized(given)) = given else {
            return false;
        };
        matches!(&given.output, syn::ReturnType::Type(_, ty) if self.is_future(ty))
    }

    /// Whether `ty` is an `AsyncFn(..)`, or a pointer to one.
    fn works(&self, ty: &Type) -> bool {
        match ty {
            Type::Reference(ty) => self.works(&ty.elem),
            Type::Paren(ty) => self.works(&ty.elem),
            Type::ImplTrait(ty) => ty.bounds.iter().any(|bound| waits(bound).is_some()),
            Type::Path(path) => {
                (path.path.get_ident()).is_some_and(|name| self.works.contains(&name.to_string()))
            }
            _ => false,
        }
    }

    /// Whether `ty` is a pointer to, or an `impl` of, such a function.
    fn makes(&self, ty: &Type) -> bool {
        match ty {
            Type::Reference(ty) => self.makes(&ty.elem),
            Type::Paren(ty) => self.makes(&ty.elem),
            Type::ImplTrait(ty) => ty.bounds.iter().any(|bound| self.gives(bound)),
            Type::TraitObject(ty) => ty.bounds.iter().any(|bound| self.gives(bound)),
            Type::Path(path) => {
                if let Some(name) = path.path.get_ident() {
                    return self.makers.contains(&name.to_string());
                }
                let last = path.path.segments.last();
                last.filter(|last| ["Arc", "Rc", "Box"].iter().any(|name| last.ident == name))
                    .and_then(inner)
                    .is_some_and(|ty| self.makes(ty))
            }
            _ => false,
        }
    }

    fn is_future(&self, ty: &Type) -> bool {
        match ty {
            Type::Paren(inner) => self.is_future(&inner.elem),
            Type::ImplTrait(ty) => ty.bounds.iter().any(|bound| output(bound).is_some()),
            Type::TraitObject(ty) => ty.bounds.iter().any(|bound| output(bound).is_some()),
            Type::Path(path) => {
                let Some(last) = path.path.segments.last() else {
                    return false;
                };
                if last.ident == "BoxFuture" || last.ident == "LocalBoxFuture" {
                    return true;
                }
                if last.ident == "Box" || last.ident == "Pin" {
                    return inner(last).is_some_and(|ty| self.is_future(ty));
                }
                path.path
                    .get_ident()
                    .is_some_and(|name| self.futures.contains(&name.to_string()))
            }
            _ => false,
        }
    }
}

/// `T` of `Name<T>`.
fn inner(part: &syn::PathSegment) -> Option<&Type> {
    let syn::PathArguments::AngleBracketed(given) = &part.arguments else {
        return None;
    };
    match (given.args.first(), given.args.len()) {
        (Some(syn::GenericArgument::Type(ty)), 1) => Some(ty),
        _ => None,
    }
}

impl Futures<'_> {
    fn count(&mut self) {
        count(&mut self.out.counts, RULE, 1);
    }

    /// Bring in the trait that waits for a boxed closure, if `inside` finds a need.
    fn module(&mut self, items: &[syn::Item], inside: impl FnOnce(&mut Self)) {
        let outer = std::mem::take(&mut self.boxed);
        inside(self);
        let needed = std::mem::replace(&mut self.boxed, outer);
        let first = (items.iter().find(|item| matches!(item, syn::Item::Use(_)))).or(items.first());
        if let (true, Some(first)) = (needed, first) {
            let start = range(first).start;
            let line = self.text[..start].rfind('\n').map_or(0, |at| at + 1);
            let before = &self.text[line..start];
            // `mod a { fn f() {} }` on one line.
            let indent = if before.trim().is_empty() { before } else { "" };
            self.edits
                .before(start, format!("use tokio::WaitTask;\n{indent}"));
            self.out.needs.insert(("tokio", "WaitTask"));
        }
    }

    fn find(&self, name: &str) -> Option<&Name> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name))
    }

    /// As `bind`, for a name with a type written.
    fn bind_as(&mut self, name: &syn::PatIdent, kind: Kind, ty: &Type) {
        let found = self.here.held(ty);
        self.bind(name, kind, found);
        let inside = self.here.inside(ty);
        let each = self.here.each(ty);
        let bound = self.scopes.last_mut();
        if let Some(bound) = bound.and_then(|scope| scope.get_mut(&name.ident.to_string())) {
            bound.refers = matches!(ty, Type::Reference(_));
            bound.typed = true;
            bound.inside = inside;
            bound.each = each;
            bound.lends = matches!(ty, Type::Reference(ty) if ty.mutability.is_some());
            bound.shared = bound.refers && !bound.lends;
        }
    }

    fn bind(&mut self, name: &syn::PatIdent, kind: Kind, ty: Ty) {
        let fixed =
            (name.mutability.is_none() && name.by_ref.is_none()).then(|| range(&name.ident).start);
        if let Some(scope) = self.scopes.last_mut() {
            let refers = false;
            let name = name.ident.to_string();
            scope.insert(
                name,
                Name {
                    kind,
                    ty,
                    fixed,
                    refers,
                    typed: false,
                    owns: false,
                    stream: None,
                    inside: None,
                    each: None,
                    lends: false,
                    shared: false,
                },
            );
        }
    }

    /// `pattern`, for the value `of`.
    fn pattern_of(&mut self, pattern: &Pat, of: &Expr) {
        let held = match pattern {
            Pat::TupleStruct(all) => match (all.path.segments.last(), all.elems.first()) {
                (Some(last), Some(Pat::Ident(name)))
                    if name.subpat.is_none() && (last.ident == "Some" || last.ident == "Ok") =>
                {
                    let insides = |name: &str| self.find(name)?.inside.clone();
                    let locals = |name: &str| self.find(name).map(|found| found.ty.clone());
                    (self.here.inside_of(of, &insides, &locals)).map(|held| (name, held))
                }
                _ => None,
            },
            _ => None,
        };
        self.pattern(pattern);
        if let Some((name, (ty, refers))) = held {
            self.bind(name, Kind::Other, ty);
            let bound = self.scopes.last_mut();
            if let Some(bound) = bound.and_then(|scope| scope.get_mut(&name.ident.to_string())) {
                bound.refers = refers;
            }
        }
    }

    fn pattern(&mut self, pattern: &Pat) {
        match pattern {
            Pat::Type(typed) => match &*typed.pat {
                Pat::Ident(name) => {
                    let kind = self.of_type(&typed.ty);
                    self.bind_as(name, kind, &typed.ty);
                }
                other => self.pattern(other),
            },
            Pat::Ident(name) => {
                self.bind(name, Kind::Other, Ty::Unknown);
                if let Some((_, inner)) = &name.subpat {
                    self.pattern(inner);
                }
            }
            other => {
                struct All(Vec<syn::PatIdent>);
                impl<'ast> Visit<'ast> for All {
                    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
                        self.0.push(name.clone());
                        visit::visit_pat_ident(self, name);
                    }
                }
                let mut all = All(Vec::new());
                all.visit_pat(other);
                for name in &all.0 {
                    self.bind(name, Kind::Other, Ty::Unknown);
                }
            }
        }
    }

    fn of_type(&self, ty: &Type) -> Kind {
        if self.generics.is_future(ty) {
            return Kind::Future;
        }
        if self.generics.makes(ty) {
            return Kind::Maker;
        }
        if self.generics.works(ty) {
            return Kind::Work;
        }
        match ty {
            Type::Reference(ty) => self.of_type(&ty.elem),
            Type::Path(path) => (path.path.segments.last())
                .map_or(Kind::Other, |last| self.alias(&last.ident.to_string())),
            _ => Kind::Other,
        }
    }

    /// What the crate's alias `name` stands for.
    fn alias(&self, name: &str) -> Kind {
        let words = self.crates.aliases.get(name);
        let has = |word: &str| words.is_some_and(|words| words.contains(word));
        match (
            has("Future") || has("BoxFuture"),
            has("Fn") || has("FnMut") || has("FnOnce"),
        ) {
            (true, true) => Kind::Maker,
            (true, false) => Kind::Future,
            _ => Kind::Other,
        }
    }

    /// The outside crate `path` leads to, and its last name.
    fn outside(&self, path: &syn::Path) -> Option<(&str, String)> {
        let local = path.get_ident().map(ToString::to_string);
        if local.is_some_and(|name| self.find(&name).is_some()) {
            return None;
        }
        let Called::Outside(mut parts) = self.here.called(None, path) else {
            return None;
        };
        let package = self.crates.crates.get(parts.first()?)?;
        Some((package, parts.pop()?))
    }

    fn called(&self, call: &Expr) -> Called {
        self.here
            .call(call, &|name| self.find(name).map(|found| found.ty.clone()))
    }

    fn type_of(&self, expr: &Expr) -> Ty {
        let locals = |name: &str| self.find(name).map(|found| found.ty.clone());
        self.here.type_of(expr, &locals)
    }

    fn is_there(&self, path: &[String]) -> bool {
        (path.first()).is_some_and(|head| self.crates.there.contains(head))
    }

    /// Whether only its name tells that `call`, which runs, is done when it returns, where it may
    /// be of a shiba package that was there before: it gets a wait, which the check decides on.
    fn is_unsure(&self, call: &Expr) -> bool {
        let is_open = match self.called(call) {
            Called::Unknown => true,
            // A guard or an extractor has the methods of its value too.
            Called::Outside(path) => {
                matches!(call, Expr::MethodCall(_)) && !self.is_there(&path) && !is_inherent(&path)
            }
            Called::Own(_) => false,
        };
        !self.crates.there.is_empty() && is_open && !self.is_work(call) && !self.asks_stream(call)
    }

    /// What to do with an `.await` after `call`.
    fn way(&self, call: &Expr) -> Way {
        if self.gives(call) {
            return Way::Gives;
        }
        if self.is_work(call) || self.asks_stream(call) {
            return Way::Runs;
        }
        let own = &self.crates.asyncs;
        let runs = match (self.called(call), call) {
            (Called::Own(_), _) => false,
            // The check knows what such a function gives.
            (Called::Outside(path), _) if self.is_there(&path) => false,
            (Called::Outside(path), _) => {
                let name = path.last().map_or("", String::as_str);
                let from = path.first().and_then(|head| self.crates.package(head));
                // It gives a server.
                let gives = from == Some("axum") && name == "serve";
                name == "pending" && path.iter().any(|part| part == "future")
                    || from == Some("axum-test") && (name == "close" || TESTS.contains(&name))
                    || from.is_some_and(|from| WAITING.contains(&from))
                        && !gives
                        && !SPAWNS.contains(&name)
                        && (from == Some("moka") || !TAKES.contains(&name))
                        // A guard has the methods of its value, and a trait adds some.
                        && !(is_method_of(&path, call)
                            && (self.here.calls.is_loose(name)
                                || own.own_gives(name) && (own.in_trait(name) || !is_inherent(&path))))
            }
            // `T::load()` of a trait of the project.
            (Called::Unknown, Expr::Call(made)) => match bare(&made.func) {
                Expr::Path(path) => {
                    let mut parts = path
                        .path
                        .segments
                        .iter()
                        .rev()
                        .map(|part| part.ident.to_string());
                    let name = parts.next().unwrap_or_default();
                    let of_type = path.qself.is_some()
                        || parts
                            .next()
                            .is_some_and(|of| of.starts_with(char::is_uppercase));
                    let known = own.waits(&name, made.args.len(), false) || self.serves(&name);
                    of_type && known && !self.may_give(&name)
                }
                _ => false,
            },
            (Called::Unknown, Expr::MethodCall(call)) => {
                let name = call.method.to_string();
                let uncaches = self.uncaches(call);
                !SPAWNS.contains(&name.as_str())
                    && (uncaches || !TAKES.contains(&name.as_str()))
                    && !self.may_give(&name)
                    && !self.is_request(call)
                    && (uncaches
                        || own.waits(&name, call.args.len(), true)
                        || WAITS.contains(&name.as_str())
                        || is_number(&name)
                        || self.commands(&name)
                        || self.serves(&name))
            }
            _ => false,
        };
        if runs {
            Way::Runs
        } else {
            Way::Task
        }
    }

    /// Whether `call` is of a method of `StreamExt` that waits, on what is surely a stream.
    fn asks_stream(&self, call: &Expr) -> bool {
        matches!(call, Expr::MethodCall(call)
            if STREAM_WAITS.iter().any(|name| call.method == name)
                && self.is_stream(&call.receiver))
    }

    /// Whether `made` is a stream by its type, or made by a function of `futures` or
    /// `tokio-stream`, or one of that.
    fn is_stream(&self, made: &Expr) -> bool {
        self.stream(made).is_some()
    }

    /// The type of the stream `made`, by the name its crate has here.
    fn stream(&self, made: &Expr) -> Option<Ty> {
        let mut root = bare(made);
        loop {
            if let Ty::Outside(path) = self.type_of(root) {
                let from = path.first().and_then(|head| self.crates.package(head));
                let is = path.last().is_some_and(|last| last == "Stream");
                if is && from.is_some_and(|from| STREAMS.contains(&from)) {
                    return Some(Ty::Outside(path));
                }
            }
            let Expr::MethodCall(call) = root else {
                break;
            };
            root = bare(&call.receiver);
        }
        if let Expr::Call(call) = root {
            if call.func.to_token_stream().to_string() == "Box :: pin" {
                return self.stream(call.args.first()?);
            }
            if let Some(local) = ident(&call.func).and_then(|name| self.find(&name)) {
                return local.stream.clone();
            }
        }
        let Called::Outside(mut path) = self.called(root) else {
            return None;
        };
        let is = match self.crates.package(path.first()?)? {
            "futures" | "futures-util" => path.iter().any(|part| part == "stream"),
            "tokio-stream" => true,
            _ => false,
        };
        path.truncate(1);
        path.push("Stream".to_string());
        is.then_some(Ty::Outside(path))
    }

    /// Whether `call` gives a request of `axum-test`, which has yet to be waited for: what waits
    /// for a body takes no arguments.
    fn is_request(&self, call: &syn::ExprMethodCall) -> bool {
        let is = |names: &[&str]| names.iter().any(|name| call.method == name);
        self.crates.standing.contains("axum-test")
            && (is(&["bytes", "json", "text"]) && !call.args.is_empty() || is(&REQUESTS))
    }

    /// Whether a method `name` that is not the project's is one of `axum`, `tower`, `mockito` or
    /// `axum-test` that waits.
    fn serves(&self, name: &str) -> bool {
        let standing = &self.crates.standing;
        SERVES.contains(&name) && (standing.contains("axum") || standing.contains("tower"))
            || MOCKS.contains(&name) && standing.contains("mockito")
            || TESTS.contains(&name) && standing.contains("axum-test")
    }

    /// Whether `name` is a command of `redis`, and the project uses the trait that has them.
    fn commands(&self, name: &str) -> bool {
        COMMANDS.contains(&name)
            && self.crates.standing.contains("redis")
            && self.crates.imported.contains_key("AsyncCommands")
    }

    /// The closures of `call` do the work of their futures when called, where those are blocks
    /// or calls that wait.
    fn flatten(&mut self, call: &Expr) {
        let (Expr::Call(syn::ExprCall { args, .. })
        | Expr::MethodCall(syn::ExprMethodCall { args, .. })) = call
        else {
            return;
        };
        let name = match call {
            Expr::Call(call) => ident_of(&call.func),
            Expr::MethodCall(call) => Some(&call.method),
            _ => None,
        }
        .map(ToString::to_string);
        let keeps = (name.as_deref()).is_some_and(|name| KEEPS.contains(&name));
        let is_method = |names: &[&str]| matches!(call, Expr::MethodCall(call) if names.iter().any(|name| call.method == name));
        // Those of an iterator have the names too.
        let is_flat = match call {
            Expr::MethodCall(made) if !self.is_stream(&made.receiver) => {
                // Nor is the cell of `std` waited for.
                let of_async = is_method(&["fold", "for_each", "try_for_each"]);
                (of_async || is_method(&FLAT_CELLS)) && self.settled.contains(&key(call))
                    || is_method(&["then"])
            }
            _ => true,
        };
        let there = is_flat && !self.crates.there.is_empty();
        // Not of an iterator, a `bool` or a type of the project: only the check knows of others.
        let is_certain = match call {
            Expr::MethodCall(made) if is_method(&FLAT_CELLS) => {
                matches!(self.type_of(&made.receiver), Ty::Outside(path)
                    if path.last().is_some_and(|last| last == "OnceCell"))
                    && self.settled.contains(&key(call))
            }
            Expr::MethodCall(made) => self.is_stream(&made.receiver),
            _ => name.as_deref().is_some_and(is_run),
        };
        for (at, given) in args.iter().enumerate() {
            let is_last = at + 1 == args.len();
            // `s.then(far::go)`
            if let (true, Expr::Path(path), Expr::MethodCall(made)) = (there, bare(given), call) {
                let of = match path.path.get_ident() {
                    Some(name) if self.find(&name.to_string()).is_some() => Called::Unknown,
                    _ => self.here.called(path.qself.as_ref(), &path.path),
                };
                let is_far = matches!(of, Called::Outside(path) if self.is_there(&path));
                let names = match made.method.to_string().as_str() {
                    "fold" => "all, one",
                    "get_or_init" | "get_or_try_init" => "",
                    _ => "one",
                };
                if is_far && (made.method != "then" || self.is_stream(&made.receiver)) {
                    self.boxed = true;
                    self.edits.before(range(given).start, format!("|{names}| "));
                    let end = range(given).end;
                    self.edits.after(end, format!("({names}).wait_task()"));
                }
            }
            if is_last && is_certain {
                self.calls_made(given, name.as_deref());
            }
            if let Expr::Closure(closure) = bare(given) {
                let body = tail(&closure.body);
                let mut ends = Ends::default();
                ends.add(&closure.body);
                ends.visit_expr(&closure.body);
                // `|x| make(x)`. A type that is written would be wrong then.
                let is_free = matches!(closure.output, syn::ReturnType::Default);
                for end in &ends.0 {
                    self.out.names_future |=
                        is_certain && matches!(end, Expr::Path(_) | Expr::Field(_));
                    if is_certain && is_free && self.gives(end) {
                        self.settled.insert(key(end));
                        self.edits.after(range(end).end, "()");
                    }
                }
                // `is_paid.then(|| ..)` is of `std`.
                if there && !(closure.inputs.is_empty() && is_method(&["then"])) {
                    for end in ends.0 {
                        let waits = match end {
                            Expr::Call(_) | Expr::MethodCall(_) => match self.way(end) {
                                Way::Runs => self.is_unsure(end),
                                Way::Gives => false,
                                Way::Task => true,
                            },
                            Expr::Path(_) | Expr::Field(_) => self.kind(end) == Kind::Other,
                            _ => false,
                        };
                        if waits {
                            self.boxed = true;
                            self.edits.after(range(end).end, ".wait_task()");
                        }
                    }
                }
                if keeps && self.awaits(body) {
                    let line = body.span().start().line;
                    self.out.differ.push((line, LOST.to_string()));
                }
                self.flat.insert(key(body));
                let is_stream = |name: &str| is_run(name) && !FLAT_CELLS.contains(&name);
                if !name.as_deref().is_some_and(is_stream) {
                    self.once.insert(key(body));
                }
            }
        }
    }

    /// `s.then(k)`, where `k` gives a future, as `s.then(move |one| k(one)())`.
    fn calls_made(&mut self, given: &Expr, name: Option<&str>) {
        let mut made = bare(given);
        while let Expr::Reference(of) = made {
            made = bare(&of.expr);
        }
        let names = match name {
            Some("fold") => "all, one",
            Some("get_or_init" | "get_or_try_init") => "",
            _ => "one",
        };
        let Ok(call) = syn::parse_str::<Expr>(&format!("made({names})")) else {
            return;
        };
        let Expr::Call(mut call) = call else {
            return;
        };
        *call.func = made.clone();
        if !matches!(made, Expr::Path(_) | Expr::Field(_)) || !self.gives(&Expr::Call(call)) {
            return;
        }
        let is_local = ident(made).is_some_and(|name| self.find(&name).is_some());
        let (open, close) = match made {
            Expr::Field(_) => ("(", ")"),
            _ => ("", ""),
        };
        // What is lent stays where it is, with what it counts.
        let is_lent = matches!(bare(given), Expr::Reference(_));
        let word = if is_local && !is_lent { "move " } else { "" };
        let place = range(given).start..range(made).start;
        self.edits.replace(place, format!("{word}|{names}| {open}"));
        self.edits
            .after(range(made).end, format!("{close}({names})()"));
        self.count();
    }

    /// `closure`, whose flat `block` is an `async move`: what is before the block changes and reads
    /// what is outside, which a `move` would copy unless it is a `&`, and each call gives the block
    /// what it takes, by a closure of its own if that matters.
    fn capture(&mut self, closure: &syn::ExprClosure, block: &syn::ExprAsync) {
        let mut before = Outer {
            block: range(block).start,
            words: BTreeSet::new(),
            bound: BTreeSet::new(),
        };
        for given in &closure.inputs {
            before.visit_pat(given);
        }
        let given = std::mem::take(&mut before.words);
        let params = before.bound.clone();
        if let Expr::Block(body) = bare(&closure.body) {
            for stmt in &body.block.stmts {
                if let Stmt::Local(local) = stmt {
                    before.visit_pat(&local.pat);
                }
            }
        }
        // Not what only a closure or a block before it binds.
        let bound = before.bound.clone();
        before.visit_expr(&closure.body);
        // A `&` is the same one in the closure.
        let is_out = |name: &String| match self.find(name) {
            _ if name == "self" => self.own != Some(Own::Shared),
            Some(found) => !(params.contains(name) || found.shared && found.fixed.is_some()),
            None => false,
        };
        let reads = !given.is_empty() || before.words.iter().any(is_out);
        if closure.capture.is_none() && !reads {
            self.edits.before(range(closure).start, "move ");
        }
        let mut words = BTreeSet::new();
        names::words(block.block.to_token_stream(), &mut words);
        // Where the closure is called once, the block may own the value, and drops it.
        let owns =
            closure.capture.is_none() && reads && self.once.contains(&key(tail(&closure.body)));
        let is_own = |word: &String| {
            let is_mut = match self.find(word) {
                _ if word == "self" && self.own == Some(Own::Value) => true,
                Some(_) if bound.contains(word) => return false,
                Some(name) => name.fixed.is_none(),
                None => return false,
            };
            owns || is_mut && changes(&block.block, word)
        };
        if words.iter().any(is_own) {
            self.copies.insert(range(block).start);
        }
    }

    /// `s.buffered(n)` that is not used up where it is made: a wait for its next may be cut.
    fn rounds(&mut self, expr: &Expr) {
        let Expr::MethodCall(call) = expr else {
            return;
        };
        if USED_UP.iter().any(|name| call.method == name) {
            let mut inner = bare(&call.receiver);
            while let Expr::MethodCall(call) = inner {
                self.used_up.insert(key(inner));
                inner = bare(&call.receiver);
            }
        }
        let stands = ["futures", "futures-util", "tokio-stream"]
            .iter()
            .any(|name| self.crates.standing.contains(*name));
        let rounds = call.method == "buffered" || call.method == "buffer_unordered";
        if stands && rounds && !self.used_up.contains(&key(expr)) {
            let line = call.method.span().start().line;
            self.out.differ.push((line, ROUND.to_string()));
        }
    }

    /// Whether the future `body` makes waits, as far as is seen.
    fn awaits(&self, body: &Expr) -> bool {
        struct Waits(bool);
        impl<'ast> Visit<'ast> for Waits {
            fn visit_expr_await(&mut self, _: &'ast syn::ExprAwait) {
                self.0 = true;
            }
        }
        let mut found = Waits(false);
        found.visit_expr(body);
        found.0 || self.is_work(body)
    }

    /// Say where a call may be an `async` one whose task is then waited for too. `early`: it
    /// is kept for later, or for another task.
    fn twice(&mut self, call: &Expr, early: bool) {
        if matches!(self.called(call), Called::Own(function) if function.waits == Some(false)) {
            return;
        }
        let name = match call {
            Expr::Call(call) => match bare(&call.func) {
                Expr::Path(path) => path.path.segments.last().map(|last| &last.ident),
                _ => None,
            },
            Expr::MethodCall(call) => Some(&call.method),
            _ => None,
        };
        if let Some(name) = name.filter(|name| self.crates.asyncs.gives_more(&name.to_string())) {
            let line = name.span().start().line;
            if early {
                self.out.differ.push((line, MAYBE.to_string()));
            }
            self.out.differ.push((line, TWICE.to_string()));
        }
    }

    /// Whether `given` names a value whose drop does something: `Unit`, a constant.
    fn makes_guard(&self, given: &Expr) -> bool {
        struct Guards<'a>(&'a Crate, bool);
        impl<'ast> Visit<'ast> for Guards<'_> {
            fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
                self.1 |= self.0.asyncs.drops(&path.path);
            }
        }
        let mut found = Guards(self.crates, false);
        found.visit_expr(given);
        found.1
    }

    /// Whether `call` starts a task.
    fn starts(&self, call: &Expr) -> bool {
        match (self.called(call), call) {
            (Called::Own(_), _) => false,
            (Called::Outside(path), _) => {
                path.first().is_some_and(|first| first != "std")
                    && path
                        .last()
                        .is_some_and(|last| SPAWNS.contains(&last.as_str()))
            }
            (Called::Unknown, Expr::MethodCall(call)) => {
                SPAWNS.iter().any(|name| call.method == name)
            }
            _ => false,
        }
    }

    /// Whether `call` is one of the project's `async fn`s, or a closure that waits.
    fn is_work(&self, call: &Expr) -> bool {
        if let Expr::Call(call) = call {
            let local = ident(&call.func).and_then(|name| self.find(&name));
            if let Some(local) = local {
                return local.kind == Kind::Work;
            }
        }
        self.is_async(call)
    }

    fn is_async(&self, call: &Expr) -> bool {
        matches!(self.called(call), Called::Own(function) if function.waits == Some(true))
    }

    /// Whether every function the call may mean returns a type that names `word`.
    fn returns(&self, call: &Expr, words: &[&str]) -> bool {
        let name = match call {
            Expr::Call(call) => match &*call.func {
                Expr::Path(path) => match path.path.segments.last() {
                    Some(last) if self.find(&last.ident.to_string()).is_none() => {
                        last.ident.to_string()
                    }
                    _ => return false,
                },
                _ => return false,
            },
            Expr::MethodCall(call) => call.method.to_string(),
            _ => return false,
        };
        words.iter().any(|word| self.crates.all_return(&name, word))
            && !self.crates.asyncs.any(&name)
    }

    /// Whether `call` gives a closure without a change of its own.
    fn gives(&self, call: &Expr) -> bool {
        if let Expr::Call(call) = call {
            match bare(&call.func) {
                Expr::Path(path) => {
                    if path.path.to_token_stream().to_string() == "Box :: pin" {
                        return (call.args.first())
                            .is_some_and(|made| self.kind(made) == Kind::Future);
                    }
                    let name = path.path.get_ident().map(ToString::to_string);
                    let known = name.and_then(|name| self.find(&name));
                    if let Some(known) = known {
                        return known.kind == Kind::Maker;
                    }
                }
                // `(h.handle)(call)`
                Expr::Field(field) => {
                    if let syn::Member::Named(name) = &field.member {
                        let name = format!(".{name}");
                        let makers = self.generics.makers.iter().map(String::as_str);
                        let aliases = self.crates.aliases.keys().map(String::as_str);
                        let aliases = aliases.filter(|name| self.alias(name) != Kind::Other);
                        return (["Future", "BoxFuture"].into_iter())
                            .chain(makers)
                            .chain(aliases)
                            .any(|word| self.crates.all_have(&name, word));
                    }
                }
                _ => {}
            }
        }
        match self.called(call) {
            Called::Own(function) => {
                function.waits == Some(false)
                    && (function.output.as_ref()).is_some_and(|ty| self.of_type(ty) == Kind::Future)
            }
            Called::Outside(_) => false,
            Called::Unknown => self.returns(call, &["Future", "BoxFuture"]),
        }
    }

    /// Whether each declaration with the name of `expr` is a cache.
    fn cache(&self, expr: &Expr) -> bool {
        let name = match bare(expr) {
            Expr::Path(path) => path.path.get_ident().map(ToString::to_string),
            Expr::Field(field) => match &field.member {
                syn::Member::Named(name) => Some(format!(".{name}")),
                syn::Member::Unnamed(_) => None,
            },
            _ => None,
        };
        let Some(types) = name.and_then(|name| self.crates.typed.get(&name)) else {
            return false;
        };
        let cache = |words: &BTreeSet<String>| words.contains("Cache");
        !types.is_empty()
            && types.iter().all(|words| {
                cache(words)
                    || (words.iter()).any(|word| self.crates.aliases.get(word).is_some_and(cache))
            })
    }

    /// Whether `call` is of a `moka` cache, whose methods wait. For `remove` the key tells too:
    /// a list has an index there, and what a map gives is an `Option`, which no one awaits.
    fn uncaches(&self, call: &syn::ExprMethodCall) -> bool {
        self.cache(&call.receiver)
            || call.method == "remove"
                && (call.args.first().is_some_and(|key| match key {
                    Expr::Reference(_) => true,
                    Expr::Lit(key) => matches!(key.lit, syn::Lit::Str(_)),
                    _ => false,
                }))
    }

    /// Whether some function `name` of the project that is not `async` may give what is
    /// awaited.
    fn may_give(&self, name: &str) -> bool {
        self.here.calls.is_loose(name) || self.crates.asyncs.may_give(name)
    }

    /// Whether the body of a closure is only a call of another value's `async` method.
    fn is_late(&self, body: &Expr) -> bool {
        matches!(bare(body), Expr::MethodCall(call)
            if !is_self(&call.receiver)
                && self.is_async(bare(body))
                && is_pure(&call.receiver)
                && call.args.iter().all(is_pure))
    }

    /// Whether `body` is a call from outside that waits as it is: `|| sleep(second)`.
    fn is_wait(&self, body: &Expr) -> bool {
        let Expr::Call(call) = bare(body) else {
            return false;
        };
        (call.args.iter()).all(|given| is_pure(given) || is_duration(given))
            && matches!(self.called(bare(body)), Called::Outside(path)
                if !path.iter().any(|part| VALUE_TYPES.contains(&part.as_str())))
            && self.way(bare(body)) == Way::Runs
    }

    /// `std::future::pending()`
    fn is_pending(&self, call: &Expr) -> bool {
        matches!(call, Expr::Call(_))
            && matches!(self.called(call), Called::Outside(path)
                if path.last().is_some_and(|last| last == "pending")
                    && path.iter().any(|part| part == "future"))
    }

    fn kind(&self, expr: &Expr) -> Kind {
        match tail(expr) {
            Expr::Async(_) => Kind::Future,
            Expr::Closure(made) if made.asyncness.is_some() || self.is_late(&made.body) => {
                Kind::Work
            }
            Expr::Closure(made) if self.kind(&made.body) == Kind::Future => Kind::Maker,
            Expr::Path(path) => (path.path.get_ident())
                .and_then(|name| self.find(&name.to_string()))
                .map_or(Kind::Other, |name| name.kind),
            call @ (Expr::Call(_) | Expr::MethodCall(_)) => {
                if self.gives(call) || self.is_work(call) {
                    return Kind::Future;
                }
                if let Expr::MethodCall(map) = call {
                    if let Some(Expr::Closure(each)) = map.args.first() {
                        if method(map, "map") && self.starts(tail(&each.body)) {
                            return Kind::Tasks;
                        }
                    }
                }
                Kind::Other
            }
            _ => Kind::Other,
        }
    }

    /// Whether `expr` is `&mut` of a future that is a closure now, and say so if it is.
    /// There is no `resume`, so it does not compile.
    fn resumes(&mut self, expr: &Expr) -> bool {
        let Expr::Reference(given) = bare(expr) else {
            return false;
        };
        let mut inner = bare(&given.expr);
        while let Expr::Unary(syn::ExprUnary {
            op: syn::UnOp::Deref(_),
            expr,
            ..
        }) = inner
        {
            inner = bare(expr);
        }
        let future = given.mutability.is_some()
            && !matches!(inner, Expr::Field(_))
            && self.kind(inner) == Kind::Future;
        if future {
            let line = expr.span().start().line;
            self.out.differ.push((line, RESUMED.to_string()));
        }
        future
    }

    /// Do `inside` with `awaited` set to `on`.
    fn awaiting(&mut self, on: bool, inside: impl FnOnce(&mut Self)) {
        let outer = std::mem::replace(&mut self.awaited, on);
        inside(self);
        self.awaited = outer;
    }

    /// Make a closure of `expr`, which is where a future is wanted.
    fn future(&mut self, expr: &Expr, place: Place) {
        let wait = |futures: &mut Self| {
            let whole = range(expr);
            let start = if place == Place::Away {
                "move || "
            } else {
                "|| "
            };
            futures.edits.before(whole.start, start);
            futures.count();
            let borrows = matches!(expr, Expr::Reference(_));
            if borrows {
                futures.edits.before(whole.start, "(");
            }
            futures.visit_expr(expr);
            if borrows {
                futures.edits.after(whole.end, ")");
            }
            futures.boxed |= matches!(bare(expr), Expr::Path(_) | Expr::Field(_));
            futures.edits.after(whole.end, ".wait_task()");
        };
        match bare(expr) {
            Expr::Path(_) if self.kind(expr) == Kind::Other && place == Place::Here => wait(self),
            Expr::Field(_) | Expr::Reference(_) if place == Place::Here => wait(self),
            call @ (Expr::Call(_) | Expr::MethodCall(_)) => match self.way(call) {
                Way::Gives => self.visit_expr(expr),
                Way::Runs if place == Place::Away && self.listens(call) => self.listen(call),
                Way::Runs => self.call(call, place),
                Way::Task => {
                    self.twice(call, true);
                    // The call is made here; only the wait is for later.
                    self.boxed = true;
                    self.visit_expr(expr);
                    let whole = range(expr);
                    self.edits.before(whole.start, "{ let a0 = ");
                    self.edits.after(whole.end, "; move || a0.wait_task() }");
                    self.count();
                }
            },
            _ => self.visit_expr(expr),
        }
    }

    /// Whether `call` changes what it is called on, which has a name or is a part.
    fn changes(&self, call: &Expr) -> bool {
        let Expr::MethodCall(call) = call else {
            return false;
        };
        (is_place(&call.receiver) || is_part(&call.receiver))
            && (runs_command(&self.called(&Expr::MethodCall(call.clone())))
                || self.may_change(&call.method.to_string()))
    }

    /// Whether `block` changes a variable from outside, so that its closure is called as `mut`.
    fn alters(&self, block: &syn::ExprAsync) -> bool {
        struct Alters<'a, 'b> {
            futures: &'a Futures<'b>,
            own: BTreeSet<String>,
            found: bool,
        }
        impl Alters<'_, '_> {
            fn touch(&mut self, value: &Expr) {
                let mut value = bare(value);
                loop {
                    value = match value {
                        Expr::Field(of) => bare(&of.base),
                        Expr::Index(of) => bare(&of.expr),
                        _ => break,
                    };
                }
                let outer = ident(value).filter(|name| !self.own.contains(name));
                self.found |= outer.is_some_and(|name| self.futures.find(&name).is_some());
            }
        }
        impl<'ast> Visit<'ast> for Alters<'_, '_> {
            fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
                self.own.insert(name.ident.to_string());
            }
            fn visit_expr_assign(&mut self, set: &'ast syn::ExprAssign) {
                self.touch(&set.left);
                visit::visit_expr_assign(self, set);
            }
            fn visit_expr_binary(&mut self, set: &'ast syn::ExprBinary) {
                if set.op.to_token_stream().to_string().ends_with('=')
                    && !matches!(
                        set.op,
                        syn::BinOp::Eq(_)
                            | syn::BinOp::Ne(_)
                            | syn::BinOp::Le(_)
                            | syn::BinOp::Ge(_)
                    )
                {
                    self.touch(&set.left);
                }
                visit::visit_expr_binary(self, set);
            }
            fn visit_expr_reference(&mut self, given: &'ast syn::ExprReference) {
                if given.mutability.is_some() {
                    self.touch(&given.expr);
                }
                visit::visit_expr_reference(self, given);
            }
            fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
                if ALTERS.iter().any(|name| call.method == name)
                    || self.futures.changes(&Expr::MethodCall(call.clone()))
                {
                    self.touch(&call.receiver);
                }
                visit::visit_expr_method_call(self, call);
            }
            fn visit_macro(&mut self, call: &'ast syn::Macro) {
                for argument in &arguments(call) {
                    self.visit_expr(argument);
                }
            }
        }
        let mut found = Alters {
            futures: self,
            own: BTreeSet::new(),
            found: false,
        };
        found.visit_block(&block.block);
        found.found
    }

    /// Whether a method `name` may change what it is called on.
    fn may_change(&self, name: &str) -> bool {
        self.crates.asyncs.mutable(name)
            || ["recv", "recv_many", "next", "changed", "tick"].contains(&name)
    }

    /// What to call for tokio's `sleep` and `timeout`, whose time runs from when they are made.
    fn clock(&self, call: &Expr) -> Option<&'static str> {
        let Expr::Call(call) = call else {
            return None;
        };
        let Expr::Path(path) = bare(&call.func) else {
            return None;
        };
        match self.outside(&path.path)? {
            ("tokio", name) if name == "sleep" => Some("tokio::time::sleep_until"),
            ("tokio", name) if name == "timeout" => Some("tokio::time::timeout_at"),
            _ => None,
        }
    }

    /// Whether `call` is given a `&mut` by name.
    fn lent_to(&self, call: &Expr) -> bool {
        match call {
            Expr::Call(call) => call.args.iter().any(|given| self.lends(given)),
            Expr::MethodCall(call) => call.args.iter().any(|given| self.lends(given)),
            _ => false,
        }
    }

    /// Whether `given` is the name of a `&mut`.
    fn lends(&self, given: &Expr) -> bool {
        matches!(given, Expr::Path(_))
            && ident(given).is_some_and(|name| self.find(&name).is_some_and(|name| name.lends))
    }

    /// `f(a, b())` as `move || f(a, b)`, with what it is given made first.
    fn call(&mut self, call: &Expr, place: Place) {
        self.settled.insert(key(call));
        let (receiver, given) = match call {
            Expr::Call(call) => (None, &call.args),
            Expr::MethodCall(call) => (Some(&*call.receiver), &call.args),
            _ => return,
        };
        self.count();
        let receiver = receiver.filter(|value| !self.is_static(bare(value)));
        let all: Vec<&Expr> = receiver.into_iter().chain(given).collect();
        let whole = range(call);
        let free = match place {
            Place::Here => all.iter().all(|given| is_pure(given)),
            Place::Away => all
                .iter()
                .all(|given| is_plain(given) && !self.lends(given)),
        };
        let unsure = self.is_unsure(call);
        self.boxed |= unsure;
        let joined = std::mem::take(&mut self.joined);
        let mapped = std::mem::take(&mut self.mapped);
        let clock = (place == Place::Away || joined)
            .then(|| self.clock(call))
            .flatten();
        let drains = self.joins_all(call);
        let detached = self.detached.contains(&key(call));
        if detached {
            self.detached
                .extend(given.iter().map(|given| key(bare(given))));
        }
        let called = self.called(call);
        let own = match (call, &called) {
            (Expr::MethodCall(_), Called::Own(function)) => function.own,
            _ => None,
        };
        let mutable = own.map_or_else(
            || {
                matches!(call, Expr::MethodCall(call)
                if runs_command(&called) || self.may_change(&call.method.to_string()))
            },
            |own| own == Own::Changed,
        );
        // It takes what it is called on, by value.
        let takes = own == Some(Own::Value)
            || own.is_none()
                && matches!(call, Expr::MethodCall(call) if self.takes(&call.method.to_string(), &called)
                    || self.is_query(root(&call.receiver))
                    || self.is_taken(call));
        // A `move` closure would change a copy of what is `Copy`, and drop the rest early.
        let lent = place == Place::Away
            && !detached
            && !takes
            && receiver.map(bare).is_some_and(|value| {
                matches!(value, Expr::Path(_))
                    && !(mapped && self.is_innermost(value))
                    && (mutable || self.holds(value))
            });
        // What a call gives lives on to the end of the statement.
        let passing = self.awaited
            && !detached
            && !takes
            && receiver.is_some_and(|value| is_made(root(value)));
        let on = !drains
            && self.awaited
            && (passing || given.iter().any(leaves) || receiver.is_some_and(leaves));
        if free
            && !lent
            && clock.is_none()
            && !drains
            && !all.iter().any(|given| self.makes_guard(given))
        {
            let start = match place {
                Place::Here => "|| ",
                Place::Away => "move || ",
            };
            self.edits.before(whole.start, start);
            self.visit_expr(call);
            if unsure {
                self.edits.after(whole.end, ".wait_task()");
            }
            return;
        }
        // What is called, without its arguments.
        let callee = match call {
            Expr::Call(call) => clock.unwrap_or(&self.text[range(&*call.func)]).to_string(),
            Expr::MethodCall(call) => {
                let open = range(&call.paren_token.span.open()).start;
                if receiver.is_none() {
                    self.text[range(&*call.receiver).start..open].to_string()
                } else {
                    let name = &self.text[range(&call.method).start..open];
                    format!("a0.{name}")
                }
            }
            _ => return,
        };
        let names: Vec<String> = (0..all.len()).map(|at| format!("a{at}")).collect();
        let wait = if unsure { ".wait_task()" } else { "" };
        let borrowed = receiver.map(bare).is_some_and(|value| {
            // It is moved or copied when the call is made.
            if takes {
                return false;
            }
            if passing {
                return true;
            }
            if !is_place(value) && is_part(value) {
                let local = |all: &syn::ExprIndex| {
                    ident(&all.expr).is_some_and(|name| self.find(&name).is_some())
                };
                return mutable || matches!(value, Expr::Index(all) if !(detached && local(all)));
            }
            if is_self(value) {
                let shared = self.own == Some(Own::Value) && own == Some(Own::Shared);
                return lent || place == Place::Here && (mutable || shared);
            }
            is_place(value)
                && (place == Place::Here
                    || lent
                    || matches!(value, Expr::Field(_))
                    || mapped && !self.is_innermost(value))
        });
        let mut bound = names.clone();
        if mutable
            && !borrowed
            && receiver.is_some_and(|value| ident(value).as_deref() != Some("self"))
        {
            bound[0] = "mut a0".to_string();
        }
        let (open, close) = if all.len() > 1 { ("(", ")") } else { ("", "") };
        let bound = format!("{open}{}{close}", bound.join(", "));
        let mut start = if on {
            format!("tokio::on({open}")
        } else {
            format!("{{ let {bound} = {open}")
        };
        if passing && own.is_none() && receiver.is_some_and(|value| !is_part(value)) {
            start.push_str("&mut ");
        } else if borrowed {
            start.push_str(self.borrow(call, mutable, own.is_some()));
        }
        let first = range(all[0]);
        self.edits.replace(whole.start..first.start, "");
        self.edits.before(whole.start, start);
        if let (Some(receiver), Some(given)) = (receiver, given.first()) {
            self.edits
                .replace(range(receiver).end..range(given).start, ", ");
        }
        if clock.is_some() {
            self.edits.before(first.start, "tokio::time::after(");
        }
        let last = range(all[all.len() - 1]);
        // `Some(&text)` is an `Option<&str>` only where it is passed.
        let passed: Vec<String> = given
            .iter()
            .zip(&names[usize::from(receiver.is_some())..])
            .map(|(given, name)| {
                let Some(inner) = some_ref(given) else {
                    return name.clone();
                };
                let (whole, inner) = (range(given), range(inner));
                self.edits.replace(whole.start..inner.start, "");
                self.edits.replace(inner.end..whole.end, "");
                format!("Some({name})")
            })
            .collect();
        let passed = passed.join(", ");
        self.edits.replace(
            last.end..whole.end,
            if on {
                format!("{close}, move |{bound}| {callee}({passed}){wait})")
            } else {
                format!("{close}; move || {callee}({passed}){wait} }}")
            },
        );
        for (at, given) in all.into_iter().enumerate() {
            // A call borrows a `&mut` again, and a tuple takes it.
            let whole = receiver.is_some() && at == 0;
            if !whole && self.lends(given) {
                self.edits.before(range(given).start, "&mut *");
            }
            // Away from the call, nothing tells what a closure takes.
            if let (Called::Own(function), Expr::Closure(work)) = (&called, bare(given)) {
                let types = (at.checked_sub(usize::from(receiver.is_some())))
                    .and_then(|at| self.here.asked(function, at))
                    .filter(|types| types.len() == work.inputs.len());
                for (input, ty) in work.inputs.iter().zip(types.unwrap_or_default()) {
                    if !matches!(input, syn::Pat::Type(_)) {
                        self.edits.after(range(input).end, format!(": {ty}"));
                    }
                }
            }
            match bare(given) {
                // `join_all` takes all from its iterator when it is called.
                _ if drains => {
                    self.each(given);
                    let end = range(given).end;
                    let collect = match bare(given) {
                        Expr::MethodCall(last) if last.method == "collect" => "",
                        Expr::MethodCall(last)
                            if (last.method == "map" || last.method == "filter_map")
                                && !matches!(bare(&last.receiver), Expr::Array(_)) =>
                        {
                            ".collect::<Vec<_>>()"
                        }
                        _ => ".into_iter().collect::<Vec<_>>()",
                    };
                    self.edits.after(end, collect);
                }
                _ if clock.is_some() && at == 0 => {
                    self.visit_expr(given);
                    self.edits.after(first.end, ")");
                }
                // The work of a `timeout`.
                work if clock.is_some() && self.listens(work) => self.listen(given),
                Expr::Call(_) | Expr::MethodCall(_) if clock.is_some() => {
                    self.mapped = mapped;
                    self.joined = self.clock(bare(given)).is_some();
                    self.future(given, place);
                    self.joined = false;
                    self.mapped = false;
                }
                Expr::Path(_) | Expr::Field(_) | Expr::Reference(_)
                    if clock.is_some() && self.kind(given) == Kind::Other =>
                {
                    if place == Place::Away {
                        self.edits.before(range(given).start, "move ");
                    }
                    self.future(given, Place::Here);
                }
                _ => self.visit_expr(given),
            }
        }
    }

    /// Whether `value` names a `static` or a `const`, which stays where it is.
    fn is_static(&self, value: &Expr) -> bool {
        let Expr::Path(path) = value else {
            return false;
        };
        let last = path.path.segments.last().map(|last| last.ident.to_string());
        last.is_some_and(|name| {
            name.starts_with(char::is_uppercase)
                && !name.contains(char::is_lowercase)
                && self.find(&name).is_none()
        })
    }

    /// How the closure for `call` borrows what the method is called on. `known`: the method is
    /// surely the project's.
    fn borrow(&self, call: &Expr, mutable: bool, known: bool) -> &'static str {
        let Expr::MethodCall(call) = call else {
            return "&";
        };
        let on = bare(&call.receiver);
        // Whether it is a name that holds what is changed, not a `&mut` to it.
        let holds = if is_self(on) {
            Some(self.own == Some(Own::Value))
        } else {
            (ident(on).and_then(|name| self.find(&name))).map(|name| name.fixed.is_none())
        };
        match (mutable, holds) {
            (true, Some(false)) => "&mut *",
            (true, _) => "&mut ",
            // A crate's method may change what is declared `mut`.
            (false, Some(true)) if !known && !is_self(on) => "&mut ",
            _ => "&",
        }
    }

    /// Whether `made` is a query of `sqlx`: what runs it takes it by value.
    fn is_query(&self, made: &Expr) -> bool {
        let Expr::Call(call) = made else {
            return false;
        };
        matches!(bare(&call.func), Expr::Path(path)
        if self.outside(&path.path).is_some_and(|(from, name)| {
            from == "sqlx" && name.starts_with("query")
        }))
    }

    /// Whether a method `name` that is not surely the project's takes `self` by value, as far
    /// as the name tells.
    fn takes(&self, name: &str, called: &Called) -> bool {
        let own = &self.crates.asyncs;
        name.ends_with("_owned")
            || own.takes(name)
                && match called {
                    Called::Outside(_) => own.in_trait(name),
                    // One of a crate's would be dropped early.
                    _ => VALUES.contains(&name) || !WAITS.contains(&name),
                }
    }

    /// Whether `call` is one of `TAKEN`, which the project's methods do not hide.
    fn is_taken(&self, call: &syn::ExprMethodCall) -> bool {
        let name = call.method.to_string();
        call.args.is_empty() && TAKEN.contains(&name.as_str()) && !self.crates.asyncs.lends(&name)
    }

    /// Whether `value` is a name, or `self`, that is not a reference as far as is known.
    fn holds(&self, value: &Expr) -> bool {
        if is_self(value) {
            return self.own == Some(Own::Value);
        }
        ident(value)
            .and_then(|name| self.find(&name))
            .is_some_and(|name| !name.refers)
    }

    /// Whether the closure for `made`, a future, may own something that its work only borrows.
    fn owns(&self, made: &Expr) -> bool {
        let last = tail(made);
        // It is a `once` already.
        if matches!(last, Expr::Call(call) if call.func.to_token_stream().to_string() == "Box :: pin")
        {
            return false;
        }
        // What a block gives may own what the block made.
        if !std::ptr::eq(last, made) {
            return true;
        }
        match last {
            Expr::Async(work) => {
                let mut words = BTreeSet::new();
                names::words(work.block.to_token_stream(), &mut words);
                let own = |word: &String| {
                    word == "self" && self.own == Some(Own::Value) || self.find(word).is_some()
                };
                work.capture.is_some() && words.iter().any(own)
            }
            Expr::MethodCall(call) => is_made(root(&call.receiver)),
            // Of a closure, or of a function that a value holds.
            Expr::Call(call) => match bare(&call.func) {
                Expr::Path(path) => (path.path.get_ident())
                    .is_some_and(|name| self.find(&name.to_string()).is_some()),
                _ => true,
            },
            Expr::Path(_) => ident(last)
                .and_then(|name| self.find(&name))
                .is_some_and(|name| name.owns),
            _ => false,
        }
    }

    /// Whether `value` is a name that the closure or block at hand binds.
    fn is_innermost(&self, value: &Expr) -> bool {
        let scope = self.scopes.last();
        ident(value).is_some_and(|name| scope.is_some_and(|scope| scope.contains_key(&name)))
    }

    /// `AssertUnwindSafe(work)` and `work` of `AssertUnwindSafe(work).catch_unwind()`.
    fn caught<'e>(&self, made: &'e Expr) -> Option<(&'e Expr, &'e Expr)> {
        let Expr::MethodCall(catch) = made else {
            return None;
        };
        let guard = bare(&catch.receiver);
        let Expr::Call(call) = guard else {
            return None;
        };
        let known = ident_of(&call.func).is_some_and(|name| name == "AssertUnwindSafe")
            && method(catch, "catch_unwind")
            && !matches!(self.called(made), Called::Own(_));
        (known && catch.args.is_empty() && call.args.len() == 1).then(|| (guard, &call.args[0]))
    }

    /// `std::panic::catch_unwind(AssertUnwindSafe(|| work()))` for the future's.
    fn catch(&mut self, wait: &syn::ExprAwait, guard: &Expr, work: &Expr) {
        self.count();
        self.edits
            .before(range(wait).start, "std::panic::catch_unwind(");
        let end = range(&wait.await_token).end;
        comments::erase(self.text, range(guard).end..end, &self.holders, self.edits);
        self.edits.after(end, ")");
        self.awaiting(true, |futures| futures.future(work, Place::Here));
    }

    /// Whether `call` is of the `join_all` of `futures`.
    fn joins_all(&self, call: &Expr) -> bool {
        let Expr::Call(call) = call else {
            return false;
        };
        matches!(bare(&call.func), Expr::Path(path)
        if self.outside(&path.path).is_some_and(|(from, name)| {
            name == "join_all" && matches!(from, "futures" | "futures-util")
        }))
    }

    /// What `join_all` is given, each of its futures as a closure.
    fn each(&mut self, all: &Expr) {
        if self.kind(all) == Kind::Tasks {
            self.visit_expr(all);
            self.edits
                .after(range(all).end, ".map(|task| move || task.wait_task())");
            return self.count();
        }
        if let Expr::MethodCall(map) = all {
            if let (true, Some(Expr::Closure(each))) = (method(map, "map"), map.args.first()) {
                self.visit_expr(&map.receiver);
                return self.scoped(|futures| {
                    each.inputs.iter().for_each(|given| futures.pattern(given));
                    match &*each.body {
                        body @ Expr::Block(_) => futures.visit_expr(body),
                        body => {
                            futures.mapped = true;
                            futures.future(body, Place::Away);
                            futures.mapped = false;
                        }
                    }
                });
            }
        }
        self.visit_expr(all);
    }

    /// Whether `call` is `x.notified()`, which hears a `notify_waiters` from when it is made.
    fn listens(&self, call: &Expr) -> bool {
        matches!(call, Expr::MethodCall(made) if made.method == "notified" && made.args.is_empty())
            && self.way(call) == Way::Runs
            // One that is not known may be the project's own, which has no `listen`.
            && !matches!(self.called(call), Called::Own(_))
    }

    /// `x.notified()` as a closure that has listened since it was made.
    fn listen(&mut self, call: &Expr) {
        self.boxed = true;
        self.count();
        let whole = range(call);
        self.edits.before(whole.start, "{ let a0 = ");
        self.visit_expr(call);
        self.edits.after(whole.end, "; move || a0.wait_task() }");
    }

    /// `join!(a, b)` as `join2(a, b)`.
    fn join(&mut self, call: &syn::Macro) -> bool {
        let given = arguments(call);
        let known = (self.outside(&call.path)).is_some_and(|(from, name)| {
            name == "join" && matches!(from, "tokio" | "futures" | "futures-util")
        });
        let paren = matches!(call.delimiter, syn::MacroDelimiter::Paren(_));
        if !known || !paren || !(2..=6).contains(&given.len()) {
            return false;
        }
        let name = range(&call.path).start..range(&call.bang_token).end;
        self.edits
            .replace(name, format!("tokio::join{}", given.len()));
        for value in &given {
            if self.listens(bare(value)) {
                self.listen(value);
            } else {
                self.joined = self.clock(bare(value)).is_some();
                // In Rust these are made first: what only making them needs is dropped before.
                self.awaiting(false, |futures| futures.future(value, Place::Here));
                self.joined = false;
            }
        }
        self.count();
        true
    }

    /// Drop `pin_mut!(name);`: only a poll needs it.
    fn pin(&mut self, call: &syn::Macro, whole: Range<usize>) -> bool {
        let known = (self.outside(&call.path)).is_some_and(|(from, name)| {
            matches!(
                (from, name.as_str()),
                ("tokio", "pin") | ("futures" | "futures-util" | "pin-utils", "pin_mut")
            )
        });
        let given = arguments(call);
        let ([value], true) = (given.as_slice(), known) else {
            return false;
        };
        let Some(name) = ident(value) else {
            return false;
        };
        let Some(found) = self.find(&name).filter(|name| name.kind == Kind::Other) else {
            return false;
        };
        if let Some(at) = found.fixed {
            self.edits.before(at, "mut ");
        }
        self.edits.replace(whole_line(self.text, whole), "");
        self.count();
        true
    }

    fn scoped(&mut self, inside: impl FnOnce(&mut Self)) {
        self.scopes.push(HashMap::new());
        inside(self);
        self.scopes.pop();
    }

    fn function(&mut self, signature: &syn::Signature, block: &syn::Block) {
        let scopes = std::mem::take(&mut self.scopes);
        let own = std::mem::replace(&mut self.own, scopes::own(signature));
        let generics = self.generics.clone();
        // A nested function still sees the items of the block it is in.
        let params = self.here.generics(&signature.generics);
        self.generics.add(&signature.generics);
        self.visit_signature(signature);
        self.scoped(|futures| {
            for given in &signature.inputs {
                if let syn::FnArg::Typed(typed) = given {
                    futures.pattern(&Pat::Type(typed.clone()));
                    if let (Pat::Ident(name), true) = (&*typed.pat, scopes::picked(&typed.attrs)) {
                        futures.bind(name, Kind::Other, Ty::Unknown);
                    }
                }
            }
            // `fn f(..) -> impl Future<Output = T> { KEY.scope(a, work) }`
            if let (syn::ReturnType::Type(_, ty), Some(Stmt::Expr(last, None)), None) =
                (&signature.output, block.stmts.last(), signature.asyncness)
            {
                let given = bare(last);
                if matches!(given, Expr::Call(_) | Expr::MethodCall(_))
                    && futures.of_type(ty) == Kind::Future
                {
                    futures.wanted.insert(key(given), Place::Away);
                }
            }
            futures.visit_block(block);
        });
        (self.scopes, self.generics, self.here.params) = (scopes, generics, params);
        self.own = own;
    }
}

fn is_self(expr: &Expr) -> bool {
    matches!(expr, Expr::Path(path) if path.path.is_ident("self"))
}

/// `Result<_, E>` for a block that ends in `Ok::<_, E>(..)`.
fn told(block: &syn::Block, text: &str) -> Option<String> {
    let Some(Stmt::Expr(Expr::Call(call), None)) = block.stmts.last() else {
        return None;
    };
    let Expr::Path(path) = &*call.func else {
        return None;
    };
    let ok = path
        .path
        .segments
        .last()
        .filter(|_| path.path.segments.len() == 1)?;
    let syn::PathArguments::AngleBracketed(types) = &ok.arguments else {
        return None;
    };
    (ok.ident == "Ok" && types.args.len() == 2)
        .then(|| format!("Result<{}>", &text[range(&types.args)]))
}

/// Whether `called` runs tokio's `Command`, which takes `&mut self`.
fn runs_command(called: &Called) -> bool {
    matches!(called, Called::Outside(path)
        if matches!(path.as_slice(), [.., ty, name]
            if ty == "Command" && matches!(name.as_str(), "output" | "status")))
}

fn method(call: &syn::ExprMethodCall, name: &str) -> bool {
    call.method == name
}

/// The names that are awaited, or given to `join!` or `timeout`.
struct Waited<'a, 'b> {
    futures: &'a Futures<'b>,
    names: BTreeSet<String>,
    /// The names that something nearer has.
    hidden: BTreeSet<String>,
}

impl Waited<'_, '_> {
    fn add(&mut self, value: &Expr) {
        self.names
            .extend(ident(value).filter(|name| !self.hidden.contains(name)));
    }

    fn within(&mut self, inside: impl FnOnce(&mut Self)) {
        let hidden = self.hidden.clone();
        inside(self);
        self.hidden = hidden;
    }
}

impl<'ast> Visit<'ast> for Waited<'_, '_> {
    fn visit_expr_await(&mut self, wait: &'ast syn::ExprAwait) {
        self.add(&wait.base);
        visit::visit_expr_await(self, wait);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Expr::Path(path) = &*call.func {
            let known = self.futures.outside(&path.path);
            if known.is_some_and(|(from, name)| from == "tokio" && name == "timeout") {
                if let Some(last) = call.args.last() {
                    self.add(last);
                }
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        let joins = (self.futures.outside(&call.path)).is_some_and(|(_, name)| name == "join");
        for given in &arguments(call) {
            if joins {
                self.add(given);
            }
            self.visit_expr(given);
        }
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let Some(init) = &local.init {
            self.visit_local_init(init);
        }
        self.visit_pat(&local.pat);
    }

    fn visit_pat_ident(&mut self, name: &'ast syn::PatIdent) {
        self.hidden.insert(name.ident.to_string());
        visit::visit_pat_ident(self, name);
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.within(|found| visit::visit_block(found, block));
    }

    // A value comes before the names it is given.
    fn visit_expr_let(&mut self, head: &'ast syn::ExprLet) {
        self.visit_expr(&head.expr);
        self.visit_pat(&head.pat);
    }

    fn visit_expr_if(&mut self, branch: &'ast syn::ExprIf) {
        self.within(|found| {
            found.visit_expr(&branch.cond);
            found.visit_block(&branch.then_branch);
        });
        if let Some((_, other)) = &branch.else_branch {
            self.visit_expr(other);
        }
    }

    fn visit_expr_while(&mut self, each: &'ast syn::ExprWhile) {
        self.within(|found| visit::visit_expr_while(found, each));
    }

    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        self.visit_expr(&each.expr);
        self.within(|found| {
            found.visit_pat(&each.pat);
            found.visit_block(&each.body);
        });
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        self.within(|found| visit::visit_expr_closure(found, closure));
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.within(|found| visit::visit_arm(found, arm));
    }

    fn visit_item(&mut self, _: &'ast syn::Item) {}
}

impl<'ast> Visit<'ast> for Futures<'_> {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if let Some((_, items)) = &module.content {
            let outer = self.here.enter(&module.ident);
            self.module(items, |futures| visit::visit_item_mod(futures, module));
            self.here.leave(outer);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let params = self.here.generics(&item.generics);
        let own = self.here.own_type(&item.self_ty);
        let outer = std::mem::replace(&mut self.here.owner, own);
        let generics = std::mem::take(&mut self.generics);
        self.generics.add(&item.generics);
        visit::visit_item_impl(self, item);
        self.generics = generics;
        (self.here.owner, self.here.params) = (outer, params);
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        let own = self.here.own_trait(&item.ident);
        let outer = std::mem::replace(&mut self.here.owner, own);
        visit::visit_item_trait(self, item);
        self.here.owner = outer;
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.function(&item.sig, &item.block);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.function(&item.sig, &item.block);
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        match &item.default {
            Some(block) => self.function(&item.sig, block),
            None => self.visit_signature(&item.sig),
        }
    }

    // ---- types ----

    fn visit_type_param_bound(&mut self, bound: &'ast syn::TypeParamBound) {
        if let Some((path, ty)) = output(bound) {
            let (path, ty) = (range(path), range(ty));
            self.edits.replace(path.start..ty.start, "FnOnce() -> ");
            self.edits.replace(ty.end..path.end, "");
            self.count();
        }
        if let syn::TypeParamBound::Trait(bound) = bound {
            let last = bound.path.segments.last();
            if last.is_some_and(|last| last.ident == "IntoFuture") {
                // Its `<Output = T>` stays.
                let end = last.map_or(0, |last| range(&last.ident).end);
                let place = range(&bound.path).start..end;
                self.edits.replace(place, "tokio::WaitTask");
                self.count();
            }
        }
        if let Some(name) = waits(bound) {
            let start = range(name).start;
            self.edits.replace(start..start + "Async".len(), "");
            self.count();
        }
        visit::visit_type_param_bound(self, bound);
    }

    fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
        if let Some(last) = path.path.segments.last().filter(|last| last.ident == "Pin") {
            let stream = |ty: &Type| {
                let words = ty.to_token_stream().to_string();
                let is_box = matches!(ty, Type::Path(ty)
                    if ty.path.segments.last().is_some_and(|last| last.ident == "Box"));
                is_box && words.split(' ').any(|word| word == "Stream")
            };
            let held = inner(last).filter(|ty| self.generics.is_future(ty) || stream(ty));
            if let Some(boxed) = held {
                let (whole, boxed) = (range(path), range(boxed));
                self.edits.replace(whole.start..boxed.start, "");
                self.edits.replace(boxed.end..whole.end, "");
            }
        }
        visit::visit_type_path(self, path);
    }

    // ---- names ----

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.here.block(block);
        for (at, stmt) in block.stmts.iter().enumerate() {
            let Stmt::Local(local) = stmt else {
                continue;
            };
            let Pat::Ident(name) = &local.pat else {
                continue;
            };
            let gives_clock = local.init.as_ref().is_some_and(|init| {
                matches!(bare(&init.expr), Expr::Closure(closure)
                    if self.clock(tail(&closure.body)).is_some())
            });
            if gives_clock {
                let mut kept = Kept {
                    name: name.ident.to_string(),
                    lines: BTreeSet::new(),
                };
                let rest = block.stmts[at + 1..].iter();
                rest.for_each(|stmt| kept.visit_stmt(stmt));
                let lines = kept.lines.into_iter();
                (self.out.differ).extend(lines.map(|line| (line, LATER.to_string())));
            }
            let mut found = Waited {
                futures: self,
                names: BTreeSet::new(),
                hidden: BTreeSet::new(),
            };
            block.stmts[at + 1..]
                .iter()
                .for_each(|stmt| found.visit_stmt(stmt));
            if found.names.contains(&name.ident.to_string()) {
                self.waited.insert(range(local).start);
            }
        }
        self.scoped(|futures| visit::visit_block(futures, block));
        self.here.blocks.pop();
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        let mut kind = Kind::Other;
        let mut ty = Ty::Unknown;
        let mut gives = None;
        let picked = scopes::picked(&local.attrs);
        let parts = if picked {
            Vec::new()
        } else {
            future_parts(local)
        };
        let kinds: Vec<Kind> = parts.iter().map(|(_, made)| self.kind(made)).collect();
        if kinds.iter().any(|kind| *kind != Kind::Other) {
            // `let (f, g) = (work(1), work(2));`
            let owns: Vec<bool> = parts.iter().map(|(_, made)| self.owns(made)).collect();
            let types: Vec<Ty> = parts.iter().map(|(_, made)| self.type_of(made)).collect();
            for (name, made) in &parts {
                if !self.is_work(made) {
                    self.visit_expr(made);
                    continue;
                }
                self.call(made, Place::Here);
                if self.changes(made) && name.mutability.is_none() {
                    self.edits.before(range(&name.ident).start, "mut ");
                }
            }
            for (at, ty) in types.into_iter().enumerate() {
                let (name, made) = parts[at];
                self.bind(name, kinds[at], ty);
                let bound = (self.scopes.last_mut())
                    .and_then(|scope| scope.get_mut(&name.ident.to_string()));
                if let Some(bound) = bound {
                    bound.owns = owns[at] && kinds[at] == Kind::Future;
                    bound.refers = matches!(made, Expr::Reference(_));
                }
            }
            return;
        }
        if let Some(init) = &local.init {
            let made = bare(&init.expr);
            kind = self.kind(made);
            if let (Pat::Ident(name), Expr::Async(block)) = (&local.pat, made) {
                if name.mutability.is_none() && block.capture.is_none() && self.alters(block) {
                    self.edits.before(range(&name.ident).start, "mut ");
                }
            }
            if let Expr::Closure(closure) = made {
                gives = self.stream(tail(&closure.body));
                if kind == Kind::Other && self.is_wait(&closure.body) {
                    kind = Kind::Work;
                }
            }
            ty = self.type_of(made);
            if ty == Ty::Unknown {
                ty = self.stream(made).unwrap_or(ty);
            }
            // A `sleep` or `timeout` that is awaited later runs out from now.
            let timed = self.waited.contains(&range(local).start) && self.clock(made).is_some();
            let work = if self.is_work(made) || timed {
                true
            } else {
                // Only a future is awaited by name, unless it is a task.
                matches!(made, Expr::Call(_) | Expr::MethodCall(_))
                    && !starts_early(made)
                    && kind == Kind::Other
                    && self.way(made) == Way::Runs
                    && self.waited.contains(&range(local).start)
            };
            if work && init.diverge.is_none() {
                kind = Kind::Future;
                self.joined = timed;
                self.call(made, Place::Here);
                // A closure that changes what it holds is called through `mut`.
                if let (Pat::Ident(name), true) = (&local.pat, self.changes(made)) {
                    if name.mutability.is_none() {
                        self.edits.before(range(&name.ident).start, "mut ");
                    }
                }
            } else {
                self.visit_local_init(init);
            }
        }
        // `.wait_task()` fits a task and a boxed closure, whichever `cfg` picks; it does not fit
        // two closures.
        if picked {
            let both = match (&local.pat, self.scopes.last_mut()) {
                (Pat::Ident(name), Some(scope)) => {
                    let mark = Name {
                        kind,
                        ty: Ty::Unknown,
                        fixed: None,
                        refers: false,
                        typed: false,
                        owns: false,
                        stream: None,
                        inside: None,
                        each: None,
                        lends: false,
                        shared: false,
                    };
                    let before = scope.insert(format!("#[cfg] {}", name.ident), mark);
                    before.is_some_and(|before| before.kind == Kind::Future) && kind == Kind::Future
                }
                _ => false,
            };
            if !both {
                kind = Kind::Other;
            }
            ty = Ty::Unknown;
        }
        match &local.pat {
            Pat::Ident(name) => {
                let owns = kind == Kind::Future
                    && (local.init.as_ref()).is_some_and(|init| self.owns(bare(&init.expr)));
                self.bind(name, kind, ty);
                let bound = (self.scopes.last_mut())
                    .and_then(|scope| scope.get_mut(&name.ident.to_string()));
                if let Some(bound) = bound {
                    bound.owns = owns;
                    bound.stream = gives.filter(|_| !picked);
                    bound.shared = (local.init.as_ref()).is_some_and(|init| {
                        matches!(bare(&init.expr), Expr::Reference(of) if of.mutability.is_none())
                    });
                }
            }
            other => {
                let parts = match (other, &local.init) {
                    (Pat::Tuple(names), Some(init)) if !picked => {
                        let locals = |name: &str| self.find(name).map(|found| found.ty.clone());
                        self.here.parts_of(names, &init.expr, &locals)
                    }
                    _ => Vec::new(),
                };
                match &local.init {
                    Some(init) if !picked => self.pattern_of(other, &init.expr),
                    _ => self.pattern(other),
                }
                for (name, ty, refers) in parts {
                    self.bind(name, Kind::Other, ty);
                    let bound = (self.scopes.last_mut())
                        .and_then(|scope| scope.get_mut(&name.ident.to_string()));
                    if let Some(bound) = bound {
                        bound.refers = refers;
                    }
                }
                // `let name: _ = ..`
                if let (Pat::Type(typed), true) = (other, kind != Kind::Other) {
                    if let Pat::Ident(name) = &*typed.pat {
                        self.bind_as(name, kind, &typed.ty);
                    }
                }
                if let (Pat::Type(typed), true) = (other, picked) {
                    if let Pat::Ident(name) = &*typed.pat {
                        self.bind(name, Kind::Other, Ty::Unknown);
                    }
                }
            }
        }
        self.visit_pat(&local.pat);
    }

    fn visit_expr_match(&mut self, each: &'ast syn::ExprMatch) {
        self.visit_expr(&each.expr);
        for arm in &each.arms {
            self.scoped(|futures| {
                futures.pattern_of(&arm.pat, &each.expr);
                visit::visit_arm(futures, arm);
            });
        }
    }

    fn visit_expr_let(&mut self, head: &'ast syn::ExprLet) {
        visit::visit_expr_let(self, head);
        self.pattern_of(&head.pat, &head.expr);
    }

    fn visit_expr_if(&mut self, branch: &'ast syn::ExprIf) {
        self.scoped(|futures| {
            futures.visit_expr(&branch.cond);
            futures.visit_block(&branch.then_branch);
        });
        if let Some((_, other)) = &branch.else_branch {
            self.visit_expr(other);
        }
    }

    fn visit_expr_while(&mut self, each: &'ast syn::ExprWhile) {
        self.scoped(|futures| visit::visit_expr_while(futures, each));
    }

    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        self.visit_expr(&each.expr);
        let mut over = bare(&each.expr);
        while let Expr::Reference(of) = over {
            over = bare(&of.expr);
        }
        if let Expr::MethodCall(call) = over {
            if ["iter", "iter_mut", "into_iter"]
                .iter()
                .any(|name| method(call, name))
            {
                over = bare(&call.receiver);
            }
        }
        let ty = ident(over).and_then(|name| self.find(&name)?.each.clone());
        self.scoped(|futures| {
            futures.pattern(&each.pat);
            if let (Pat::Ident(name), Some(ty)) = (&*each.pat, ty) {
                futures.bind(name, Kind::Other, ty);
            }
            futures.visit_block(&each.body);
        });
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        self.scoped(|futures| {
            let takes = (futures.takes.remove(&range(closure).start))
                .filter(|takes| takes.len() == closure.inputs.len())
                .unwrap_or_default();
            let mut takes = takes.into_iter();
            for given in &closure.inputs {
                futures.pattern(given);
                if let (Pat::Ident(name), Some(ty)) = (given, takes.next()) {
                    let name = name.ident.to_string();
                    let scope = futures.scopes.last_mut();
                    if let Some(bound) = scope.and_then(|scope| scope.get_mut(&name)) {
                        bound.ty = ty;
                    }
                }
            }
            if futures.is_late(&closure.body) && !futures.handed.contains(&range(closure).start) {
                futures.settled.insert(key(bare(&closure.body)));
            }
            let last = tail(&closure.body);
            if futures.flat.contains(&key(last)) {
                // `?` in it would tell the error's type first.
                if let (Expr::Async(work), syn::ReturnType::Default) = (last, &closure.output) {
                    if let Some(ty) = told(&work.block, futures.text) {
                        let end = range(&closure.inputs_end).end;
                        futures.edits.after(end, format!(" -> {ty}"));
                    }
                }
                match last {
                    // What the block moves, the closure must have.
                    Expr::Async(block) if block.capture.is_some() => {
                        futures.capture(closure, block);
                    }
                    Expr::Call(_) | Expr::MethodCall(_) if futures.is_work(last) => {
                        futures.settled.insert(key(last));
                    }
                    _ => {}
                }
            }
            // shiba does not see through an `Arc` what the closure is to give.
            if let Expr::Call(call) = tail(&closure.body) {
                let boxed = call.func.to_token_stream().to_string() == "Box :: pin";
                let is_called = futures.settled.contains(&key(tail(&closure.body)));
                if boxed && !is_called && futures.kind(tail(&closure.body)) == Kind::Future {
                    futures.typed.insert(range(call).start);
                    futures
                        .edits
                        .after(range(call).end, " as Box<dyn FnOnce() -> _ + Send>");
                }
            }
            futures.awaiting(false, |futures| {
                visit::visit_expr_closure(futures, closure);
            });
        });
    }

    // ---- values ----

    fn visit_expr_async(&mut self, block: &'ast syn::ExprAsync) {
        let body = range(&block.block).start;
        let word = range(&block.async_token);
        if self.flat.contains(&(range(block).start, range(block).end)) {
            if self.copies.contains(&word.start) {
                let ty =
                    told(&block.block, self.text).map_or(String::new(), |ty| format!("-> {ty} "));
                self.edits
                    .replace(word.start..body, format!("(move || {ty}"));
                self.edits.after(range(&block.block).end, ")()");
            } else {
                self.edits.replace(word.start..body, "");
            }
        } else {
            let next = (block.capture.as_ref()).map_or(body, |word| range(word).start);
            self.edits.replace(word.start..next, "");
            self.edits.before(body, "|| ");
        }
        self.count();
        self.awaiting(false, |futures| visit::visit_expr_async(futures, block));
    }

    fn visit_expr_await(&mut self, wait: &'ast syn::ExprAwait) {
        let base = bare(&wait.base);
        if let Some((guard, work)) = self.caught(base) {
            return self.catch(wait, guard, work);
        }
        let end = range(&*wait.base).end;
        let word = range(&wait.await_token);
        // `true` calls the closure; `false` waits for a task.
        let runs = match base {
            Expr::Async(_) => {
                if !self.owns(base) {
                    self.edits.before(range(&*wait.base).start, "(");
                    self.edits.after(end, ")");
                }
                true
            }
            Expr::Call(_) | Expr::MethodCall(_) => {
                self.settled.insert(key(base));
                match self.way(base) {
                    // A call that waits by itself: R13 drops the `.await`.
                    Way::Runs if !self.is_unsure(base) => {
                        return self
                            .awaiting(true, |futures| visit::visit_expr_await(futures, wait))
                    }
                    Way::Gives => true,
                    Way::Runs | Way::Task => {
                        self.twice(base, false);
                        self.boxed = true;
                        false
                    }
                }
            }
            other => self.kind(other) == Kind::Future,
        };
        if runs {
            // A call only borrows the closure, and an `.await` takes the future.
            let once = match base {
                // Of a closure of the function: another gives what a call takes.
                Expr::Call(call) => (ident(&call.func).and_then(|name| self.find(&name)))
                    .is_some_and(|name| !name.typed),
                Expr::MethodCall(_) => false,
                base => self.owns(base),
            };
            if once {
                self.edits.before(range(&*wait.base).start, "tokio::once(");
                self.edits.after(end, ")");
            }
            self.edits.after(end, "()");
            comments::erase(self.text, end..word.end, &self.holders, self.edits);
        } else {
            self.boxed |= !matches!(base, Expr::Call(_) | Expr::Reference(_));
            self.edits.replace(word, "wait_task()");
        }
        self.count();
        self.awaiting(true, |futures| visit::visit_expr_await(futures, wait));
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Expr::Path(path) = &*call.func {
            if path.path.to_token_stream().to_string() == "Box :: pin" {
                if let Some(made) = call.args.first() {
                    if self.kind(made) == Kind::Future {
                        if self.typed.contains(&range(call).start) {
                            self.edits.replace(range(path), "Box::new");
                        } else {
                            // A borrow of `dyn FnOnce` or of `once(..)` cannot be called.
                            self.edits.replace(range(path), "Box::new(tokio::once");
                            let close = range(&call.paren_token.span.close());
                            self.edits.replace(close, "))");
                        }
                    } else if self.is_stream(made) {
                        self.edits.replace(range(path), "Box::new");
                    }
                }
            }
            let known = self.outside(&path.path);
            let known = known.map(|(from, name)| (from.to_string(), name));
            let known = known
                .as_ref()
                .map(|(from, name)| (from.as_str(), name.as_str()));
            match (known, call.args.first(), call.args.get(1)) {
                (Some(("tokio" | "tauri", "spawn" | "spawn_local")), Some(work), None) => {
                    self.detached.insert(key(bare(work)));
                    return self.future(work, Place::Away);
                }
                (Some(("tokio", "timeout" | "timeout_at")), Some(limit), Some(work)) => {
                    self.visit_expr(limit);
                    return self.future(work, Place::Here);
                }
                (Some(("futures" | "futures-util", "join_all")), Some(all), None) => {
                    return self.each(all);
                }
                _ => {}
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if let (true, Some(work)) = (selects::is_task(call), call.args.first()) {
            return self.future(work, Place::Away);
        }
        let made = Expr::MethodCall(call.clone());
        let own = matches!(self.called(&made), Called::Own(_));
        if let (false, Some(work)) = (own, call.args.last()) {
            let runs = RUNS.iter().any(|name| call.method == name);
            let spawns = SPAWNS.iter().any(|name| call.method == name);
            let waits = matches!(bare(work), Expr::Call(_) | Expr::MethodCall(_))
                && self.way(bare(work)) == Way::Runs;
            if (runs || spawns) && waits {
                self.visit_expr(&call.receiver);
                for given in call.args.iter().take(call.args.len() - 1) {
                    self.visit_expr(given);
                }
                let place = if runs { Place::Here } else { Place::Away };
                return self.future(work, place);
            }
        }
        let token = call.method == "cancelled"
            && call.args.is_empty()
            && !own
            && self.crates.standing.contains("tokio-util")
            && self.way(&made) == Way::Runs;
        // A token's is lent to a `select!` again and again.
        if !self.settled.contains(&key(&made)) && (token || self.listens(&made)) {
            self.edits.replace(range(&call.method), "listen");
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_reference(&mut self, given: &'ast syn::ExprReference) {
        let whole = range(given);
        if self.resumes(&Expr::Reference(given.clone())) {
            self.edits.before(whole.start, "(");
            self.edits.after(whole.end, ").resume()");
        }
        visit::visit_expr_reference(self, given);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        let names: Vec<_> = path.path.segments.iter().map(|part| &part.ident).collect();
        if let [.., of, name] = names.as_slice() {
            if *of == "IntoFuture" && *name == "into_future" {
                self.edits
                    .replace(range(&path.path), "|given| given.into_future()");
                return self.count();
            }
        }
        if let [std, future, pending] = names.as_slice() {
            if *std == "std" && *future == "future" && *pending == "pending" {
                let place = range(*std).start..range(*pending).end;
                self.edits.replace(place, "tokio::pending");
            }
        }
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        let call = matches!(expr, Expr::Call(_) | Expr::MethodCall(_));
        self.rounds(expr);
        if call && is_flat(&self.called(expr), expr, self.crates) {
            self.flatten(expr);
        }
        if let (true, Called::Own(function)) = (call, self.called(expr)) {
            let given = match expr {
                Expr::Call(call) => &call.args,
                Expr::MethodCall(call) => &call.args,
                _ => unreachable!("a call"),
            };
            // `T::go(t, |a| ..)` also gives the `self`.
            if matches!(expr, Expr::MethodCall(_)) || function.owner.is_none() {
                for (at, one) in given.iter().enumerate() {
                    if let Expr::Closure(closure) = one {
                        let takes = self.here.takes(&function, at);
                        self.takes.insert(range(closure).start, takes);
                    }
                }
            }
            if matches!(expr, Expr::MethodCall(_)) || function.owner.is_none() {
                for (one, fixed) in given.iter().zip(&function.futures) {
                    if let (Expr::Call(_) | Expr::MethodCall(_), Some(fixed)) = (one, fixed) {
                        let place = if *fixed { Place::Away } else { Place::Here };
                        self.wanted.insert(key(one), place);
                    }
                }
            }
            let closures = given.iter().filter(|one| matches!(one, Expr::Closure(_)));
            if function.takes_makers {
                self.handed.extend(closures.map(|one| range(one).start));
            }
        }
        if let Expr::MethodCall(call) = expr {
            let own = matches!(self.called(expr), Called::Own(_));
            if !own && SPAWNS.iter().any(|name| call.method == name) {
                self.detached
                    .extend(call.args.iter().map(|work| key(bare(work))));
            }
        }
        if is_block_on(expr) && !self.awaited {
            return self.awaiting(true, |futures| futures.visit_expr(expr));
        }
        let wanted = self.wanted.remove(&key(expr));
        let waits = call && (self.is_work(expr) || self.is_pending(expr));
        if waits && !self.settled.contains(&key(expr)) {
            let place = match expr {
                _ if wanted == Some(Place::Here) && self.lent_to(expr) => Place::Here,
                Expr::MethodCall(call) if !is_self(&call.receiver) && is_place(&call.receiver) => {
                    Place::Here
                }
                _ => Place::Away,
            };
            return self.call(expr, place);
        }
        if let Some(place) = wanted.filter(|_| !self.settled.contains(&key(expr))) {
            self.joined = self.clock(expr).is_some();
            self.future(expr, place);
            self.joined = false;
            return;
        }
        visit::visit_expr(self, expr);
    }

    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        match stmt {
            // Never run in Rust: `behaviour` says so.
            Stmt::Expr(call, Some(_)) if self.is_work(call) => {
                if let Expr::Call(made) = call {
                    if ident(&made.func).is_some_and(|name| self.find(&name).is_some()) {
                        let line = call.span().start().line;
                        self.out.differ.push((line, EARLY.to_string()));
                    }
                }
                self.settled.insert(key(call));
            }
            Stmt::Expr(Expr::Macro(call), _) if self.pin(&call.mac, range(stmt)) => return,
            Stmt::Macro(call) if self.pin(&call.mac, range(stmt)) => return,
            _ => {}
        }
        visit::visit_stmt(self, stmt);
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        if !self.join(call) {
            for given in &arguments(call) {
                self.visit_expr(given);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::names::Crate;
    use crate::rules::{rewrite, Rewritten};

    fn run(text: &str, standing: bool) -> Rewritten {
        let mut crates = Crate::default();
        for name in ["tokio", "tokio-util", "futures", "tauri"] {
            crates.crates.insert(name.replace('-', "_"), name.into());
            if standing {
                crates.standing.insert(name.into());
            }
        }
        let file = syn::parse_file(text).expect("Rust");
        crates.add(&file, text.parse().expect("tokens"));
        crates.asyncs.add(&file);
        rewrite(text, &crates).expect("Rust").expect("rewritten")
    }

    fn new(text: &str) -> String {
        run(text, true).text
    }

    #[test]
    fn a_closure_kept_away_from_its_call_says_what_it_takes() {
        let out = new("struct Q { t: u8 }\nstruct G;\nimpl G {\n    async fn ask(&self, n: u8, ask: impl FnOnce(Q)) {}\n}\n\
                       async fn f() {\n    let g = G::default();\n    tokio::join!(g.ask(m(), |q| h(q.t)), k());\n}\nasync fn k() {}\n");
        assert!(out.contains("|q: crate::Q| h(q.t)"), "{out}");
    }

    #[test]
    fn a_state_points_to_the_projects_own_type() {
        let text = new(
            "struct Logs;\nimpl Logs {\n    async fn read(&self) {}\n}\n\
             async fn f(logs: tauri::State<'_, Logs>) {\n    logs.read().await;\n}\n",
        );
        assert!(!text.contains("wait_task"), "{text}");
    }

    #[test]
    fn a_maker_is_known_by_the_full_path_of_future() {
        let text = new("async fn again<T, F>(f: impl Fn() -> F) -> T\nwhere\n    \
             F: std::future::Future<Output = T>,\n{\n    f().await\n}\n\
             struct S;\nimpl S {\n    async fn get(&self, a: u8) {}\n}\n\
             async fn g(s: &S, a: u8) {\n    again(|| s.get(a)).await;\n}\n");
        assert!(text.contains("again(|| || s.get(a))"), "{text}");
    }

    #[test]
    fn a_type_inside_a_function_hides_no_other_method() {
        let new = |inner: &str| {
            let text = new(&format!(
                "trait Ops {{\n    async fn get(&self) -> u8;\n}}\nstruct Host;\nimpl Ops for Host {{\n    \
                 async fn get(&self) -> u8 {{\n        1\n    }}\n}}\nfn t() {{\n    {inner}\n}}\n\
                 async fn f(a: &impl Ops) {{\n    a.get().await;\n}}\n"
            ));
            text.contains("wait_task")
        };
        assert!(!new(
            "struct K;\n    impl K {\n        fn get(&self) {}\n    }"
        ));
        assert!(new("impl Host {\n        fn get(&self) {}\n    }"));
        // The nearer type of a name is the one meant.
        let text = super::tests::new(
            "struct A;\nimpl A {\n    async fn get(&self) {}\n}\nasync fn f() {\n    struct A;\n    \
             impl A {\n        fn get(&self) -> JoinHandle<()> {\n            x()\n        }\n    }\n    \
             let a: A = A;\n    a.get().await;\n}\n",
        );
        assert!(text.contains("a.get().wait_task()"), "{text}");
    }

    #[test]
    fn a_request_that_is_sent_goes_by_value() {
        let text = new("async fn f(c: &Client) {\n    tokio::time::timeout(D, c.get(\"u\").send()).await;\n}\n");
        assert!(text.contains("move || a0.send()"), "{text}");
        assert!(!text.contains("&mut"), "{text}");
        // One of the project that borrows is lent its value.
        let text = new("struct S;\nimpl S {\n    async fn send(&self) {}\n}\n\
                        async fn f(p: P) {\n    tokio::time::timeout(D, p.s().send()).await;\n}\n");
        assert!(!text.contains("move || a0.send()"), "{text}");
    }

    #[test]
    fn what_waits_in_mockito_is_known() {
        let text = "async fn f() {\n    let mut s = mockito::Server::new_async().await;\n    let m = s.mock(\"GET\", \"/\").create_async().await;\n    m.assert_async().await;\n}\n";
        let mut crates = Crate::default();
        crates.crates.insert("mockito".into(), "mockito".into());
        let plain = |crates: &Crate| {
            let out = rewrite(text, crates).expect("Rust").map(|new| new.text);
            out.is_ok_and(|out| !out.contains("wait_task") && !out.contains(".await"))
        };
        crates.standing.insert("tokio".into());
        assert!(!plain(&crates));
        crates.standing.insert("mockito".into());
        assert!(plain(&crates));
    }

    #[test]
    fn a_test_request_is_a_value_that_waits() {
        let text = "async fn f(s: &TestServer) {\n    let r = s.post(\"/\").json(&1).await;\n    \
                    let b = x.json().await;\n    let mut w = r.into_websocket().await;\n    \
                    w.send_text(\"a\").await.assert_receive_text(\"b\").await;\n}\n";
        let mut crates = Crate::default();
        for name in ["axum-test", "tokio"] {
            crates.standing.insert(name.into());
        }
        let out = rewrite(text, &crates).expect("Rust");
        let out = out.expect("rewritten").text;
        assert_eq!(out.matches("wait_task").count(), 1, "{out}");
        assert!(out.contains(".json(&1).wait_task()"), "{out}");
        assert!(!out.contains(".await"), "{out}");
    }

    #[test]
    fn a_part_of_a_tuple_has_its_type() {
        let text = "use axum_test::TestServer;\nuse redis::AsyncCommands;\n\
                    async fn app() -> (u8, (Pool, TestServer)) {\n    todo!()\n}\n\
                    async fn f(c: Pool) {\n    let (n, (pool, server)) = app().await;\n    \
                    let a = server.get(\"/a\").await;\n    let b = c.get(\"b\").await;\n    \
                    let (s, t) = (&server, c);\n    let d = s.get(\"/d\").await;\n    \
                    let e = t.get(\"e\").await;\n}\n";
        let mut crates = Crate::default();
        for name in ["axum-test", "tokio", "redis"] {
            crates.standing.insert(name.into());
        }
        crates.imported.entry("AsyncCommands".into()).or_default();
        let out = rewrite(text, &crates).expect("Rust");
        let out = out.expect("rewritten").text;
        for wanted in [
            "server.get(\"/a\").wait_task();",
            "c.get(\"b\");",
            "s.get(\"/d\").wait_task();",
            "t.get(\"e\");",
        ] {
            assert!(out.contains(wanted), "{out}");
        }
    }

    #[test]
    fn a_free_function_is_not_a_method_that_waits() {
        let text = "async fn send_off() {}\nasync fn form() {}\nstruct A;\nimpl A {\n    \
                    fn form(&self, a: u8) {}\n    fn send_off(&self) {}\n    \
                    async fn ask(&self, a: u8) {}\n}\n\
                    async fn f() {\n    for (b, n) in all() {\n        b.form(n).await;\n        \
                    b.send_off().await;\n        b.ask(n).await;\n        b.ask().await;\n    }\n}\n";
        let mut crates = Crate::default();
        for name in ["axum-test", "tokio"] {
            crates.standing.insert(name.into());
        }
        crates.asyncs.add(&syn::parse_file(text).expect("Rust"));
        let out = rewrite(text, &crates).expect("Rust");
        let out = out.expect("rewritten").text;
        for wanted in [
            "b.form(n).wait_task();",
            "b.send_off().wait_task();",
            "b.ask(n);",
            "b.ask().wait_task();",
        ] {
            assert!(out.contains(wanted), "{out}");
        }
    }

    #[test]
    fn what_a_some_holds_has_its_type() {
        let text = "struct S {\n    pool: Option<deadpool_redis::Pool>,\n}\n\
                    fn pool() -> Result<deadpool_redis::Pool, u8> {\n    x()\n}\nimpl S {\n    \
                    async fn f(&self, r: Option<&deadpool_redis::Pool>, o: Option<T>) {\n        \
                    match r {\n            Some(p) => p.get().await,\n            None => {}\n        }\n        \
                    if let Some(p) = &self.pool {\n            p.get().await;\n        }\n        \
                    let Some(p) = self.pool.as_ref() else { return };\n        p.get().await;\n        \
                    while let Ok(p) = pool() {\n            p.get().await;\n        }\n        \
                    if let Some(p) = o {\n            p.get().await;\n        }\n    }\n}\n";
        let mut crates = Crate::default();
        for name in ["deadpool-redis", "tokio"] {
            crates.standing.insert(name.into());
            crates.crates.insert(name.replace('-', "_"), name.into());
        }
        let file = syn::parse_file(text).expect("Rust");
        crates.add(&file, text.parse().expect("tokens"));
        crates.asyncs.add(&file);
        let out = rewrite(text, &crates).expect("Rust").expect("rewritten");
        let out = out.text;
        assert_eq!(out.matches("p.get()").count(), 5, "{out}");
        assert_eq!(out.matches("p.get().wait_task()").count(), 1, "{out}");
    }

    #[test]
    fn a_request_is_of_axum_test_only() {
        let text = "struct A;\nimpl A {\n    async fn json(&self, a: u8) {}\n}\n\
                    async fn f() {\n    for (b, n) in all() {\n        b.json(n).await;\n    }\n}\n";
        let mut crates = Crate::default();
        crates.standing.insert("tokio".into());
        crates.asyncs.add(&syn::parse_file(text).expect("Rust"));
        let out = rewrite(text, &crates).expect("Rust");
        let out = out.expect("rewritten").text;
        assert!(out.contains("b.json(n);"), "{out}");
    }

    #[test]
    fn a_request_is_known_through_its_calls() {
        let text = "use axum_test::TestServer;\nasync fn form() {}\n\
                    async fn f() {\n    \
                    let s = TestServer::builder().save_cookies().build(app());\n    \
                    let r = s.post(\"/a\").add_header(1, 2).form(&[1]).await;\n    r.text();\n}\n\
                    async fn gated<R: std::future::IntoFuture>(r: R) -> R::Output {\n    r.await\n}\n\
                    fn one<R: std::future::IntoFuture<Output = u8>>(r: R) {}\n\
                    async fn case(go: impl AsyncFnOnce(&TestServer, u8)) {}\n\
                    async fn two() -> (u8, TestServer) {\n    todo!()\n}\n\
                    async fn g() {\n    case(async |t, n| {\n        t.get(\"/t\").form(n).await;\n    })\n    \
                    .await;\n    let u = two().await.1;\n    u.get(\"/u\").form(1).await;\n}\n\
                    fn all(v: V) {\n    v.map(std::future::IntoFuture::into_future);\n}\n";
        let mut crates = Crate::default();
        for name in ["axum-test", "tokio"] {
            crates.standing.insert(name.into());
        }
        let out = rewrite(text, &crates).expect("Rust");
        let out = out.expect("rewritten").text;
        assert!(out.contains(".form(&[1]).wait_task();"), "{out}");
        assert!(out.contains("r.text();"), "{out}");
        assert!(out.contains("gated<R: tokio::WaitTask>(r: R)"), "{out}");
        assert!(
            out.contains("one<R: tokio::WaitTask<Output = u8>>"),
            "{out}"
        );
        assert!(out.contains("    r.wait_task()\n"), "{out}");
        assert!(out.contains(".form(n).wait_task();"), "{out}");
        assert!(out.contains("u.get(\"/u\").form(1).wait_task();"), "{out}");
        assert!(out.contains("v.map(|given| given.into_future());"), "{out}");
    }

    #[test]
    fn a_closure_that_makes_a_header_is_no_work() {
        let text = "use axum::http::header;\nfn f() {\n    \
                    let h = |s: &'static str| header::HeaderValue::from_static(s);\n    \
                    go(Some(&h(\"a\")));\n}\nasync fn g() {}\n";
        let mut crates = Crate::default();
        for name in ["axum", "tokio"] {
            crates.standing.insert(name.into());
        }
        let out = rewrite(text, &crates).expect("Rust");
        let out = out.expect("rewritten").text;
        assert!(out.contains("go(Some(&h(\"a\")));"), "{out}");
    }

    #[test]
    fn a_method_changes_the_value_and_not_a_copy() {
        let own = "struct S;\nstruct T;\nstruct U;\nimpl S {\n    async fn add(&mut self, a: u8) {}\n    async fn see(&self, a: u8) {}\n    \
                   async fn end(self, a: u8) {}\n}\nimpl T {\n    async fn run(self) {}\n}\n\
                   impl U {\n    async fn run(&mut self) {}\n}\nasync fn go<F: Future>(f: F) {}\n";
        for (code, wanted) in [
            ("async fn f(v: Vec<S>) {\n    let all = futures::future::join_all(v.iter().map(|s: &S| timeout(D, s.see(1))));\n    all.await;\n}",
             "move || s.see(1)"),
            ("async fn f(p: P) {\n    timeout(D, p.get().await?.query(1)).await;\n}",
             "tokio::on((&mut p.get().wait_task()?, 1), move |(a0, a1)| a0.query(a1))"),
            ("async fn f(p: P) {\n    timeout(D, p.conn().query(1)).await;\n}",
             "tokio::on((&mut p.conn(), 1), move |(a0, a1)| a0.query(a1))"),
            ("async fn f(p: P) {\n    timeout(D, p.get().await.rx.recv()).await;\n}",
             "tokio::on(&mut p.get().wait_task().rx, move |a0| a0.recv())"),
            ("async fn h(n: u8) {}\nasync fn f(m: M) {\n    tokio::join!(h(*m.lock().await), g());\n}", "{ let a0 = *m.lock(); move || h(a0) }"),
            ("async fn h(o: Option<&str>, n: u8) {}\nfn f(me: String) {\n    let g = |n: u8| h(Some(&me), n);\n}",
             "{ let (a0, a1) = (&me, n); move || h(Some(a0), a1) }"),
            ("async fn h(n: &str) {}\nfn f(rt: R) {\n    rt.block_on(h(&k()));\n}", "tokio::on(&k(), move |a0| h(a0))"),
            ("impl S {\n    async fn f(self) {\n        go(self.see(1)).await;\n    }\n}", "(&self, 1)"),
            ("impl S {\n    async fn f(self) {\n        go(self.end(1)).await;\n    }\n}", "go(move || self.end(1))"),
            ("fn s() -> S {\n    S\n}\nasync fn f() {\n    timeout(D, s().see(1)).await;\n}",
             "tokio::on((&s(), 1), move |(a0, a1)| a0.see(a1))"),
            ("fn s() -> S {\n    S\n}\nasync fn f() {\n    timeout(D, s().end(1)).await;\n}", "{ let (a0, a1) = (s(), 1);"),
            ("async fn f(m: Mutex<S>) {\n    timeout(D, m.lock().await.recv()).await;\n}",
             "tokio::on(&mut m.lock(), move |a0| a0.recv())"),
            ("async fn h(s: &str) {}\nasync fn f() {\n    go(h(&k())).await;\n}", "tokio::on(&k(), move |a0| h(a0))"),
            ("struct R;\nimpl R {\n    async fn spawn<F: Future>(&self, f: F) {}\n}\nimpl S {\n    async fn f(mut self, r: &R) {\n        \
              r.spawn(self.add(1)).await;\n    }\n}", "(&mut self, 1)"),
            (
                "async fn f(v: Vec<S>) {\n    tokio::spawn(v[0].end(n()));\n}",
                "(v[0], n())",
            ),
            (
                "async fn f(s: &mut S) {\n    go(s.add(1)).await;\n}",
                "go(|| s.add(1))",
            ),
            (
                "async fn f(mut s: S) {\n    go(s.add(1)).await;\n}",
                "go(|| s.add(1))",
            ),
            (
                "async fn f(mut s: S) {\n    timeout(D, s.add(n())).await;\n}",
                "(&mut s, n())",
            ),
            (
                "async fn f(mut s: S) {\n    timeout(D, s.see(n())).await;\n}",
                "(&s, n())",
            ),
            (
                "async fn f(s: S) {\n    timeout(D, s.end(n())).await;\n}",
                "(s, n())",
            ),
            (
                "impl S {\n    async fn f(mut self) {\n        go(self.add(1)).await;\n    }\n}",
                "(&mut self, 1)",
            ),
            (
                "impl S {\n    async fn f(&mut self) {\n        go(self.add(1)).await;\n    }\n}",
                "(&mut *self, 1)",
            ),
            (
                "impl S {\n    async fn f(&self) {\n        go(self.see(1)).await;\n    }\n}",
                "go(move || self.see(1))",
            ),
            (
                "async fn f(t: T) {\n    tokio::spawn(t.run());\n}",
                "spawn(move || t.run())",
            ),
            (
                "async fn f(t: X) {\n    tokio::spawn(t.run());\n}",
                "spawn(move || t.run())",
            ),
            (
                "async fn f(t: T) {\n    go(t.run()).await;\n}",
                "go(|| t.run())",
            ),
            (
                "async fn f() {\n    let (mut s, r) = g();\n    timeout(D, s.send(n())).await;\n}",
                "(&mut s, n())",
            ),
            (
                "async fn f(tx: Sender<u8>) {\n    timeout(D, tx.send(n())).await;\n}",
                "(&tx, n())",
            ),
            (
                "struct Q;\nimpl Q {\n    async fn send(self, a: u8) {}\n}\nasync fn f(tx: tokio::sync::mpsc::Sender<u8>) {\n    timeout(D, tx.send(n())).await;\n}",
                "(&tx, n())",
            ),
            (
                "struct Q;\nimpl Q {\n    async fn send(self, a: u8) {}\n}\nasync fn f(tx: Q) {\n    timeout(D, tx.send(n())).await;\n}",
                "(tx, n())",
            ),
            (
                "struct Q;\nimpl Q {\n    async fn send(self, a: u8) {}\n}\nasync fn f() {\n    let (tx, rx) = channel();\n    timeout(D, tx.send(n())).await;\n}",
                "(&tx, n())",
            ),
        ] {
            let text = new(&format!("use tokio::time::timeout;\n{own}{code}\n"));
            assert!(text.contains(wanted), "{code}\n{text}");
        }
    }

    /// `body` in a function, beside the project's own `async` functions.
    fn body(body: &str) -> String {
        let own = "async fn g() {}\nfn live() -> S {}\nasync fn q(a: u8) {}\nasync fn work(a: S, b: u8) -> u8 {\n    b\n}\n\
                   impl S {\n    async fn run_all(&self, a: u8) {}\n    async fn edit_all(&mut self) {}\n    async fn stop(&self, a: u8) {}\n}\n\
                   fn made() -> BoxFuture<'static, u8> {\n    x()\n}\n";
        let text = format!("{own}async fn f(s: S, t: &S) {{\n    {body}\n}}\n");
        let out = new(&text);
        let start = out.find("fn f(s: S, t: &S) {\n    ").expect("f") + 24;
        out[start..out.len() - 3].to_string()
    }

    #[test]
    fn blocks_become_closures() {
        for (old, wanted) in [
            ("let a = async move { 1 };\n    a.await;", "let a = move || { 1 };\n    a();"),
            ("let a = async move { s.stop(1).await };\n    a.await;", "let a = move || { s.stop(1) };\n    tokio::once(a)();"),
            ("let a = async { s.stop(1).await };\n    a.await;", "let a = || { s.stop(1) };\n    a();"),
            ("let a = { let s = s.b(); async move { s.stop(1).await } };\n    a.await;",
             "let a = { let s = s.b(); move || { s.stop(1) } };\n    tokio::once(a)();"),
            ("let a = async move { s.stop(1).await };\n    let b = a;\n    b.await;",
             "let a = move || { s.stop(1) };\n    let b = a;\n    tokio::once(b)();"),
            ("let row = |q| async move { q };\n    let a = row(1);\n    a.await;",
             "let row = |q| move || { q };\n    let a = row(1);\n    tokio::once(a)();"),
            ("let a = live().stop(1);\n    a.await;", "let a = { let (a0, a1) = (live(), 1); move || a0.stop(a1) };\n    tokio::once(a)();"),
            ("let a = { b(); Box::pin(async { 1 }) };\n    a.await;",
             "let a = { b(); Box::new(tokio::once(|| { 1 })) };\n    a();"),
            ("let a = async { g().await? }.await;", "let a = (|| { g()? })();"),
            ("let row = |q| {\n        let q = q.a();\n        async move { q }\n    };\n    row(1).await;",
             "let row = |q| {\n        let q = q.a();\n        move || { q }\n    };\n    tokio::once(row(1))();"),
            ("let a = async move { s.stop(1).await }.await;", "let a = tokio::once(move || { s.stop(1) })();"),
            ("made().await;", "made()();"),
            ("g().await;", "g();"),
            ("work(s, 1).await;", "work(s, 1);"),
        ] {
            assert_eq!(body(old), wanted, "{old}");
        }
    }

    #[test]
    fn a_returned_call_waits_when_it_is_called() {
        let out = new("fn f(a: u8, w: impl Future<Output = u8>) -> impl Future<Output = u8> {\n    KEY.scope(a, w)\n}\n");
        assert!(out.contains("move || KEY.scope(a, w)"), "{out}");
    }

    #[test]
    fn a_caught_future_is_a_caught_closure() {
        for (old, wanted) in [
            (
                "AssertUnwindSafe(work(s, 1)).catch_unwind().await;",
                "std::panic::catch_unwind(AssertUnwindSafe(|| work(s, 1)));",
            ),
            (
                "let a = AssertUnwindSafe(async move { g().await }).catch_unwind().await;",
                "let a = std::panic::catch_unwind(AssertUnwindSafe(move || { g() }));",
            ),
            (
                "std::panic::AssertUnwindSafe(made())\n        .catch_unwind()\n        .await;",
                "std::panic::catch_unwind(std::panic::AssertUnwindSafe(made()));",
            ),
            (
                "Own(work(s, 1)).catch_unwind().await;",
                "Own(move || work(s, 1)).catch_unwind().wait_task();",
            ),
        ] {
            assert_eq!(body(old), wanted, "{old}");
        }
    }

    #[test]
    fn a_stream_is_known_by_its_type() {
        let own = "use futures::Stream;\nuse std::pin::Pin;\ntype Body = Pin<Box<dyn Stream<Item = u8> + Send>>;\n\
                   struct Own;\nimpl Own {\n    fn next(&self) -> JoinHandle<()> {}\n}\n\
                   async fn open() -> Result<Body> {}\nfn fewer(b: impl Stream<Item = u8>) -> impl Stream<Item = u8> {}\n";
        for (code, wanted) in [
            ("b.next().await;", "b.next();"),
            ("i.map(h).count().await;", "i.map(h).count();"),
            (
                "let mut c = open().await?;\n    c.next().await;",
                "let mut c = open()?;\n    c.next();",
            ),
            ("fewer(b).next().await;", "fewer(b).next();"),
            ("Box::pin(fewer(b));", "Box::new(fewer(b));"),
            (
                "Box::pin(fewer(Box::pin(i)));",
                "Box::new(fewer(Box::new(i)));",
            ),
            (
                "let c = futures::stream::iter(x);\n    Box::pin(c);",
                "let c = futures::stream::iter(x);\n    Box::new(c);",
            ),
            ("o.next().await;", "o.next().wait_task();"),
            ("Box::pin(o);", "Box::pin(o);"),
        ] {
            let text = format!(
                "{own}async fn f(mut b: Body, i: impl Stream<Item = u8>, o: Own) {{\n    {code}\n}}\n"
            );
            let out = new(&text);
            assert!(out.contains(&format!("    {wanted}\n}}")), "{code}: {out}");
        }
    }

    #[test]
    fn a_closure_says_the_error_its_block_tells() {
        let of = |body: &str| {
            new(&format!(
                "fn f(a: A) {{\n    futures::stream::try_unfold(a, |a| async move {{ {body} }});\n}}\n"
            ))
        };
        let out = of("g(a)?; Ok::<_, E>(None)");
        assert!(
            out.contains("move |a| -> Result<_, E> { g(a)?; Ok::<_, E>(None) }"),
            "{out}"
        );
        let out = of("g(a)?; Ok(None)");
        assert!(out.contains("move |a| { g(a)?; Ok(None) }"), "{out}");
    }

    #[test]
    fn a_kept_command_is_changed_when_it_runs() {
        let own = "use tokio::process::Command;\nfn echo(a: u8) -> Command {}\n";
        for (code, wanted) in [
            (
                "let c = echo(1).output();\n    timeout(D, c).await;",
                "let c = { let mut a0 = echo(1); move || a0.output() };\n    timeout(D, c);",
            ),
            (
                "let c = kept.status();\n    timeout(D, c).await;",
                "let mut c = || kept.status();\n    timeout(D, c);",
            ),
        ] {
            let text = format!(
                "use tokio::time::timeout;\n{own}async fn f(mut kept: Command) {{\n    {code}\n}}\n"
            );
            let out = new(&text);
            assert!(out.contains(wanted), "{code}: {out}");
        }
    }

    #[test]
    fn a_block_may_own_self() {
        for (own, wanted) in [
            ("self: Arc<Self>", "tokio::once(a)()"),
            ("self", "tokio::once(a)()"),
            ("&self", "a()"),
        ] {
            let text = |body: &str| format!("struct S;\nimpl S {{\n    {body}\n    }}\n}}\n");
            let old = format!(
                "async fn f({own}) {{\n        let a = async move {{ self.n }};\n        a.await;"
            );
            let new = new(&text(&old));
            assert!(new.contains(wanted), "{new}");
        }
    }

    #[test]
    fn a_closure_may_give_what_waits_or_a_stream() {
        let nap = body("let nap = || tokio::time::sleep(D); nap().await; let n = nap(); n.await;");
        assert!(
            nap.contains("let nap = || tokio::time::sleep(D); nap();"),
            "{nap}"
        );
        assert!(nap.contains("let n = || nap();"), "{nap}");
        let cut = body(
            "let cut = || { let v = vec![1]; futures::stream::iter(v) }; go(Box::pin(cut())); \
             go(Box::pin(other()));",
        );
        assert!(cut.contains("go(Box::new(cut()))"), "{cut}");
        assert!(cut.contains("go(Box::pin(other()))"), "{cut}");
        let never = body("go(1, std::future::pending()); std::future::pending::<()>().await;");
        assert!(never.contains("go(1, move || tokio::pending())"), "{never}");
        assert!(never.contains("; tokio::pending::<()>();"), "{never}");
    }

    #[test]
    fn a_method_behind_a_guard_may_give_a_task() {
        let own = "use tokio::sync::{mpsc::Sender, MutexGuard};\nuse tokio::task::JoinHandle;\nstruct C;\nimpl C {\n    fn stop(&self) -> JoinHandle<()> {}\n    fn send(&self, a: u8) -> JoinHandle<()> {}\n    async fn save(&self) {}\n}\n";
        for (call, wanted) in [
            ("c.stop().await;", "c.stop().wait_task();"),
            ("c.save().await;", "c.save();"),
            ("c.send(1).await;", "c.send(1).wait_task();"),
            ("t.send(1).await;", "t.send(1);"),
        ] {
            let text = format!(
                "{own}async fn f(c: MutexGuard<'_, C>, t: Sender<u8>) {{\n    {call}\n}}\n"
            );
            let out = new(&text);
            assert!(out.contains(&format!("    {wanted}\n}}")), "{call}: {out}");
        }
    }

    #[test]
    fn a_task_from_what_may_be_async_is_told() {
        let own = "struct A;\nimpl A {\n    async fn start(&self) -> JoinHandle<()> {}\n    async fn spawn(&self) -> JoinHandle<()> {}\n    async fn save(&self) -> u8 {}\n}\nstruct B;\nimpl B {\n    fn start(&self) -> JoinHandle<()> {}\n}\n";
        for (call, told) in [
            ("x.start().await;", true),
            ("x.spawn().await;", true),
            ("tokio::join!(x.start(), g());", true),
            ("a.start().await;", false),
            ("b.start().await;", false),
            ("x.save().await;", false),
        ] {
            let text = format!("{own}async fn f(a: A, b: B) {{\n    {call}\n}}\n");
            let differ = run(&text, true).differ;
            let found = differ
                .iter()
                .any(|(line, what)| *line == 12 && what == super::TWICE);
            assert_eq!(found, told, "{call}: {differ:?}");
        }
    }

    #[test]
    fn a_function_named_as_its_module_is_found() {
        let out = new("mod a {\n    pub async fn a() {}\n}\nuse a::a;\nasync fn f() {\n    a().await;\n    a::a().await;\n}\n");
        assert!(out.contains("    a();\n    a::a();\n"), "{out}");
    }

    #[test]
    fn aliases_in_a_circle_end() {
        // Two systems' types, read as one.
        let out = new("type A = B;\ntype B = A;\nasync fn f(a: A) {\n    a.b().await;\n}\n");
        assert!(out.contains("a.b().wait_task();"), "{out}");
    }

    #[test]
    fn what_cfg_picks_is_not_known() {
        let own = "struct A;\nimpl A {\n    fn stop(&self) -> JoinHandle<()> {}\n}\nstruct B;\nimpl B {\n    async fn stop(&self) {}\n}\n#[cfg(unix)]\ntype C = A;\n#[cfg(windows)]\ntype C = B;\nstruct D {\n    #[cfg(unix)]\n    a: A,\n    #[cfg(windows)]\n    a: B,\n    b: B,\n}\n";
        for (code, wanted) in [
            ("c.stop().await;", "c.stop().wait_task();"),
            ("d.a.stop().await;", "d.a.stop().wait_task();"),
            ("d.b.stop().await;", "d.b.stop();"),
            (
                "#[cfg(unix)]\n    let e = A;\n    #[cfg(windows)]\n    let e = B;\n    e.stop().await;",
                "e.stop().wait_task();",
            ),
        ] {
            let text = format!("{own}async fn f(c: C, d: D) {{\n    {code}\n}}\n");
            let out = new(&text);
            assert!(out.contains(&format!("    {wanted}\n}}")), "{code}: {out}");
        }
    }

    #[test]
    fn a_method_the_project_puts_on_a_crates_type_may_give_a_task() {
        let own = "use std::sync::Arc;\nuse tokio::sync::{mpsc::Sender, oneshot, watch, Semaphore};\nuse tokio::task::JoinHandle;\ntrait T {\n    fn flush(&self) -> JoinHandle<()>;\n    fn wait_for(&self) -> JoinHandle<()>;\n}\nimpl T for Sender<u8> {}\ntrait U {\n    fn acquire(&self) -> JoinHandle<()>;\n}\nimpl U for Arc<Semaphore> {\n    fn acquire(&self) -> JoinHandle<()> {}\n}\n";
        for (code, wanted) in [
            ("Sender::flush(&t).await;", "Sender::flush(&t).wait_task();"),
            ("o.wait_for().await;", "o.wait_for().wait_task();"),
            ("s.acquire().await;", "s.acquire().wait_task();"),
        ] {
            let text = format!("{own}async fn f(t: Sender<u8>, o: oneshot::Receiver<u8>, w: watch::Receiver<u8>, s: Arc<Semaphore>) {{\n    {code}\n}}\n");
            let out = new(&text);
            assert!(out.contains(&format!("    {wanted}\n}}")), "{code}: {out}");
        }
    }

    #[test]
    fn what_cfg_takes_away_hides_nothing() {
        let own = "mod real {\n    pub struct C;\n    impl C {\n        pub fn stop(&self) -> JoinHandle<()> {}\n    }\n    pub fn go() -> JoinHandle<()> {}\n    pub async fn one() -> JoinHandle<()> {}\n    pub async fn two() -> JoinHandle<()> {}\n}\nmod other {\n    pub struct D;\n    impl D {\n        pub async fn stop(&self) {}\n    }\n}\nstruct P;\nimpl Deref for P {\n    fn deref(&self) -> &Q {}\n}\n#[cfg(windows)]\nimpl P {\n    async fn stop(&self) {}\n}\nuse other::D;\n#[cfg(unix)]\nuse real::*;\n#[cfg(windows)]\nuse other::D as C;\n#[cfg(windows)]\nasync fn go() {}\n#[cfg(unix)]\nuse real::one as start;\n#[cfg(windows)]\nuse real::two as start;\n";
        for (code, wanted) in [
            ("c.stop().await;", "c.stop().wait_task();"),
            ("p.stop().await;", "p.stop().wait_task();"),
            ("d.stop().await;", "d.stop();"),
            ("go().await;", "go().wait_task();"),
            (
                "#[cfg(unix)]\n    let e: C = x();\n    #[cfg(windows)]\n    let e: D = y();\n    e.stop().await;",
                "e.stop().wait_task();",
            ),
            ("start().await;", "start().wait_task();"),
        ] {
            let text = format!("{own}async fn f(c: C, d: D, p: P) {{\n    {code}\n}}\n");
            let out = run(&text, true);
            assert!(out.text.contains(&format!("    {wanted}\n}}")), "{code}: {}", out.text);
            let told = out.differ.iter().any(|(_, what)| what == super::TWICE);
            assert_eq!(told, code.starts_with("start"), "{code}");
        }
    }

    #[test]
    fn cfg_on_a_module_is_on_what_is_in_it() {
        let own = "mod common {\n    pub mod conn {\n        pub fn stop() -> JoinHandle<()> {}\n    }\n}\n#[cfg(windows)]\nmod imp {\n    pub mod conn {\n        pub async fn stop() {}\n    }\n}\n#[cfg(unix)]\nmod imp {\n    pub use super::common::*;\n}\nstruct A;\ntrait T {\n    fn end(&self) -> impl Future<Output = ()> {}\n    fn go(&self) -> impl Future<Output = ()>;\n}\n#[cfg(windows)]\nmod win {\n    impl super::T for super::A {\n        async fn end(&self) {}\n        async fn go(&self) {}\n    }\n}\n";
        for (code, wanted) in [
            ("imp::conn::stop().await;", "imp::conn::stop().wait_task();"),
            ("a.end().await;", "a.end().wait_task();"),
            (
                "#[cfg(unix)]\n    async fn h() {}\n    #[cfg(windows)]\n    async fn h() {}\n    h().await;",
                "h();",
            ),
        ] {
            let text = format!("{own}async fn f(a: A) {{\n    {code}\n}}\n");
            let out = new(&text);
            assert!(out.contains(&format!("    {wanted}\n}}")), "{code}: {out}");
        }
    }

    #[test]
    fn a_future_that_goes_on_does_not_compile() {
        for (code, wanted) in [
            (
                "let mut a = Box::pin(g());\n    tokio::time::timeout(d, &mut a).await;",
                "(&mut a).resume()",
            ),
            (
                "let mut a = Box::pin(g());\n    (&mut a).await;",
                "(&mut a).resume()",
            ),
            (
                "let mut a = tokio::spawn(g());\n    (&mut a).await;",
                "(&mut a).wait_task()",
            ),
            (
                "let mut a = Box::pin(g());\n    keep(1, &mut a).await;",
                "keep(1, (&mut a).resume())",
            ),
            (
                "let mut a = Box::pin(g());\n    let b = &mut *a;",
                "let b = (&mut *a).resume();",
            ),
        ] {
            let out = run(
                &format!("async fn g() {{}}\nasync fn f() {{\n    {code}\n}}\n"),
                true,
            );
            assert!(out.text.contains(wanted), "{code}: {}", out.text);
            let told = out.differ.iter().any(|(_, what)| what == super::RESUMED);
            assert_eq!(told, wanted.contains("resume"), "{code}");
        }
    }

    #[test]
    fn the_time_of_a_kept_timer_runs_from_when_it_is_made() {
        for (work, wanted) in [
            ("sleep(d)", "{ let a0 = tokio::time::after(d); move || tokio::time::sleep_until(a0) }"),
            (
                "timeout(d, async { 1 })",
                "{ let (a0, a1) = (tokio::time::after(d), || { 1 }); move || tokio::time::timeout_at(a0, a1) }",
            ),
            (
                "timeout(d, a0)",
                "{ let (a0, a1) = (tokio::time::after(d), a0); move || tokio::time::timeout_at(a0, a1) }",
            ),
            (
                "timeout(made().await, rx)",
                "{ let (a0, a1) = (tokio::time::after(made()()), move || rx.wait_task()); move || tokio::time::timeout_at(a0, a1) }",
            ),
            (
                "timeout(d, rx)",
                "{ let (a0, a1) = (tokio::time::after(d), move || rx.wait_task()); move || tokio::time::timeout_at(a0, a1) }",
            ),
        ] {
            let out = new(&format!(
                "fn made() -> BoxFuture<'static, u8> {{ x() }}\nasync fn f() {{\n    let a0 = async {{ 1 }};\n    let mut a = Box::pin(tokio::time::{work});\n    loop {{\n        tokio::select! {{\n            _ = &mut a => break,\n            _ = g() => {{}}\n        }}\n    }}\n}}\n"
            ));
            assert!(out.contains(&format!("kept_tasks.task({wanted})")), "{out}");
        }
    }

    #[test]
    fn a_kept_notified_listens_from_when_it_is_made() {
        let later = "{ let a0 = n.listen(); move || a0.wait_task() }";
        for (code, wanted) in [
            ("tokio::join!(g(), n.notified());", format!("join2(|| g(), {later})")),
            ("let a = n.notified();\n    a.await;", "let a = n.listen();\n    a.wait_task();".into()),
            ("n.notified().await;", "n.notified();".into()),
            (
                "tokio::join!(g(), tokio::time::sleep(d));",
                "join2(|| g(), { let a0 = tokio::time::after(d); move || tokio::time::sleep_until(a0) })".into(),
            ),
            (
                "tokio::join!(g(), futures::future::join_all(v.iter().map(|d| h(d))));",
                "join2(|| g(), { let a0 = v.iter().map(|d| move || h(d)).collect::<Vec<_>>(); move || futures::future::join_all(a0) })".into(),
            ),
            (
                "tokio::join!(g(), futures::future::join_all(v.iter().map(|d| s.run(k(d)))));",
                "{ let a0 = v.iter().map(|d| { let (a0, a1) = (&s, k(d)); move || a0.run(a1) }).collect::<Vec<_>>(); move".into(),
            ),
            (
                "tokio::join!(g(), futures::future::join_all(v.iter().map(|d| h(d)).collect::<Vec<_>>()));",
                "{ let a0 = v.iter().map(|d| move || h(d)).collect::<Vec<_>>(); move".into(),
            ),
            (
                "let n = m.get(&1).unwrap();\n    tokio::join!(g(), n.notified());",
                format!("join2(|| g(), {later})"),
            ),
            (
                "tokio::join!(g(), futures::future::join_all(v));",
                "{ let a0 = v.into_iter().collect::<Vec<_>>(); move || futures::future::join_all(a0) }".into(),
            ),
            (
                "let mut a = Box::pin(n.notified());\n    tokio::select! { _ = &mut a => {}, _ = g() => {} }",
                format!("kept_tasks.task({later})"),
            ),
        ] {
            let out = new(&format!(
                "use tokio::sync::Notify;\nstruct S;\nimpl S {{\n    async fn run(&self, a: u8) {{}}\n    async fn notified(&self) {{}}\n}}\nasync fn g() {{}}\nasync fn h(d: &u8) {{}}\nasync fn f(n: &Notify) {{\n    {code}\n}}\n"
            ));
            assert!(out.contains(&wanted), "{code}: {out}");
        }
    }

    #[test]
    fn a_generic_callback_in_a_field_gives_a_closure() {
        let out = new("struct W<F> {\n    run: F,\n}\nimpl<F, G> W<F>\nwhere\n    F: Fn(u8) -> G,\n    G: Future<Output = u8>,\n{\n    async fn go(&self) -> u8 {\n        (self.run)(4).await\n    }\n    async fn on(&self, g: G) -> u8 {\n        g.await\n    }\n}\n");
        assert!(out.contains("(self.run)(4)()"), "{out}");
        assert!(out.contains("        g()\n"), "{out}");
    }

    #[test]
    fn a_unit_value_is_made_before_the_closure() {
        let out = new(
            "struct G;\nimpl Drop for G {}\nasync fn hold(g: G) {}\nfn f() {\n    let a = hold(G);\n    drop(a);\n}\n",
        );
        assert!(
            out.contains("let a = { let a0 = G; move || hold(a0) };"),
            "{out}"
        );
    }

    #[test]
    fn tasks_are_waited_for() {
        for (old, wanted) in [
            (
                "let a = tokio::spawn(async move { 1 });\n    a.await.unwrap();",
                "let a = tokio::spawn(move || { 1 });\n    a.wait_task().unwrap();",
            ),
            (
                "tokio::task::spawn_blocking(move || 1).await;",
                "tokio::task::spawn_blocking(move || 1).wait_task();",
            ),
            (
                "s.task.take().unwrap().await;",
                "s.task.take().unwrap().wait_task();",
            ),
            ("(&mut s.task).await;", "(&mut s.task).wait_task();"),
            (
                "assert!(s.await.is_ok());",
                "assert(s.wait_task().is_ok());",
            ),
            (
                "if let Some(f) = x { f.await }",
                "if let Some(f) = x { f.wait_task() }",
            ),
        ] {
            assert_eq!(body(old), wanted, "{old}");
        }
    }

    #[test]
    fn what_tokio_gives_waits_by_itself() {
        // Project functions of the same names tell nothing about tokio's.
        let own = "use tokio::fs;\nuse tokio_util::sync::CancellationToken;\nfn open(p: u8) -> JoinHandle<()> {\n    x(p)\n}\n\
                   struct S;\nimpl S {\n    fn next_entry(&self) -> JoinHandle<()> {\n        x(1)\n    }\n    fn metadata(&self) -> JoinHandle<()> {\n        x(1)\n    }\n    fn open(&self) -> JoinHandle<()> {\n        x(1)\n    }\n}\n\
                   async fn f(p: P, token: CancellationToken) -> R {\n    AT\n}\n";
        for (old, wanted) in [
            (
                "let mut all = fs::read_dir(p).await?;\n    while let Some(e) = all.next_entry().await? {}",
                "let mut all = fs::read_dir(p)?;\n    while let Some(e) = all.next_entry()? {}",
            ),
            (
                "let file = fs::OpenOptions::new().append(true).open(&p).await?;\n    file.metadata().await?;",
                "let file = fs::OpenOptions::new().append(true).open(&p)?;\n    file.metadata()?;",
            ),
            ("s.metadata().await;", "s.metadata().wait_task();"),
            (
                "token.child_token().run_until_cancelled(rx.recv()).await;",
                "token.child_token().run_until_cancelled(|| rx.recv());",
            ),
        ] {
            let out = new(&own.replace("AT", old));
            assert!(out.contains(wanted), "{old}\n{out}");
        }
        for (old, wanted) in [
            (
                "while let Ok(Some(e)) = all.next_entry().await {}",
                "while let Ok(Some(e)) = all.next_entry() {}",
            ),
            ("out.write_u32_le(1).await?;", "out.write_u32_le(1)?;"),
            (
                "CELL.get_or_init(|| async { 1 }).await;",
                "CELL.get_or_init(|| { 1 });",
            ),
            (
                "let stop = token.cancelled();\n    tokio::pin!(stop);\n    loop { tokio::select! { _ = &mut stop => break, _ = rx.recv() => {} } }",
                "let mut stop = token.listen();\n    loop { match tokio::select2(|| { Some((&mut stop).wait_task()) }, || { Some(rx.recv()) }) { tokio::Select2::A(_) => break, tokio::Select2::B(_) => {} } }",
            ),
            (
                "tokio::time::timeout_at(at, out.read(&mut buf)).await;",
                "tokio::time::timeout_at(at, || out.read(&mut buf));",
            ),
            (
                "#[cfg(unix)]\n    let a = async { 1 };\n    #[cfg(not(unix))]\n    let a = std::future::pending::<u8>();\n    a.await;",
                "#[cfg(unix)]\n    let a = || { 1 };\n    #[cfg(not(unix))]\n    let a = || tokio::pending::<u8>();\n    a();",
            ),
            (
                "tracker.spawn(token.cancelled_owned());",
                "tracker.spawn(move || token.cancelled_owned());",
            ),
            (
                "ID.scope(id(), async { 1 }).await;",
                "ID.scope(id(), || { 1 });",
            ),
            (
                "tokio::spawn(ID.scope(id(), async { 1 }));",
                "tokio::spawn({ let (a0, a1) = (id(), || { 1 }); move || ID.scope(a0, a1) });",
            ),
            (
                "futures::stream::iter(v).fold(0, |a, _| async move { a }).await;",
                "futures::stream::iter(v).fold(0, move |a, _| { a });",
            ),
        ] {
            assert_eq!(body(old), wanted, "{old}");
        }
    }

    #[test]
    fn a_pinned_stream_is_a_box() {
        let old = "use std::pin::Pin;\ntype Body = Pin<Box<dyn Stream<Item = u8> + Send>>;\nfn body() -> Body {\n    Box::pin(futures::stream::iter([1]).map(f))\n}\n";
        let out = new(old);
        assert!(
            out.contains("type Body = Box<dyn Stream<Item = u8> + Send>;"),
            "{out}"
        );
        assert!(
            out.contains("Box::new(futures::stream::iter([1]).map(f))"),
            "{out}"
        );
    }

    #[test]
    fn a_stream_that_would_keep_its_future_is_told() {
        let told = |text: &str| {
            let out = run(&format!("fn f() {{\n    {text}\n}}\n"), true);
            out.differ
                .iter()
                .any(|(_, why)| why == crate::behaviour::LOST)
        };
        assert!(told("s.then(|n| async move { wait(n).await });"));
        assert!(told(
            "futures::stream::unfold(rx, |mut rx| async move { rx.recv().await });"
        ));
        assert!(!told("s.then(|n| async move { n });"));
        assert!(!told("s.for_each(|n| async move { wait(n).await });"));
    }

    #[test]
    fn a_round_that_may_be_lost_is_told() {
        let told = |text: &str| {
            let out = run(&format!("async fn f() {{\n    {text}\n}}\n"), true);
            out.differ.iter().any(|(_, why)| why == super::ROUND)
        };
        assert!(told("let mut s = s.map(g).buffer_unordered(2);"));
        assert!(told("s.buffered(2).next().await;"));
        assert!(!told(
            "let v: Vec<u8> = s.map(g).buffered(2).collect().await;"
        ));
    }

    #[test]
    fn calls_kept_as_futures_become_closures() {
        for (old, wanted) in [
            ("tokio::spawn(work(s, 1));", "tokio::spawn(move || work(s, 1));"),
            ("tokio::spawn(work(s.clone(), n()));",
             "tokio::spawn({ let (a0, a1) = (s.clone(), n()); move || work(a0, a1) });"),
            ("tauri::async_runtime::spawn(s.clone().run_all(1));",
             "tauri::async_runtime::spawn({ let (a0, a1) = (s.clone(), 1); move || a0.run_all(a1) });"),
            ("tokio::spawn(s.clone().edit_all());",
             "tokio::spawn({ let mut a0 = s.clone(); move || a0.edit_all() });"),
            ("let a = t.run_all(1);\n    a.await;", "let a = || t.run_all(1);\n    a();"),
            ("tokio::time::timeout(d, (s).stop(n())).await;",
             "tokio::time::timeout(d, { let (a0, a1) = (&(s), n()); move || a0.stop(a1) });"),
            ("tokio::time::timeout(d, s.v[0].edit_all()).await;",
             "tokio::time::timeout(d, { let a0 = &mut s.v[0]; move || a0.edit_all() });"),
            ("let a = t.run_all(n());\n    a.await;",
             "let a = { let (a0, a1) = (&t, n()); move || a0.run_all(a1) };\n    a();"),
            ("let a = t.db.query(\"q\");\n    tokio::join!(a, g());",
             "let a = || t.db.query(\"q\");\n    tokio::join2(a, || g());"),
            ("let a = tokio::join!(s.stop(1), work(s, n())).0;",
             "let a = tokio::join2(|| s.stop(1), { let (a0, a1) = (s, n()); move || work(a0, a1) }).0;"),
            ("tokio::time::timeout(d, s.stop(1)).await;", "tokio::time::timeout(d, || s.stop(1));"),
            ("tokio::time::timeout(d, rx).await;", "tokio::time::timeout(d, || rx.wait_task());"),
            ("tokio::time::timeout(d, async { 1 }).await;", "tokio::time::timeout(d, || { 1 });"),
            ("futures::future::join_all(v.iter().map(|d| t.stop(d))).await;",
             "futures::future::join_all(v.iter().map(|d| move || t.stop(d)));"),
            ("let v = v.map(|d| {\n        tokio::spawn(async move { d })\n    });\n    futures::future::join_all(v).await;",
             "let v = v.map(|d| {\n        tokio::spawn(move || { d })\n    });\n    futures::future::join_all(v.map(|task| move || task.wait_task()));"),
        ] {
            assert_eq!(body(old), wanted, "{old}");
        }
    }

    #[test]
    fn the_trait_for_boxed_closures_comes_in_where_it_is_used() {
        let old = "//! Doc.\nuse a::B;\nmod m {\n    fn f() {}\n    async fn g(x: B) {\n        x.f.await;\n    }\n}\n";
        let wanted = "//! Doc.\nuse a::B;\nmod m {\n    use tokio::WaitTask;\n    fn f() {}\n    fn g(x: B) {\n        x.f.wait_task();\n    }\n}\n";
        assert_eq!(new(old), wanted);
        let old = "mod m { async fn g(x: B) { x.f.await; } }\n";
        let wanted = "mod m { use tokio::WaitTask;\nfn g(x: B) { x.f.wait_task(); } }\n";
        assert_eq!(new(old), wanted);
    }

    #[test]
    fn what_may_be_a_task_or_a_closure_is_waited_for() {
        for (old, wanted) in [
            ("for h in hooks {\n        h(2).await;\n    }", "for h in hooks {\n        h(2).wait_task();\n    }"),
            ("(s.run)(1).await;", "(s.run)(1).wait_task();"),
            ("let _ = all.remove(0).await;", "let _ = all.remove(0).wait_task();"),
            ("let _ = cache.remove(&k).await;", "let _ = cache.remove(&k);"),
            ("let _ = cache.remove(\"k\").await;", "let _ = cache.remove(\"k\");"),
            ("let _ = all.remove(i).await;", "let _ = all.remove(i).wait_task();"),
            ("let c: Cache<u8, u8> = made;\n    let _ = c.remove(k).await;",
             "let c: Cache<u8, u8> = made;\n    let _ = c.remove(k);"),
            ("let c: Cache<u8, ()> = made;\n    c.insert(k, ()).await;",
             "let c: Cache<u8, ()> = made;\n    c.insert(k, ());"),
            ("let h = all.remove(0);\n    h.await;", "let h = all.remove(0);\n    h.wait_task();"),
            ("let _ = rt::spawn(x).await;", "let _ = rt::spawn(x).wait_task();"),
            ("for h in hooks {\n        tokio::time::timeout(d, h(2)).await;\n    }",
             "for h in hooks {\n        tokio::time::timeout(d, { let a0 = h(2); move || a0.wait_task() });\n    }"),
            ("tokio::spawn(all.remove(0));",
             "tokio::spawn({ let a0 = all.remove(0); move || a0.wait_task() });"),
            ("let _ = std::mem::replace(&mut a, b).await;", "let _ = std::mem::replace(&mut a, b).wait_task();"),
            ("let _ = a.unwrap_or_else(|| b).await;", "let _ = a.unwrap_or_else(|| b).wait_task();"),
            ("let r = q();\n    if let Some(r) = r.await {}", "let r = || q();\n    if let Some(r) = r() {}"),
            ("let r = rx.recv();\n    r.await;", "let mut r = || rx.recv();\n    r();"),
            ("let r = q();\n    for r in r.await {}", "let r = || q();\n    for r in r() {}"),
            ("let a = work(Guard { n: 1 }, 1);\n    a.await;",
             "let a = { let (a0, a1) = (Guard { n: 1 }, 1); move || work(a0, a1) };\n    a();"),
            // Only the second `h` is awaited.
            ("{\n        let h = std::thread::spawn(g);\n        let _ = &h;\n    }\n    let h = q();\n    h.await;",
             "{\n        let h = std::thread::spawn(g);\n        let _ = &h;\n    }\n    let h = || q();\n    h();"),
            ("let h = q(1);\n    let h = q(h);\n    h.await;", "let h = || q(1);\n    let h = || q(h);\n    h();"),
            // Made here, since dropping it may do something.
            ("let a = work(Guard(1), 1);\n    a.await;",
             "let a = { let (a0, a1) = (Guard(1), 1); move || work(a0, a1) };\n    a();"),
        ] {
            assert_eq!(body(old), wanted, "{old}");
        }
        let start = "mod server {\n    pub fn start(a: u8) -> JoinHandle<()> {\n        x(a)\n    }\n}\nasync fn f() {\n    let h = server::start(1);\n    h.await;\n}\n";
        let out = new(start);
        assert!(
            out.contains("let h = server::start(1);\n    h.wait_task();"),
            "{out}"
        );
    }

    #[test]
    fn a_name_is_told_by_what_it_belongs_to() {
        let own = "struct A;\nstruct B;\nimpl A {\n    async fn run(&self) {}\n    async fn start(&self) {}\n    async fn go(&self) {\n        AT\n    }\n}\n\
                   impl B {\n    fn run(&self) {}\n    fn give(&self) -> Task {\n        x()\n    }\n}\n\
                   type Task = JoinHandle<()>;\nfn start(a: u8) -> Task {\n    x(a)\n}\n\
                   mod a {\n    pub async fn load() {}\n}\nmod b {\n    pub fn load() -> Task {\n        x()\n    }\n}\n\
                   mod rt {\n    pub use tokio::task::spawn;\n    pub use tokio::time;\n    pub use tokio::time::sleep;\n}\n";
        for (old, wanted) in [
            ("self.run().await;", "self.run();"),
            ("let _ = self.run();", "let _ = || self.run();"),
            ("Self::run(self).await;", "Self::run(self);"),
            ("B::run(b).await;", "B::run(b).wait_task();"),
            ("a::load().await;", "a::load();"),
            ("b::load().await;", "b::load().wait_task();"),
            ("start(1).await;", "start(1).wait_task();"),
            (
                "let h = start(1);\n        h.await;",
                "let h = start(1);\n        h.wait_task();",
            ),
            ("b.give().await;", "b.give().wait_task();"),
            ("rt::sleep(d).await;", "rt::sleep(d);"),
            (
                "crate::rt::time::sleep(d).await;",
                "crate::rt::time::sleep(d);",
            ),
            (
                "rt::spawn(async { 1 }).await;",
                "rt::spawn(|| { 1 }).wait_task();",
            ),
            (
                "let two = async |n: i32| n * 2;\n        two(2).await;",
                "let two = |n: i32| n * 2;\n        two(2);",
            ),
            (
                "let one = |n| A.start(n);\n        one(1).await;",
                "let one = |n| A.start(n);\n        one(1);",
            ),
            (
                "let one = |n| A.start(n);\n        let f = one(1);\n        f.await;",
                "let one = |n| A.start(n);\n        let f = || one(1);\n        tokio::once(f)();",
            ),
        ] {
            let out = new(&own.replace("AT", old));
            assert!(
                out.contains(&format!("fn go(&self) {{\n        {wanted}\n    }}")),
                "{old}\n{out}"
            );
        }
    }

    #[test]
    fn a_name_is_looked_up_where_it_is_used() {
        let task = "-> JoinHandle<()> {\n    x()\n}";
        let client = "mod client {\n    pub async fn start() {}\n}\n";
        let main = "async fn main() {\n    start().await;\n}\n";
        for text in [
            format!("{client}fn start() {task}\nmod two {{\n    use crate::client::start;\n    async fn go() {{\n        start().await;\n    }}\n}}\n{main}"),
            format!("{client}use client::start;\nasync fn main() {{\n    fn start() {task}\n    start().await;\n}}\n"),
            format!("{client}use crate::server::*;\nfn other() {{\n    fn start() {task}\n}}\n{main}"),
            format!("mod a {{\n    pub mod server {{\n        pub use crate::worker::start;\n    }}\n}}\nmod b {{\n    pub mod server {{\n        pub async fn start() {{}}\n    }}\n}}\nmod worker {{\n    pub fn start() {task}\n}}\nasync fn main() {{\n    a::server::start().await;\n}}\n"),
            format!("trait W {{\n    fn start(&self) {task}\n}}\nmod b {{\n    impl Conn {{\n        async fn start(&self) {{}}\n    }}\n    struct Conn;\n}}\nstruct Conn;\nimpl Conn {{\n    async fn main(&self) {{\n        self.start().await;\n    }}\n}}\n"),
            format!("struct A;\nimpl A {{\n    fn start() {task}\n}}\nasync fn start() {{}}\nasync fn main() {{\n    <A>::start().await;\n}}\n"),
        ] {
            let out = new(&text);
            let main = &out[out.find("fn main").expect("main")..];
            assert!(main.contains("start().wait_task()"), "{out}");
        }
        let two = "fn start() {}\nmod two {\n    use crate::client::start;\n    async fn go() {\n        start().await;\n    }\n}\n";
        let out = new(&format!("{client}{two}"));
        assert!(out.contains("        start();"), "{out}");
        let super_star = "async fn start() {}\nmod tests {\n    use super::*;\n    async fn go() {\n        start().await;\n    }\n}\nmod other {\n    fn start() {}\n}\n";
        let out = new(super_star);
        assert!(out.contains("        start();"), "{out}");
    }

    /// `Result` may be the project's alias, whose `Ok` need not hold its parameter.
    #[test]
    fn an_alias_named_result_is_followed() {
        let own = "mod k {\n    pub struct Box<T>(pub T);\n    pub type Result<T> = std::result::Result<Box<T>, String>;\n}\nuse k::Result;";
        let types = "pub struct Db;\nimpl Db {\n    pub async fn save(&self) {}\n}\n\
                     pub struct Page<T>(T);\nimpl<T> Page<T> {\n    pub fn save(&self) -> JoinHandle<()> {\n        x()\n    }\n}\n";
        for (alias, waits) in [
            (
                "type Result<T> = std::result::Result<Page<T>, String>;",
                true,
            ),
            (
                "type Option<T> = std::option::Option<Page<T>>;\ntype Result<T> = Option<T>;",
                true,
            ),
            ("type Result<E, T> = std::result::Result<T, E>;", true),
            (
                "type Result<T, E = String> = std::result::Result<T, E>;",
                false,
            ),
            (
                "type Result<T> = std::result::Result<std::sync::Arc<T>, String>;",
                false,
            ),
            (
                "type Other<T> = std::result::Result<T, String>;\ntype Result<T> = Other<T>;",
                false,
            ),
            ("", false),
            (own, true),
        ] {
            for (body, wait) in [
                (
                    "if let Ok(p) = load() {\n        p.save().await;\n    }",
                    "p.save()",
                ),
                ("let p = load()?;\n    p.save().await;", "p.save()"),
            ] {
                let out = new(&format!(
                    "{types}{alias}\nfn load() -> Result<Db> {{\n    y()\n}}\nasync fn main() {{\n    {body}\n}}\n"
                ));
                let main = &out[out.find("fn main").expect("main")..];
                let plain = main.contains(&format!("{wait};"));
                assert_eq!(plain, !waits, "{alias}\n{out}");
            }
        }
    }

    #[test]
    fn a_name_is_followed_to_where_it_is_defined() {
        let task = "{\n        x()\n    }";
        for (text, wanted) in [
            // Through the globs of its own modules, of a crate, and of a block.
            ("mod prelude {\n    pub use tokio::spawn;\n}\nuse prelude::*;\nasync fn main() {\n    spawn(async {}).await;\n}\n".to_string(), "spawn(|| {}).wait_task()"),
            ("use tokio::spawn;\nmod jobs {\n    use crate::*;\n    async fn main() {\n        spawn(async {}).await;\n    }\n}\n".to_string(), "spawn(|| {}).wait_task()"),
            ("use tokio::task::*;\nasync fn main() {\n    spawn(async {}).await;\n}\n".to_string(), "spawn(|| {}).wait_task()"),
            ("use tokio::spawn;\nasync fn main() {\n    {\n        use std::thread::spawn;\n        spawn(g);\n    }\n    spawn(async {}).await;\n}\n".to_string(), "    spawn(|| {}).wait_task()"),
            // To the standard library.
            ("use std::fs::*;\nmod store {\n    pub async fn remove_file() {}\n}\nfn main() {\n    let _ = remove_file(p);\n}\n".to_string(), "let _ = remove_file(p);"),
            ("async fn take() {}\nfn main() {\n    use std::mem::take;\n    let _ = take(v);\n}\n".to_string(), "let _ = take(v);"),
            ("mod util {\n    pub use std::mem::take;\n}\nmod other {\n    pub async fn take() {}\n}\nfn main() {\n    let _ = util::take(v);\n}\n".to_string(), "let _ = util::take(v);"),
            ("struct W;\nimpl W {\n    async fn flush(&self) {}\n}\nimpl Done for std::io::BufWriter<File> {\n    fn main(&mut self) {\n        let _ = self.flush();\n    }\n}\n".to_string(), "let _ = self.flush();"),
            // To a type.
            ("struct C;\nimpl C {\n    async fn send(&self) {}\n}\nfn main() {\n    let (tx, rx) = channel();\n    let notify = |n| tx.send(n);\n    let _ = notify(7);\n}\n".to_string(), "let _ = notify(7);"),
            (format!("struct A;\nstruct B;\nimpl A {{\n    async fn start(&self) -> JoinHandle<()> {task}\n}}\nimpl B {{\n    fn start(&self) -> u8 {task}\n}}\nasync fn main(b: &std::sync::Arc<A>) {{\n    let _ = b.start().await;\n}}\n"), "let _ = b.start();"),
            (format!("struct Pool {{\n    n: u8,\n}}\nstruct App {{\n    pool: Pool,\n}}\nimpl Pool {{\n    fn new() -> Result<Self, E> {task}\n    async fn spawn(&self) -> u8 {task}\n}}\nasync fn main(app: App) {{\n    let p = Pool::new()?;\n    p.spawn().await + app.pool.spawn().await;\n}}\n"), "p.spawn() + app.pool.spawn();"),
            (format!("trait Job {{\n    fn start(&self) -> JoinHandle<()> {task}\n}}\nstruct A;\nimpl Job for A {{}}\nstruct B;\nimpl B {{\n    async fn start(&self) {{}}\n}}\nasync fn main() {{\n    A.start().await;\n    B.start().await;\n}}\n"), "A.start().wait_task();\n    B.start();"),
        ] {
            let out = new(&text);
            let main = &out[out.find("fn main").expect("main")..];
            assert!(main.contains(wanted), "{wanted}\n{out}");
        }
    }

    #[test]
    fn the_standard_library_is_not_the_project() {
        let own = "mod fs {\n    pub async fn remove_file() {}\n}\n";
        for (head, call) in [
            ("", "std::fs::remove_file(p)"),
            ("use std::fs as sf;\n", "sf::remove_file(p)"),
        ] {
            let out = new(&format!(
                "{own}{head}fn main() {{\n    let _ = {call};\n}}\n"
            ));
            assert!(out.contains(&format!("let _ = {call};")), "{out}");
        }
    }

    #[test]
    fn a_closure_that_waits_and_is_not_awaited_is_reported() {
        let out = run(
            "fn f() {\n    let two = async |n: u8| n;\n    two(8);\n}\n",
            true,
        );
        assert_eq!(out.differ.len(), 1, "{:?}", out.differ);
        assert_eq!(out.differ[0].0, 3);
        let out = body("let go = |f| rt.spawn(f);\n    go(1).await;");
        assert_eq!(out, "let go = |f| rt.spawn(f);\n    go(1).wait_task();");
    }

    #[test]
    fn what_may_not_wait_does_not() {
        for (old, wanted) in [
            // Another type's method of that name.
            ("let _ = out.run_all(1);", "let _ = out.run_all(1);"),
            ("let a = tokio::time::sleep(d);\n    a.await;",
             "let a = { let a0 = tokio::time::after(d); move || tokio::time::sleep_until(a0) };\n    a();"),
            ("let a = tokio::time::timeout(d, tokio::time::sleep(e));\n    a.await;",
             "let a = { let (a0, a1) = (tokio::time::after(d), { let a0 = tokio::time::after(e); move || tokio::time::sleep_until(a0) }); move || tokio::time::timeout_at(a0, a1) };\n    a();"),
            // It listens from here on: a compile error, not a late start.
            ("let a = n.notified();\n    a.await;", "let a = n.listen();\n    a.wait_task();"),
            // An argument is made here, not when the work starts.
            ("let (a, b) = (work(s, 1), work(s, 2));\n    tokio::join!(a, b);",
             "let (a, b) = (|| work(s, 1), || work(s, 2));\n    tokio::join2(a, b);"),
            ("let a = work(c.clone(), 1);\n    c.set(2);\n    a.await;",
             "let a = { let (a0, a1) = (c.clone(), 1); move || work(a0, a1) };\n    c.set(2);\n    a();"),
        ] {
            assert_eq!(body(old), wanted, "{old}");
        }
    }

    #[test]
    fn a_wait_goes_only_where_the_call_is_surely_async() {
        let own = "fn work() -> JoinHandle<()> { x() }\nstruct A;\n";
        for (old, wanted) in [
            // `Vec::remove` beside the project's `remove`.
            ("impl A { async fn remove(&self, k: u32) {} }\nasync fn f() { hs.remove(0).await; }", "hs.remove(0).wait_task()"),
            // An outer block's function.
            ("async fn start() {}\nfn f() {\n    fn start() -> JoinHandle<()> { work() }\n    async fn go() { start().await; }\n}", "start().wait_task()"),
            ("async fn start() {}\nasync fn f() {\n    mod inner { pub fn start() -> JoinHandle<()> { crate::work() } }\n    use inner::start;\n    start().await;\n}", "start().wait_task()"),
            // What another module does not show.
            ("mod a { async fn start() {} }\nmod b { pub fn start() -> JoinHandle<()> { crate::work() } }\nasync fn f() {\n    use a::*;\n    use b::*;\n    start().await;\n}", "start().wait_task()"),
            // The pointer's own method, and a trait's.
            ("impl A { async fn go(&self) {} }\nimpl S for Arc<A> { fn go(&self) -> JoinHandle<()> { work() } }\nasync fn f(a: Arc<A>) { a.go().await; }", "a.go().wait_task()"),
            ("impl A { async fn go(&mut self) {} }\nimpl S for A { fn go(&self) -> JoinHandle<()> { work() } }\nasync fn f(a: A) { a.go().await; }", "a.go().wait_task()"),
            ("impl A { async fn go(&self) {} }\nimpl S for A { fn go(&self) -> JoinHandle<()> { work() } }\nasync fn f() { <A as S>::go(&A).await; }", "<A as S>::go(&A).wait_task()"),
            // A type parameter named like a type.
            ("impl A { async fn go(&self) {} }\ntrait S { fn go(&self) -> JoinHandle<()>; }\nasync fn f<A: S>(a: A) { a.go().await; }", "a.go().wait_task()"),
            // What gives any type.
            ("async fn f() { std::convert::identity(work()).await; }", "identity(work()).wait_task()"),
            ("impl<T> G<T> { fn first(&mut self) -> T { x() } }\nasync fn f() { g.first().await; }", "g.first().wait_task()"),
            // Surely one that waits.
            ("impl A { async fn go(&self) {} }\nstruct B;\nimpl B { fn go(&self) -> u8 { 1 } }\nasync fn f() { x.a.go().await; }", "{ x.a.go(); }"),
            ("async fn f() { x.gate.lock().await; }", "{ x.gate.lock(); }"),
        ] {
            let found = new(&format!("{own}{old}\n"));
            assert!(found.contains(wanted), "no {wanted} in {found}");
        }
    }

    #[test]
    fn a_call_on_another_value_is_kept_as_a_closure() {
        for (old, wanted) in [
            ("let a = s.stop(1);", "let a = || s.stop(1);"),
            ("let _ = s.stop(1);", "let _ = || s.stop(1);"),
        ] {
            let own = "struct S;\nimpl S {\n    async fn stop(&self, a: u8) {}\n}\n";
            let found = new(&format!("{own}fn f(s: S) {{\n    {old}\n}}\n"));
            assert!(found.contains(wanted), "no {wanted} in {found}");
        }
    }

    #[test]
    fn a_pinned_stream_only_needs_mut() {
        assert_eq!(
            body("let s = live();\n    futures::pin_mut!(s);\n    s.next().await;"),
            "let mut s = live();\n    s.next();"
        );
        // A pinned future is still to be waited for.
        let kept = body("let w = async { 1 };\n    tokio::pin!(w);");
        assert!(kept.contains("tokio::pin!(w)"), "{kept}");
    }

    #[test]
    fn types_of_futures_become_types_of_closures() {
        for (old, wanted) in [
            (
                "use std::future::Future;\ntype A<'a> = Pin<Box<dyn Future<Output = u8> + Send + 'a>>;\n",
                "type A<'a> = Box<dyn FnOnce() -> u8 + Send + 'a>;\n",
            ),
            (
                "async fn f<F, G>(run: F) -> u8\nwhere\n    F: Fn(u8) -> G,\n    G: std::future::Future<Output = u8>,\n{\n    run(1).await\n}\n",
                "fn f<F, G>(run: F) -> u8\nwhere\n    F: Fn(u8) -> G,\n    G: FnOnce() -> u8,\n{\n    run(1)()\n}\n",
            ),
            (
                "async fn f(a: impl Future<Output = Vec<u8>> + Send) {\n    a.await;\n}\n",
                "fn f(a: impl FnOnce() -> Vec<u8> + Send) {\n    a();\n}\n",
            ),
            (
                "fn f() {\n    g(|_| Box::pin(async { 1 }));\n}\n",
                "fn f() {\n    g(|_| Box::new(|| { 1 }) as Box<dyn FnOnce() -> _ + Send>);\n}\n",
            ),
            (
                "type H = Arc<dyn Fn(u8) -> BoxFuture<'static, u8> + Send>;\nasync fn f(h: &H, g: Arc<dyn Fn() -> BoxFuture<'static, u8>>) {\n    h(1).await;\n    g().await;\n    let k: H = m();\n    k(1).await;\n}\n",
                "type H = Arc<dyn Fn(u8) -> BoxFuture<'static, u8> + Send>;\nfn f(h: &H, g: Arc<dyn Fn() -> BoxFuture<'static, u8>>) {\n    h(1)();\n    g()();\n    let k: H = m();\n    k(1)();\n}\n",
            ),
        ] {
            assert_eq!(new(old), wanted);
        }
    }

    #[test]
    fn nothing_changes_without_the_package_or_for_other_things() {
        let text = "fn f() {\n    let a = async { 1 };\n    tokio::spawn(a);\n}\n";
        assert_eq!(run(text, false).text, text);
        for same in [
            "fn f() {\n    std::thread::spawn(g(1));\n    timeout(a, g());\n    Box::pin(1);\n}\n",
            "struct A {\n    a: Pin<Box<u8>>,\n    b: Box<dyn Fn() -> u8>,\n}\n",
        ] {
            assert_eq!(new(same), same);
        }
    }

    #[test]
    fn a_local_hides_a_function_only_after_it() {
        let text = "async fn run(a: u8) {}\nfn f() {\n    let run = |op| async move { run(op).await };\n    run(1).await;\n}\n";
        let wanted = "fn run(a: u8) {}\nfn f() {\n    let run = |op| move || { run(op) };\n    tokio::once(run(1))();\n}\n";
        assert_eq!(new(text), wanted);
    }
}
