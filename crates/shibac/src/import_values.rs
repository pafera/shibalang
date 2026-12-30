//! Which of the variables that a build script sets with `rustc-env` may be written into the
//! new code. What is refused is named by its reason, never by its value.

use std::collections::BTreeMap;

/// The variables, each with its last value, as cargo reads them.
pub fn given(stdout: &[u8]) -> BTreeMap<String, String> {
    let lines = stdout.split(|byte| *byte == b'\n');
    let lines = lines.filter_map(|line| std::str::from_utf8(line).ok());
    lines
        .filter_map(|line| {
            let line = line.trim();
            let told = (line.strip_prefix("cargo::")).or_else(|| line.strip_prefix("cargo:"))?;
            let (name, value) = told.strip_prefix("rustc-env=")?.split_once('=')?;
            Some((name.to_string(), value.to_string()))
        })
        .collect()
}

/// Whether a program needs the variable of the caller to run at all.
pub fn is_basic(name: &str) -> bool {
    const BASIC: [&str; 24] = [
        "APPDATA",
        "CARGO_HOME",
        "COMSPEC",
        "DEVELOPER_DIR",
        "HOME",
        "HOMEDRIVE",
        "HOMEPATH",
        "LANG",
        "LC_ALL",
        "LOCALAPPDATA",
        "PATH",
        "PATHEXT",
        "PROGRAMDATA",
        "PROGRAMFILES",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
        "SDKROOT",
        "SYSTEMDRIVE",
        "SYSTEMROOT",
        "TEMP",
        "TMP",
        "TMPDIR",
        "USERPROFILE",
        "WINDIR",
    ];
    BASIC.contains(&name.to_uppercase().as_str())
}

/// What the values are judged by.
pub struct Judge<'a> {
    /// Its name, and its text.
    pub shown: String,
    pub script: &'a str,
    /// The caller's variables, which it saw in its first run.
    pub caller: Vec<(String, String)>,
    /// The directories that were there for the import only.
    pub gone: Vec<String>,
    /// Whether the project's `.git` was not there.
    pub git: bool,
}

impl Judge<'_> {
    /// The value to write, or why there is none. `first` is what the script gave with all of
    /// the caller's variables, `then` with the basic ones only.
    pub fn value(&self, name: &str, first: &str, then: Option<&str>) -> Result<String, String> {
        let shown = &self.shown;
        let all = || [Some(first), then].into_iter().flatten();
        if all().any(|value| is_secret(name, value)) {
            return Err(format!("what `{shown}` gives looks like a secret"));
        }
        if all().any(|value| self.gone.iter().any(|dir| value.contains(dir))) {
            return Err(format!(
                "what `{shown}` gives names a directory that was there for the import only"
            ));
        }
        let environment = || {
            Err(format!(
                "what `{shown}` gives depends on a variable of your environment"
            ))
        };
        let Some(then) = then else {
            return environment();
        };
        if all().any(|value| self.is_callers(value)) || shape(first) != shape(then) {
            return environment();
        }
        let git = if self.git {
            ", as it ran without `.git`"
        } else {
            ""
        };
        if then.trim().is_empty() {
            return Err(format!("what `{shown}` gives is empty{git}"));
        }
        if is_unknown(then) || self.git && self.asks_git() && is_gits(name) {
            return Err(format!("`{shown}` could not find it out{git}"));
        }
        Ok(then.to_string())
    }

    /// Whether `value` has one of the caller's variables in it, or is a part of one that the
    /// script names.
    fn is_callers(&self, value: &str) -> bool {
        let value = value.trim();
        let mut all = self.caller.iter().map(|(name, own)| (name, own.trim()));
        !value.is_empty()
            && all.any(|(name, own)| {
                if own.is_empty() {
                    return false;
                }
                if self.script.contains(&format!("\"{name}\"")) {
                    return own == value
                        || own.len() > 2 && value.contains(own)
                        || value.len() > 2 && own.contains(value);
                }
                own.len() > 3 && own == value || own.len() > 7 && value.contains(own)
            })
    }

    fn asks_git(&self) -> bool {
        let words = self.script.split(|ch: char| !ch.is_alphanumeric());
        let mut words = words.map(str::to_lowercase);
        words.any(|word| {
            ["git", "git2", "gix", "vergen", "built", "shadow"].contains(&word.as_str())
        })
    }
}

/// `value` with each digit as the same one: the time of two runs differs in no more.
fn shape(value: &str) -> String {
    let same = |ch: char| if ch.is_ascii_digit() { '0' } else { ch };
    value.chars().map(same).collect()
}

fn has_part(name: &str, parts: &[&str]) -> bool {
    let name = name.to_uppercase();
    let mut all = name.split(|ch: char| !ch.is_alphanumeric());
    all.any(|part| parts.contains(&part))
}

/// Whether a variable of this name may come from the repository.
fn is_gits(name: &str) -> bool {
    let upper = name.to_uppercase();
    let parts = [
        "BRANCH", "DESCRIBE", "DIRTY", "HASH", "REV", "REVISION", "SHA", "TAG", "VERSION",
    ];
    ["GIT", "COMMIT"].iter().any(|part| upper.contains(part)) || has_part(name, &parts)
}

/// Whether a script writes this for want of a value, or with nothing where one should be.
fn is_unknown(value: &str) -> bool {
    let value = value.trim().to_lowercase();
    let none = ["none", "null", "n/a", "na", "?", "idempotent"];
    let words = ["unknown", "undefined", "unavailable", "idempotent"];
    let mut parts = value.split(|ch: char| !ch.is_alphanumeric());
    none.contains(&value.as_str())
        || parts.any(|part| words.contains(&part))
        || value.starts_with(['-', '+', '@'])
        || value.ends_with(['-', '+', '@'])
        || value.contains("()")
}

