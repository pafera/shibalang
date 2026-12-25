//! package-manager file safety.

#[cfg(unix)]
use std::fs;
use std::path::Path;
use std::process::Output;

#[cfg(unix)]
use tempfile::TempDir;

fn run(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (Output, String) {
    let mut command = crate::shibac_cmd();
    command.current_dir(dir).args(args);
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().expect("run shibac");
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output, all)
}

#[cfg(unix)]
fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

/// `app` with `[dependencies]` as given, and a package `libp` beside it.
#[cfg(unix)]
fn app(deps: &str) -> TempDir {
    let dir = tempfile::tempdir().expect("dir");
    let manifest = |name: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n");
    write(&dir.path().join("libp/shiba.toml"), &manifest("libp"));
    write(&dir.path().join("libp/src/lib.shiba"), "pub fn f() {}\n");
    write(
        &dir.path().join("app/shiba.toml"),
        &format!("{}\n[dependencies]\n{deps}", manifest("app")),
    );
    write(&dir.path().join("app/src/main.shiba"), "fn main() {}\n");
    dir
}

#[cfg(unix)]
const LIBP: &str = "libp = { path = \"../libp\" }\n";

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).expect("stat").permissions().mode() & 0o777
}

#[cfg(unix)]
fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

#[cfg(unix)]
#[test]
fn login_accepts_a_home_only_its_owner_can_write() {
    let home = tempfile::tempdir().expect("home");
    chmod(home.path(), 0o755);
    let env = [
        ("SHIBA_HOME", home.path().to_str().expect("utf-8")),
        ("SHIBA_REGISTRY", "https://registry.invalid"),
    ];
    let (out, all) = run(home.path(), &["login", "t"], &env);
    assert!(out.status.success(), "{all}");
    assert_eq!(mode(home.path()), 0o755);
    assert_eq!(mode(&home.path().join("credentials.toml")), 0o600);
}

#[test]
fn login_with_an_argv_token_warns_once() {
    let home = tempfile::tempdir().expect("home");
    #[cfg(unix)]
    chmod(home.path(), 0o700);
    let env = [
        ("SHIBA_HOME", home.path().to_str().expect("utf-8")),
        ("SHIBA_REGISTRY", "https://registry.invalid"),
    ];
    let (out, all) = run(home.path(), &["login", "tok-argv"], &env);
    assert!(out.status.success(), "{all}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(err.matches("--stdin").count(), 1, "{err}");
    assert!(!all.contains("tok-argv"), "{all}");
    let (out, all) = run(home.path(), &["login", "--stdin"], &env);
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("argv"),
        "{all}"
    );
}

#[cfg(unix)]
#[test]
fn a_symlinked_lockfile_is_not_written_through() {
    let dir = app(LIBP);
    let app = dir.path().join("app");
    let victim = dir.path().join("victim");
    fs::write(&victim, "precious\n").expect("victim");
    std::os::unix::fs::symlink(&victim, app.join("shiba.lock")).expect("symlink");
    let (out, all) = run(&app, &["check"], &[]);
    assert!(!out.status.success(), "{all}");
    assert!(all.contains("symbolic link"), "{all}");
    assert_eq!(fs::read_to_string(&victim).expect("victim"), "precious\n");
}

