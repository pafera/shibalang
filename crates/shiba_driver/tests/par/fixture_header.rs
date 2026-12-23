//! A fixture's `//!` header: what it expects to print and how it is built.
//!
//! Shared by `#[path]` with `tests/run` (which owns the format) and
//! `tests/rust_habits` (which only reads the `//! stdout:` and `//! exit:`
//! lines, so a habit fixture can be run and compared once it declares them).
//!
//! ```text
//! //! stdout:
//! //! hi
//! //! exit: 0
//! ```

/// One fixture's expectations.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Expect {
    pub stdout: String,
    pub exit: i32,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub repeat: usize,
    pub release: bool,
    /// `//! panic: unwind`: built with `panic = "unwind"`.
    pub unwind: bool,
    /// `//! overflow-checks: false`: built with wrapping arithmetic.
    pub no_overflow_checks: bool,
    /// `//! target-cpu: NAME`: the profile's `target-cpu`.
    pub target_cpu: Option<String>,
    /// Why the fixture cannot run on wasm32-wasip1, if it cannot.
    pub wasm_skip: Option<String>,
    /// `//! windows: skip REASON`: why the fixture cannot run on Windows
    /// (a Unix-only behaviour, or a runtime feature docs/windows.md has not
    /// ported yet), if it cannot.
    pub windows_skip: Option<String>,
    /// `//! windows-llvm: skip REASON`: why the fixture's LLVM (release)
    /// builds cannot pass on Windows yet: they skip drops during a panic
    /// (docs/windows.md, "Panics in release builds"), if they cannot.
    pub windows_llvm_skip: Option<String>,
    /// `//! stderr: TEXT` lines: each TEXT must be in stderr.
    pub stderr: Vec<String>,
    /// `//! memory: GIB`: what the program may hold; [`MEMORY_GIB`] unless it says.
    pub memory: Option<u64>,
}

/// The memory a fixture's program may hold, in GiB, before it is killed.
pub const MEMORY_GIB: u64 = 1;

impl Expect {
    /// Whether the header names the output the fixture prints, which is what
    /// makes running and comparing it possible.
    #[must_use]
    pub fn declares_stdout(text: &str) -> bool {
        text.lines()
            .take_while(|line| line.starts_with("//!"))
            .any(|line| line.strip_prefix("//!").unwrap_or(line).trim() == "stdout:")
    }
}

/// The `//!` header's expectations.
#[must_use]
pub fn header(text: &str) -> Expect {
    let mut expect = Expect {
        repeat: 1,
        ..Expect::default()
    };
    let mut in_stdout = false;
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("//!") else {
            break;
        };
        let rest = rest.strip_prefix(' ').unwrap_or(rest);
        if let Some(code) = rest.strip_prefix("exit:") {
            expect.exit = code.trim().parse().expect("the exit code is a number");
            in_stdout = false;
            continue;
        }
        if let Some(list) = rest.strip_prefix("args:") {
            expect.args = list.split_whitespace().map(String::from).collect();
            in_stdout = false;
            continue;
        }
        if let Some(list) = rest.strip_prefix("env:") {
            for pair in list.split_whitespace() {
                let (name, value) = pair
                    .split_once('=')
                    .unwrap_or_else(|| panic!("`{pair}` is not NAME=VALUE"));
                expect.env.push((name.to_string(), value.to_string()));
            }
            in_stdout = false;
            continue;
        }
        if let Some(count) = rest.strip_prefix("repeat:") {
            expect.repeat = count.trim().parse().expect("the repeat count is a number");
            in_stdout = false;
            continue;
        }
        if let Some(why) = rest.strip_prefix("wasm: skip") {
            let why = why.trim();
            assert!(!why.is_empty(), "`//! wasm: skip` needs a reason");
            expect.wasm_skip = Some(why.to_string());
            in_stdout = false;
            continue;
        }
        if let Some(why) = rest.strip_prefix("windows-llvm: skip") {
            let why = why.trim();
            assert!(!why.is_empty(), "`//! windows-llvm: skip` needs a reason");
            expect.windows_llvm_skip = Some(why.to_string());
            in_stdout = false;
            continue;
        }
        if let Some(why) = rest.strip_prefix("windows: skip") {
            let why = why.trim();
            assert!(!why.is_empty(), "`//! windows: skip` needs a reason");
            expect.windows_skip = Some(why.to_string());
            in_stdout = false;
            continue;
        }
        if rest == "panic: unwind" {
            expect.unwind = true;
            in_stdout = false;
            continue;
        }
        if rest == "overflow-checks: false" {
            expect.no_overflow_checks = true;
            in_stdout = false;
            continue;
        }
        if let Some(text) = rest.strip_prefix("stderr:") {
            expect.stderr.push(text.trim().to_string());
            in_stdout = false;
            continue;
        }
        if let Some(gib) = rest.strip_prefix("memory:") {
            expect.memory = Some(gib.trim().parse().expect("the GiB are a number"));
            in_stdout = false;
            continue;
        }
        if let Some(name) = rest.strip_prefix("target-cpu:") {
            expect.target_cpu = Some(name.trim().to_string());
            in_stdout = false;
            continue;
        }
        if rest == "release" {
            expect.release = true;
            in_stdout = false;
            continue;
        }
        if rest == "stdout:" {
            in_stdout = true;
            continue;
        }
        if in_stdout {
            expect.stdout.push_str(rest);
            expect.stdout.push('\n');
        }
    }
    expect
}

#[cfg(test)]
mod tests {
    use super::{header, Expect};

    #[test]
    fn a_stdout_block_and_exit_code_are_read() {
        let expect = header("//! stdout:\n//! hi\n//!\n//! exit: 3\n\nfn main() {}\n");
        assert_eq!(expect.stdout, "hi\n\n");
        assert_eq!(expect.exit, 3);
        assert_eq!(expect.repeat, 1);
    }

    #[test]
    fn a_header_with_no_stdout_declares_none() {
        let text = "//! wasm: skip threads\n\nfn main() {}\n";
        assert!(!Expect::declares_stdout(text));
        assert_eq!(header(text).stdout, "");
    }

    #[test]
    fn declares_stdout_only_counts_a_header_line() {
        // The word in a comment below the header is not a declaration.
        let text = "//! exit: 0\n\n// stdout: not a header\nfn main() {}\n";
        assert!(!Expect::declares_stdout(text));
        assert!(Expect::declares_stdout("//! stdout:\n//! hi\n"));
    }
}
