//! What the functions of `tokio`, `tokio-util` and `axum-test` give that a program calls
//! methods of.

/// Whether `path` is of one of them.
pub fn is(path: &[String]) -> bool {
    (path.first()).is_some_and(|head| ["tokio", "tokio_util", "axum_test"].contains(&head.as_str()))
}

const SERVER: &str = "axum_test::TestServer";
const BUILDER: &str = "axum_test::TestServerBuilder";
const REQUEST: &str = "axum_test::TestRequest";

/// What an `.await` of a value of type `of` gives.
pub fn awaited(of: Vec<String>) -> Vec<String> {
    if of.join("::") == REQUEST {
        typed("axum_test::TestResponse")
    } else {
        of
    }
}

fn typed(path: &str) -> Vec<String> {
    path.split("::").map(str::to_string).collect()
}

/// The type of what the function `path` gives, and whether it is in a `Result`.
pub fn function(path: Vec<String>) -> Option<(Vec<String>, bool)> {
    if !is(&path) {
        return None;
    }
    if path.join("::") == "tokio::fs::read_dir" {
        return Some((typed("tokio::fs::ReadDir"), true));
    }
    let mut of = path;
    let name = of.pop()?;
    if of.join("::") == SERVER {
        return match name.as_str() {
            "builder" => Some((typed(BUILDER), false)),
            "new" | "new_with_config" => Some((of, false)),
            "try_new" | "try_new_with_config" => Some((of, true)),
            _ => None,
        };
    }
    if !of.last()?.starts_with(char::is_uppercase) || of.last()? == "Runtime" {
        return None;
    }
    match name.as_str() {
        "new" | "const_new" | "default" => Some((of, false)),
        "bind" | "connect" | "create" | "create_new" | "open" => Some((of, true)),
        _ => None,
    }
}

/// The same for a method `name` of the type `of`.
pub fn method(of: Vec<String>, name: &str) -> Option<(Vec<String>, bool)> {
    match (of.join("::").as_str(), name) {
        (BUILDER, "build") => Some((typed(SERVER), false)),
        (BUILDER, "try_build") => Some((typed(SERVER), true)),
        (BUILDER, "into_config") => None,
        (BUILDER, _) => Some((of, false)),
        (SERVER, "get" | "post" | "put" | "patch" | "delete" | "method") => {
            Some((typed(REQUEST), false))
        }
        (REQUEST, _) => Some((of, false)),
        ("tokio::fs::OpenOptions", "open") => Some((typed("tokio::fs::File"), true)),
        ("tokio::process::Command", "spawn") => Some((typed("tokio::process::Child"), true)),
        ("tokio::process::Command", "output" | "status") | ("tokio::fs::DirBuilder", "create") => {
            None
        }
        ("tokio::process::Command", name) if name.starts_with("get_") || name == "as_std" => None,
        // They give themselves.
        ("tokio::fs::OpenOptions" | "tokio::fs::DirBuilder" | "tokio::process::Command", _)
        | ("tokio_util::sync::CancellationToken", "child_token") => Some((of, false)),
        _ => None,
    }
}