#[cfg(unix)]
#[test]
fn a_rewritten_lockfile_keeps_its_mode() {
    let dir = app(LIBP);
    let app = dir.path().join("app");
    let lock = app.join("shiba.lock");
    fs::write(&lock, "# stale\n").expect("lock");
    chmod(&lock, 0o640);
    let (out, all) = run(&app, &["check"], &[]);
    assert!(out.status.success(), "{all}");
    assert!(fs::read_to_string(&lock).expect("lock").contains("libp"));
    assert_eq!(mode(&lock), 0o640);
    // No temp file is left behind.
    let left: Vec<_> = fs::read_dir(&app)
        .expect("dir")
        .map(|entry| entry.expect("entry").file_name())
        .filter(|name| name.to_string_lossy().contains(".tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[cfg(unix)]
#[test]
fn a_symlinked_manifest_is_not_written_through() {
    let dir = app("");
    let app = dir.path().join("app");
    let victim = dir.path().join("victim.toml");
    fs::rename(app.join("shiba.toml"), &victim).expect("move");
    let before = fs::read_to_string(&victim).expect("victim");
    std::os::unix::fs::symlink(&victim, app.join("shiba.toml")).expect("symlink");
    let (out, all) = run(&app, &["add", "libp", "--path", "../libp"], &[]);
    assert!(!out.status.success(), "{all}");
    assert!(all.contains("symbolic link"), "{all}");
    assert_eq!(fs::read_to_string(&victim).expect("victim"), before);
}

/// A script and a private `TMPDIR`; the per-user script directory's path.
#[cfg(unix)]
fn script() -> (TempDir, String, std::path::PathBuf) {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().expect("dir");
    write(&dir.path().join("x.shiba"), "fn main() {}\n");
    let tmp = dir.path().join("tmp");
    fs::create_dir(&tmp).expect("tmp");
    let uid = fs::metadata(&tmp).expect("stat").uid();
    let root = tmp.join(format!("shiba-script-{uid}"));
    let tmp = tmp.to_str().expect("utf-8").to_string();
    (dir, tmp, root)
}

#[cfg(unix)]
#[test]
fn a_script_builds_in_a_private_directory_of_its_user() {
    let (dir, tmp, root) = script();
    let (out, all) = run(dir.path(), &["check", "x.shiba"], &[("TMPDIR", &tmp)]);
    assert!(out.status.success(), "{all}");
    assert_eq!(mode(&root), 0o700);
}

#[cfg(unix)]
#[test]
fn a_symlinked_or_shared_script_directory_is_refused() {
    let (dir, tmp, root) = script();
    let other = dir.path().join("other");
    fs::create_dir(&other).expect("other");
    chmod(&other, 0o700);
    std::os::unix::fs::symlink(&other, &root).expect("symlink");
    let (out, all) = run(dir.path(), &["check", "x.shiba"], &[("TMPDIR", &tmp)]);
    assert!(!out.status.success(), "{all}");
    assert!(fs::read_dir(&other).expect("other").next().is_none());

    fs::remove_file(&root).expect("unlink");
    fs::create_dir(&root).expect("root");
    chmod(&root, 0o777);
    let (out, all) = run(dir.path(), &["check", "x.shiba"], &[("TMPDIR", &tmp)]);
    assert!(!out.status.success(), "{all}");
}

#[cfg(unix)]
#[test]
fn the_script_build_lock_is_not_opened_through_a_symlink() {
    let (dir, tmp, root) = script();
    let env = [("TMPDIR", tmp.as_str())];
    let (out, all) = run(dir.path(), &["run", "x.shiba"], &env);
    assert!(out.status.success(), "{all}");
    let lock = fs::read_dir(&root)
        .expect("root")
        .map(|entry| entry.expect("entry").path())
        .find(|path| path.extension().is_some_and(|ext| ext == "lock"))
        .expect("the lock");
    fs::remove_file(&lock).expect("unlink");
    let victim = dir.path().join("victim");
    std::os::unix::fs::symlink(&victim, &lock).expect("symlink");
    let (out, all) = run(dir.path(), &["run", "x.shiba"], &env);
    assert!(out.status.success(), "{all}");
    assert!(!victim.exists(), "the link's target was created");
}

#[cfg(unix)]
#[test]
fn git_is_run_without_the_callers_config_variables() {
    let dir = app("libp = { git = \"file:///nowhere\" }\n");
    let bin = dir.path().join("bin");
    let seen = dir.path().join("seen");
    write(
        &bin.join("git"),
        &format!(
            "#!/bin/sh\ncase \"$*\" in *core.autocrlf*) env | grep '^GIT_' >> '{}';; esac\nexit 1\n",
            seen.display()
        ),
    );
    chmod(&bin.join("git"), 0o755);
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let dropped = [
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_0",
        "GIT_TEMPLATE_DIR",
        "GIT_EXEC_PATH",
    ];
    let mut env: Vec<(&str, &str)> = dropped.iter().map(|name| (*name, "1")).collect();
    env.push(("PATH", &path));
    env.push(("GIT_SSH_COMMAND", "ssh -i key"));
    let (_, all) = run(&dir.path().join("app"), &["check"], &env);
    let seen = fs::read_to_string(&seen).expect(&all);
    for name in dropped {
        assert!(!seen.contains(&format!("{name}=")), "{name}: {seen}");
    }
    assert!(seen.contains("GIT_SSH_COMMAND=ssh -i key"), "{seen}");
}

/// `shibac` under a watchdog: its output, or a failure when it hangs.
#[cfg(unix)]
fn run_bounded(dir: &Path, args: &[&str]) -> (bool, String) {
    use std::process::Stdio;
    let log = tempfile::NamedTempFile::new().expect("log");
    let mut child = crate::shibac_cmd()
        .current_dir(dir)
        .args(args)
        .stdout(Stdio::from(log.reopen().expect("stdout")))
        .stderr(Stdio::from(log.reopen().expect("stderr")))
        .spawn()
        .expect("spawn");
    for _ in 0..600 {
        if let Some(status) = child.try_wait().expect("wait") {
            return (
                status.success(),
                fs::read_to_string(log.path()).expect("log"),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("shibac {args:?} hung");
}

#[cfg(unix)]
fn mkfifo(path: &Path) {
    let status = std::process::Command::new("mkfifo").arg(path).status();
    assert!(status.expect("mkfifo").success());
}

#[cfg(unix)]
#[test]
fn a_fifo_lockfile_is_refused_not_read() {
    let dir = app(LIBP);
    let app = dir.path().join("app");
    mkfifo(&app.join("shiba.lock"));
    let (ok, all) = run_bounded(&app, &["check"]);
    assert!(!ok, "{all}");
    assert!(all.contains("not a regular file"), "{all}");
}

#[cfg(unix)]
#[test]
fn a_fifo_manifest_is_refused_not_read() {
    let dir = app(LIBP);
    let manifest = dir.path().join("libp/shiba.toml");
    fs::remove_file(&manifest).expect("unlink");
    mkfifo(&manifest);
    let (ok, all) = run_bounded(&dir.path().join("app"), &["check"]);
    assert!(!ok, "{all}");
    assert!(all.contains("not a regular file"), "{all}");
}

/// `shibac` under `umask 002` with `home` as `HOME` and no other home named.
#[cfg(unix)]
fn run_umask_002(dir: &Path, home: &Path, args: &[&str]) -> std::process::ExitStatus {
    std::process::Command::new("/bin/sh")
        .args(["-c", "umask 002; exec \"$0\" \"$@\""])
        .arg(env!("CARGO_BIN_EXE_shibac"))
        .args(args)
        .current_dir(dir)
        .env("HOME", home)
        .env_remove("SHIBA_HOME")
        .env_remove("XDG_RUNTIME_DIR")
        .env("SHIBA_DAEMON", "0")
        .env("SHIBA_SHARED_CACHE", "")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run shibac")
}

#[cfg(unix)]
#[test]
fn a_fetch_creates_a_private_shiba_home_under_any_umask() {
    let dir = app("libp = { git = \"file:///nowhere\" }\n");
    let home = tempfile::tempdir().expect("home");
    run_umask_002(&dir.path().join("app"), home.path(), &["check"]);
    assert_eq!(mode(&home.path().join(".shiba")), 0o700);
    // An existing one is left as it is.
    chmod(&home.path().join(".shiba"), 0o755);
    run_umask_002(&dir.path().join("app"), home.path(), &["check"]);
    assert_eq!(mode(&home.path().join(".shiba")), 0o755);
    // `SHIBA_HOME` with a trailing slash.
    let named = home.path().join("named");
    std::process::Command::new("/bin/sh")
        .args(["-c", "umask 002; exec \"$0\" check"])
        .arg(env!("CARGO_BIN_EXE_shibac"))
        .current_dir(dir.path().join("app"))
        .env("SHIBA_HOME", format!("{}/", named.display()))
        .env("SHIBA_DAEMON", "0")
        .output()
        .expect("run shibac");
    assert_eq!(mode(&named), 0o700);
}

#[cfg(unix)]
#[test]
fn the_daemon_creates_a_private_shiba_home_under_any_umask() {
    // Short, for the socket path's length limit.
    let home = tempfile::tempdir_in("/tmp").expect("home");
    let started = run_umask_002(home.path(), home.path(), &["daemon", "start"]);
    let made = mode(&home.path().join(".shiba"));
    run_umask_002(home.path(), home.path(), &["daemon", "stop"]);
    assert!(started.success());
    assert_eq!(made, 0o700);
}