/// Whether the name or the value is as that of a key or a password.
fn is_secret(name: &str, value: &str) -> bool {
    let upper = name.to_uppercase();
    let parts = [
        "APIKEY",
        "AUTH",
        "CERT",
        "COOKIE",
        "DSN",
        "KEY",
        "KEYS",
        "PASS",
        "PAT",
        "PWD",
        "SALT",
        "SESSION",
        "SIGNATURE",
        "WEBHOOK",
    ];
    let words = [
        "SECRET",
        "TOKEN",
        "PASSW",
        "PASSPHRASE",
        "CREDENTIAL",
        "PRIVATE",
        "API_KEY",
    ];
    if words.iter().any(|word| upper.contains(word)) || has_part(name, &parts) {
        return true;
    }
    let starts = [
        "sk-",
        "sk_",
        "pk_",
        "rk_",
        "ghp_",
        "gho_",
        "ghs_",
        "ghu_",
        "github_pat_",
        "glpat-",
        "xox",
        "AKIA",
        "ASIA",
        "AIza",
        "eyJ",
        "npm_",
        "pypi-",
        "hf_",
        "SG.",
        "whsec_",
    ];
    let login = value.split("://").skip(1).any(|rest| {
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        host.contains('@')
    });
    let lower = value.to_lowercase();
    if value.contains("-----BEGIN") || login || lower.contains("bearer ") {
        return true;
    }
    let mut runs = value.split(|ch: char| !(ch.is_ascii_alphanumeric() || "_-+=.".contains(ch)));
    runs.any(|run| {
        let has = |of: fn(&char) -> bool| run.chars().any(|ch| of(&ch));
        let mixed = has(char::is_ascii_lowercase)
            && has(char::is_ascii_uppercase)
            && has(char::is_ascii_digit);
        let is_hex = run.len() > 31 && run.chars().all(|ch| ch.is_ascii_hexdigit());
        starts
            .iter()
            .any(|start| run.starts_with(start) && run.len() > start.len() + 7)
            || run.len() > 19 && mixed
            || is_hex
                && !has_part(
                    name,
                    &[
                        "CHECKSUM", "COMMIT", "DIGEST", "HASH", "REV", "SHA", "SHA256",
                    ],
                )
    })
}

#[cfg(test)]
mod tests {
    use super::{given, is_unknown, Judge};

    fn judge(script: &str) -> Judge<'_> {
        let caller = [
            ("STAGE", "prod"),
            ("LEVEL", "7"),
            ("LONG_ONE", "some-longer-text"),
            ("SHLVL", "1"),
        ];
        Judge {
            shown: "build.rs".to_string(),
            script,
            caller: caller
                .map(|(name, value)| (name.into(), value.into()))
                .into(),
            gone: vec!["/tmp/copy".to_string()],
            git: true,
        }
    }

    #[test]
    fn cargos_lines_are_read() {
        let all = given(
            b"cargo:rustc-env=A=1\n cargo::rustc-env=B=x=y \r\ncargo:rustc-env=A=2\n\
              \xff\nsay cargo:rustc-env=C=1\ncargo:rustc-env=D\n",
        );
        let all: Vec<(&str, &str)> = all.iter().map(|(a, b)| (&**a, &**b)).collect();
        assert_eq!(all, [("A", "2"), ("B", "x=y")]);
    }

    #[test]
    fn a_plain_value_is_written() {
        let judge = judge("var(\"LEVEL\"); a digit");
        for (name, value) in [
            ("STAMP", "2026-01-02T03:04:05Z"),
            ("TARGET_NAME", "aarch64-apple-darwin"),
            ("COUNT", "1"),
            ("MONKEY", "two words"),
            ("INPUT_SHA256", "9f86d081884c7d659a2feaa0c55ad015"),
            ("GIT_LIKE", "abc"),
        ] {
            assert_eq!(judge.value(name, value, Some(value)), Ok(value.to_string()));
        }
        let later = judge.value("STAMP", "1700000001", Some("1700000002"));
        assert_eq!(later, Ok("1700000002".to_string()));
    }

    #[test]
    fn what_may_not_be_written_has_a_reason_without_it() {
        let judge = judge("var(\"LEVEL\"); Command::new(\"git\")");
        let long = "Zx9Qw8Er7Ty6Ui5Op4As";
        for (name, first, then, why) in [
            ("API_KEY", "abc", Some("abc"), "secret"),
            ("DB_PASSWORD", "abc", Some("abc"), "secret"),
            ("URL", "https://me:pw@host/x", Some("x"), "secret"),
            ("ID", long, Some(long), "secret"),
            ("ID", "ghp_0123456789", None, "secret"),
            (
                "PLACE",
                "/tmp/copy/a",
                Some("/tmp/copy/a"),
                "for the import only",
            ),
            ("A", "prod", Some("dev"), "of your environment"),
            ("A", "x some-longer-text", Some("x"), "of your environment"),
            ("A", "7", Some("7"), "of your environment"),
            ("A", "test", None, "of your environment"),
            ("A", "12", Some("3"), "of your environment"),
            ("A", "", Some(""), "is empty, as it ran without `.git`"),
            ("A", "unknown", Some("unknown"), "could not find it out, as"),
            ("A", "1.2.3-", Some("1.2.3-"), "could not find it out, as"),
            ("GIT_HASH", "dev", Some("dev"), "could not find it out, as"),
        ] {
            let said = judge.value(name, first, then).expect_err(name);
            assert!(said.contains(why), "{name}: {said}");
            assert!(first.len() < 4 || !said.contains(first), "{name}: {said}");
        }
        assert!(!is_unknown("1.2.3") && !is_unknown("nonexistent"));
    }
}
