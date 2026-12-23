//! `ci.sh` drops an sccache that cannot run here.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn exe(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// Runs `sccache_probe` in a tree whose `.cargo/config.toml` names a stub
/// sccache that exits `rc`; returns (stderr, `RUSTC_WRAPPER` as the probe left it).
fn probe(rc: i32, preset: Option<&str>, wrapper: &str) -> (String, String) {
    let tmp = tempfile::tempdir().expect("tmp");
    let t = tmp.path();
    let stub = t.join("bin").join(wrapper);
    exe(
        &stub,
        &format!("#!/bin/sh\necho 'Operation not permitted (os error 1)' >&2\nexit {rc}\n"),
    );
    fs::create_dir_all(t.join("tree/.cargo")).expect("cargo dir");
    fs::write(
        t.join("tree/.cargo/config.toml"),
        format!("[build]\nrustc-wrapper = \"{}\"\n", stub.display()),
    )
    .expect("config");
    fs::create_dir_all(t.join("home")).expect("home");
    let script = format!(
        ". {}\nsccache_probe\nprintf '%s' \"${{RUSTC_WRAPPER-unset}}\" >&3\n",
        root().join("scripts/sccache.sh").display()
    );
    let out_file = t.join("w");
    // fd 3 -> file, so the probe's own stdout/stderr stay separate.
    let wrapped = format!("exec 3>{}; {}", out_file.display(), script);
    let out = Command::new("sh")
        .args(["-c", &wrapped])
        .current_dir(t.join("tree"))
        .env_remove("RUSTC_WRAPPER")
        .env_remove("CARGO_BUILD_RUSTC_WRAPPER")
        .env("CARGO_HOME", t.join("home"))
        .envs(preset.map(|v| ("RUSTC_WRAPPER", v)))
        .output()
        .expect("sh");
    assert!(out.status.success(), "{out:?}");
    (
        String::from_utf8_lossy(&out.stderr).into_owned(),
        fs::read_to_string(out_file).unwrap_or_default(),
    )
}

#[test]
fn a_failing_sccache_is_dropped_with_a_message() {
    let (err, w) = probe(254, None, "sccache");
    assert!(
        err.contains(
            "ci: sccache unusable here (Operation not permitted (os error 1)); building without it"
        ),
        "{err}"
    );
    assert_eq!(w, "", "RUSTC_WRAPPER must be set empty");
}

#[test]
fn a_working_sccache_is_left_alone() {
    let (err, w) = probe(0, None, "sccache");
    assert_eq!((err.as_str(), w.as_str()), ("", "unset"));
}

#[test]
fn an_explicit_wrapper_is_not_probed() {
    let (err, w) = probe(254, Some("other"), "sccache");
    assert_eq!((err.as_str(), w.as_str()), ("", "other"));
}

#[test]
fn another_wrapper_is_not_probed() {
    let (err, w) = probe(254, None, "wrap");
    assert_eq!((err.as_str(), w.as_str()), ("", "unset"));
}

#[test]
fn affected_builds_without_a_failing_sccache() {
    let tmp = tempfile::tempdir().expect("tmp");
    let t = tmp.path();
    let r = t.join("repo");
    let sh = |args: &[&str]| {
        let o = Command::new("git")
            .args(["-c", "user.email=t@e.com", "-c", "user.name=T", "-C"])
            .arg(&r)
            .args(args)
            .output()
            .expect("git");
        assert!(o.status.success(), "{args:?}");
    };
    fs::create_dir_all(r.join("scripts")).expect("scripts");
    for f in [
        "ci.sh",
        "sccache.sh",
        "llvmprefix.sh",
        "codeport.sh",
        "treekey.sh",
        "affected.py",
    ] {
        fs::copy(root().join("scripts").join(f), r.join("scripts").join(f)).expect("copy");
    }
    let bin = t.join("bin");
    exe(&bin.join("sccache"), "#!/bin/sh\nexit 3\n");
    exe(
        &bin.join("cargo"),
        "#!/bin/sh\ncase $1 in metadata) echo '{\"workspace_root\":\"/x\",\"packages\":[]}';; *) echo \"cargo $1 W=[${RUSTC_WRAPPER-unset}]\";; esac\n",
    );
    fs::create_dir_all(r.join(".cargo")).expect("cargo");
    fs::write(
        r.join(".cargo/config.toml"),
        format!(
            "[build]\nrustc-wrapper = \"{}\"\n",
            bin.join("sccache").display()
        ),
    )
    .expect("config");
    sh(&["init", "--quiet", "-b", "main"]);
    sh(&["add", "-A"]);
    sh(&["commit", "--quiet", "-m", "base"]);
    fs::write(r.join("f"), "x\n").expect("f");
    let out = Command::new("sh")
        .args(["scripts/ci.sh", "affected", "main"])
        .current_dir(&r)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("LLVM_SYS_231_PREFIX", "/x")
        .env("CARGO_HOME", t.join("home"))
        .env_remove("RUSTC_WRAPPER")
        .env_remove("CARGO_BUILD_RUSTC_WRAPPER")
        .output()
        .expect("sh");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("sccache unusable here (exit 3)"), "{text}");
    assert!(text.contains("cargo fmt W=[]"), "{text}");
    assert!(!text.contains("W=[unset]"), "{text}");
}
