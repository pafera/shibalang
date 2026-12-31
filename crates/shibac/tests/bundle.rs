//! `shibac bundle`: applications, disk images and installers from `[bundle]`.

use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;

use crate::import::{shibac, tree};

const MAIN: &str = "fn main() {\n    println(\"hi\")\n}\n";
const HEAD: &str = "[package]\nname = \"app\"\nversion = \"1.2.3\"\n\n";
const BUNDLE: &str = "[bundle]\nidentifier = \"org.example.app\"\n";

/// `text` as a manifest whose release build does not need LLVM if this `shibac` has none.
fn manifest(text: &str) -> String {
    const TABLE: &str = "[profile.release]\n";
    if cfg!(feature = "llvm") {
        return text.to_string();
    }
    let backend = format!("{TABLE}backend = \"cranelift\"\n");
    if text.contains(TABLE) {
        text.replace(TABLE, &backend)
    } else {
        format!("{text}\n{backend}")
    }
}

fn app(rest: &str, more: &[(&str, &str)]) -> TempDir {
    let manifest = manifest(&format!("{HEAD}{rest}"));
    let files = [
        ("app/shiba.toml", &*manifest),
        ("app/src/main.shiba", MAIN),
        ("app/icons/icon.icns", "icns\0\0\0\u{8}"),
        ("app/data/a.txt", "a"),
    ];
    tree(&[&files[..], more].concat())
}

fn at(dir: &TempDir, path: &str) -> PathBuf {
    dir.path().join("app").join(path)
}

/// The exit code, and what is on both streams.
fn bundle(dir: &TempDir, args: &[&str]) -> (i32, String) {
    let args = [&["bundle"], args].concat();
    let (code, _, all) = shibac(&dir.path().join("app"), &args);
    (code, all)
}

/// The line and text of the only error.
fn refused(dir: &TempDir, args: &[&str]) -> String {
    let args = [&["bundle", "--json"], args].concat();
    let (code, json, all) = shibac(&dir.path().join("app"), &args);
    assert_eq!(code, 1, "{all}");
    let first = &json["diagnostics"][0];
    assert_eq!(first["code"], "E1024", "{all}");
    let span = &first["spans"][0];
    let file = span["file"].as_str().unwrap_or_default();
    assert!(file.ends_with("shiba.toml"), "{all}");
    let message = first["message"].as_str().expect("message");
    format!("{}: {message}", span["line"])
}

#[test]
fn a_package_without_a_table_has_no_bundle() {
    let why = refused(&app("", &[]), &[]);
    assert!(why.contains("has no `[bundle]`"), "{why}");
}

/// The version is in the names of the files, in `Info.plist` and in the script.
#[test]
fn a_version_is_never_a_path_or_a_command() {
    let dir = app(BUNDLE, &[]);
    let first = |version: &str| {
        let version = toml::Value::String(version.to_string()).to_string();
        let text = format!("{HEAD}{BUNDLE}").replace("\"1.2.3\"", &version);
        fs::write(at(&dir, "shiba.toml"), text).expect("write");
        let args = ["bundle", "--json", "--script-only"];
        let (code, json, all) = shibac(&dir.path().join("app"), &args);
        assert_eq!(code, 1, "{all}");
        let first = &json["diagnostics"][0];
        assert_eq!(first["spans"][0]["line"], 3, "{all}");
        assert!(!at(&dir, "target/shiba")
            .join("x86_64-pc-windows-msvc/bundle")
            .exists());
        first["code"].as_str().expect("a code").to_string()
    };
    for part in [
        "a/b",
        "../b",
        "/../../b",
        "a\\b",
        "a\nb",
        "a\r\n!system x",
        "\u{1b}[2J",
        "a\"b",
        "$TEMP",
        "${NSISDIR}",
        "<b>",
        "a b",
    ] {
        for mark in ["-", "-rc.", "+"] {
            assert_eq!(
                first(&format!("1.2.3{mark}{part}")),
                "E1005",
                "{mark}{part:?}"
            );
        }
    }
    assert_eq!(first(&format!("1.2.3-{}", "a".repeat(59))), "E1024");
    // Of 64 letters, and what is behind the `+` is in no name.
    let version = format!("1.2.3-{}+{}", "a".repeat(58), "b".repeat(99));
    let text = format!("{HEAD}{BUNDLE}").replace("1.2.3", &version);
    fs::write(at(&dir, "shiba.toml"), text).expect("write");
    let (code, all) = bundle(&dir, &["--script-only"]);
    assert_eq!(code, 0, "{all}");
}

#[test]
fn the_command_line_names_what_there_is() {
    let dir = app(BUNDLE, &[]);
    let (code, all) = bundle(&dir, &["--targets", "msi"]);
    assert_eq!(code, 2, "{all}");
    assert!(
        all.contains("`msi` is none of `app`, `dmg` and `nsis`"),
        "{all}"
    );
    let (code, all) = bundle(&dir, &["--run-before"]);
    assert_eq!(code, 2, "{all}");
    let linux = "x86_64-unknown-linux-gnu";
    let (code, all) = bundle(&dir, &["--target", linux]);
    assert_eq!(code, 2, "{all}");
    assert!(all.contains("there is nothing to make for"), "{all}");
    let (code, all) = bundle(&dir, &["--target", linux, "--targets", "app"]);
    assert_eq!(code, 2, "{all}");
    assert!(all.contains("`app` cannot be made for"), "{all}");
}

/// Where a link leads is not the command's to write to, or to delete.
#[cfg(unix)]
#[test]
fn a_link_in_the_output_folder_is_not_followed() {
    let scripts = "x86_64-pc-windows-msvc";
    let mut all = vec![
        ("target".to_string(), "--script-only"),
        (format!("target/shiba/{scripts}/bundle"), "--script-only"),
        (
            format!("target/shiba/{scripts}/bundle/nsis"),
            "--script-only",
        ),
    ];
    if cfg!(target_os = "macos") {
        for place in ["bundle", "bundle/macos", "bundle/dmg"] {
            all.push((format!("target/shiba/{place}"), "--targets=app,dmg"));
        }
    }
    for (place, args) in all {
        let dir = app(BUNDLE, &[]);
        let away = dir.path().join("away");
        for name in ["app.app", "nsis/x64", "x64", "macos/app.app", ".stage-1"] {
            fs::create_dir_all(away.join(name)).expect("mkdir");
            fs::write(away.join(name).join("mine"), "x").expect("write");
        }
        let link = at(&dir, &place);
        fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
        std::os::unix::fs::symlink(&away, &link).expect("link");
        let (code, all) = bundle(&dir, &[args]);
        assert_ne!(code, 0, "{place}: {all}");
        assert!(all.contains("is a symbolic link"), "{place}: {all}");
        for name in ["app.app", "nsis/x64", "x64", "macos/app.app", ".stage-1"] {
            assert!(away.join(name).join("mine").is_file(), "{place}: {name}");
        }
        assert_eq!(fs::read_dir(&away).expect("read").count(), 5, "{place}");
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::path::Path;
    use std::process::Command;

    use super::*;

    fn run(program: &str, args: &[&str]) -> String {
        let output = Command::new(program).args(args).output().expect("run");
        let all = String::from_utf8_lossy(&output.stdout).into_owned();
        let more = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{program} {args:?}: {all}{more}");
        all + &more
    }

    fn text(path: &Path) -> &str {
        path.to_str().expect("utf-8")
    }

    /// A value of the property list of the application.
    fn value(app: &Path, key: &str) -> String {
        let info = app.join("Contents/Info.plist");
        let args = ["-extract", key, "raw", "-o", "-", text(&info)];
        run("/usr/bin/plutil", &args).trim_end().to_string()
    }

    fn below(dir: &Path) -> Vec<String> {
        let (mut found, mut left) = (Vec::new(), vec![dir.to_path_buf()]);
        while let Some(at) = left.pop() {
            for entry in fs::read_dir(at).expect("read") {
                let path = entry.expect("entry").path();
                if path.is_dir() && !path.is_symlink() {
                    left.push(path);
                } else {
                    let name = path.strip_prefix(dir).expect("below");
                    found.push(name.display().to_string());
                }
            }
        }
        found.sort();
        found
    }

    /// A mounted image, until the test ends in any way.
    struct Mounted(TempDir);

    impl Mounted {
        fn new(image: &Path) -> Mounted {
            let place = tempfile::tempdir().expect("tempdir");
            let args = ["attach", "-nobrowse", "-noautoopen", "-readonly"];
            let args = [&args[..], &["-mountpoint", text(place.path()), text(image)]].concat();
            run("/usr/bin/hdiutil", &args);
            Mounted(place)
        }
    }

    impl Drop for Mounted {
        fn drop(&mut self) {
            let detach = |force: &[&str]| {
                let mut command = Command::new("/usr/bin/hdiutil");
                command.arg("detach").args(force).arg(self.0.path());
                command.output().is_ok_and(|output| output.status.success())
            };
            for force in [&[][..], &[], &[], &["-force"], &["-force"]] {
                if detach(force) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
    }

    /// All that is in it, with names that a shell or XML would read otherwise.
    #[test]
    fn an_application_and_its_image_have_what_the_table_names() {
        let rest = r#"[[bin]]
name = "more"

[resources]
"data" = "data"
"tool-{target}{exe}" = "tool{exe}"

[bundle]
identifier = "org.example.app"
product-name = "A & B's $HOME `id`"
copyright = '(c) <me> "&amp;"'
category = "Developer Tool"
icon = "icons/icon.icns"

[bundle.programs]
app = "the-app"

[bundle.macos]
minimum-system-version = "12.1"
signing-identity = "-"
entitlements = "own.entitlements"
info-plist = "Own.plist"
"#;
        let own =
            "<plist version=\"1.0\"><dict><key>NSCameraUsageDescription</key><string>x &lt; y\
                   </string><key>LSUIElement</key><true/><key>CFBundleVersion</key><string>7\
                   </string></dict></plist>";
        let entitlements = "<plist version=\"1.0\"><dict>\
                            <key>com.apple.security.device.camera</key><true/></dict></plist>";
        let tool = format!("app/tool-{}-apple-darwin", std::env::consts::ARCH);
        let dir = app(
            rest,
            &[
                ("app/src/bin/more.shiba", MAIN),
                ("app/Own.plist", own),
                ("app/own.entitlements", entitlements),
                (&tool, "#!/bin/sh\necho tool\n"),
            ],
        );
        let (code, all) = bundle(&dir, &[]);
        assert_eq!(code, 0, "{all}");
        assert!(all.contains("ad hoc signature"), "{all}");
        let name = "A & B's $HOME `id`";
        let made = at(&dir, "target/shiba/bundle/macos").join(format!("{name}.app"));
        let inside = [
            "Contents/Info.plist",
            "Contents/MacOS/more",
            "Contents/MacOS/the-app",
            "Contents/MacOS/tool",
            "Contents/Resources/data/a.txt",
            "Contents/Resources/icon.icns",
            "Contents/_CodeSignature/CodeResources",
        ];
        assert_eq!(below(&made), inside);
        for (key, wanted) in [
            ("CFBundleName", name),
            ("CFBundleDisplayName", name),
            ("CFBundleExecutable", "the-app"),
            ("CFBundleIdentifier", "org.example.app"),
            ("CFBundleShortVersionString", "1.2.3"),
            ("CFBundleVersion", "7"),
            ("CFBundleIconFile", "icon.icns"),
            ("LSMinimumSystemVersion", "12.1"),
            (
                "LSApplicationCategoryType",
                "public.app-category.developer-tools",
            ),
            ("NSHumanReadableCopyright", "(c) <me> \"&amp;\""),
            ("NSCameraUsageDescription", "x < y"),
            ("LSUIElement", "true"),
        ] {
            assert_eq!(value(&made, key), wanted, "{key}");
        }
        let program = made.join("Contents/MacOS/the-app");
        assert_eq!(run(text(&program), &[]), "hi\n");
        let tool = made.join("Contents/MacOS/tool");
        assert_eq!(run(text(&tool), &[]), "tool\n");
        for path in [&made, &program, &tool] {
            run("/usr/bin/codesign", &["--verify", "--strict", text(path)]);
        }
        let said = run(
            "/usr/bin/codesign",
            &["-d", "-v", "--entitlements", "-", "--xml", text(&made)],
        );
        assert!(said.contains("Signature=adhoc"), "{said}");
        assert!(said.contains("runtime"), "{said}");
        assert!(said.contains("com.apple.security.device.camera"), "{said}");

        let arch = if cfg!(target_arch = "aarch64") {
            "aarch64"
        } else {
            "x64"
        };
        let image = at(&dir, "target/shiba/bundle/dmg").join(format!("{name}_1.2.3_{arch}.dmg"));
        let mounted = Mounted::new(&image);
        let root = mounted.0.path();
        let link = fs::read_link(root.join("Applications")).expect("a link");
        assert_eq!(link, Path::new("/Applications"));
        let there = root.join(format!("{name}.app"));
        assert_eq!(below(&there), inside);
        run("/usr/bin/codesign", &["--verify", "--deep", text(&there)]);
        // Only the image is left there.
        drop(mounted);
        let left = fs::read_dir(image.parent().expect("dmg")).expect("read");
        assert_eq!(left.count(), 1);
    }

    #[test]
    fn a_package_without_its_own_program_names_one() {
        let bins = "[[bin]]\nname = \"one\"\n\n[[bin]]\nname = \"two\"\n\n";
        let text = |main: &str| manifest(&format!("{HEAD}{bins}{BUNDLE}{main}"));
        let files = [
            ("app/src/bin/one.shiba", MAIN),
            ("app/src/bin/two.shiba", MAIN),
        ];
        let dir = tree(&[&[("app/shiba.toml", &*text(""))][..], &files].concat());
        let why = refused(&dir, &["--targets", "app"]);
        assert!(why.contains("name the program that a user starts"), "{why}");
        fs::write(at(&dir, "shiba.toml"), text("main = \"two\"\n")).expect("write");
        let (code, all) = bundle(&dir, &["--targets", "app"]);
        assert_eq!(code, 0, "{all}");
        let made = at(&dir, "target/shiba/bundle/macos/app.app");
        assert_eq!(value(&made, "CFBundleExecutable"), "two");
        assert!(made.join("Contents/MacOS/one").is_file());
    }

    /// A second run replaces the first; a changed file breaks the signature.
    #[test]
    fn an_old_application_is_replaced() {
        let rest = format!("[resources]\n\"data\" = \"data\"\n\n{BUNDLE}");
        let dir = app(&rest, &[]);
        let args = ["--targets", "app"];
        assert_eq!(bundle(&dir, &args).0, 0);
        let made = at(&dir, "target/shiba/bundle/macos/app.app");
        fs::write(made.join("Contents/Resources/data/old.txt"), "x").expect("write");
        let mut verify = Command::new("/usr/bin/codesign");
        verify.args(["--verify", "--strict"]).arg(&made);
        assert!(!verify.output().expect("run").status.success());
        assert_eq!(bundle(&dir, &args).0, 0);
        assert!(!made.join("Contents/Resources/data/old.txt").exists());
        assert!(verify.output().expect("run").status.success());
        assert_eq!(value(&made, "LSMinimumSystemVersion"), "11.0");
        assert!(!at(&dir, "target/shiba/bundle/dmg").exists());
    }

    /// How many folders for the work of a tool there are.
    fn stages(dir: &TempDir) -> usize {
        let all = fs::read_dir(at(dir, "target/shiba/bundle"));
        let all = all.into_iter().flatten().flatten();
        all.filter(|one| one.file_name().to_string_lossy().starts_with(".stage-"))
            .count()
    }

    /// The program is built for the system that the table names, also after another build.
    #[test]
    fn a_build_for_another_system_links_again() {
        let dir = app(BUNDLE, &[]);
        // A build trusts the times of files that are not new.
        let old = std::time::SystemTime::now() - std::time::Duration::from_hours(1);
        let age = |path: &str| {
            let file = fs::File::options().write(true).open(at(&dir, path));
            file.and_then(|file| file.set_modified(old)).expect("age");
        };
        for path in ["shiba.toml", "src/main.shiba"] {
            age(path);
        }
        let built = |path: &str| {
            let said = run("/usr/bin/otool", &["-l", text(&at(&dir, path))]);
            let line = said.lines().find(|line| line.contains("minos "));
            line.expect("minos").trim().to_string()
        };
        let (code, _, all) = shibac(&dir.path().join("app"), &["build", "--release"]);
        assert_eq!(code, 0, "{all}");
        let newest = built("target/shiba/release/app");
        assert_eq!(bundle(&dir, &["--targets", "app"]).0, 0);
        let program = "target/shiba/bundle/macos/app.app/Contents/MacOS/app";
        assert_ne!(built(program), newest);
        assert_eq!(built(program), "minos 11.0");
        for version in ["13.0", "12.0"] {
            let table =
                format!("{HEAD}{BUNDLE}\n[bundle.macos]\nminimum-system-version = \"{version}\"\n");
            fs::write(at(&dir, "shiba.toml"), manifest(&table)).expect("write");
            assert_eq!(bundle(&dir, &["--targets", "app"]).0, 0);
            assert_eq!(built(program), format!("minos {version}"));
        }
    }

    /// A helper that somebody built on a new macOS stops the bundle.
    #[test]
    fn a_program_for_a_newer_system_is_not_shipped() {
        let dir = app(BUNDLE, &[]);
        let mut build = crate::shibac_cmd();
        build.args(["build", "--release"]).current_dir(at(&dir, ""));
        build.env("MACOSX_DEPLOYMENT_TARGET", "13.1");
        assert!(build.output().expect("run").status.success());
        fs::copy(at(&dir, "target/shiba/release/app"), at(&dir, "tool")).expect("copy");
        let table = format!("{HEAD}[resources]\n\"tool\" = \"tool{{exe}}\"\n\n{BUNDLE}");
        fs::write(at(&dir, "shiba.toml"), manifest(&table)).expect("write");
        let why = refused(&dir, &["--targets", "app"]);
        assert!(
            why.contains("`tool` needs macOS 13.1.0, but the application is for 11.0"),
            "{why}"
        );
        let table = format!("{table}macos.minimum-system-version = \"13.1\"\n");
        fs::write(at(&dir, "shiba.toml"), manifest(&table)).expect("write");
        assert_eq!(bundle(&dir, &["--targets", "app"]).0, 0);

        let mut bad = crate::shibac_cmd();
        let table = format!("{HEAD}{BUNDLE}");
        fs::write(at(&dir, "shiba.toml"), manifest(&table)).expect("write");
        bad.args(["bundle", "--targets", "app"])
            .current_dir(at(&dir, ""));
        let output = bad
            .env("MACOSX_DEPLOYMENT_TARGET", "new")
            .output()
            .expect("run");
        let said = String::from_utf8_lossy(&[output.stdout, output.stderr].concat()).into_owned();
        assert_eq!(output.status.code(), Some(2), "{said}");
        assert!(
            said.contains("MACOSX_DEPLOYMENT_TARGET: `new` is no version"),
            "{said}"
        );
    }

    /// The folder of a run that was killed goes in the next one.
    #[test]
    fn an_old_stage_is_removed() {
        let dir = app(BUNDLE, &[]);
        let old = at(&dir, "target/shiba/bundle/.stage-1x");
        fs::create_dir_all(old.join("whole")).expect("mkdir");
        assert_eq!(bundle(&dir, &["--targets", "app"]).0, 0);
        assert_eq!(stages(&dir), 0);
    }

    /// Whether an image below `dir` is attached.
    fn is_attached(dir: &TempDir) -> bool {
        let dir = dir.path().canonicalize().expect("a path");
        run("/usr/bin/hdiutil", &["info"]).contains(text(&dir))
    }

    /// A command that a signal stops while `hdiutil` works, and one that is killed with all it
    /// started: the first leaves nothing, and after the second the next run cleans up.
    #[test]
    fn a_stopped_command_leaves_no_half_image() {
        use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};

        // macOS tells the user "Disk Not Ejected Properly" for each image that is stopped.
        if std::env::var_os("CI").is_none() {
            eprintln!("skipped: it runs where `CI` is set");
            return;
        }
        let rest = format!("[resources]\n\"data\" = \"data\"\n\n{BUNDLE}");
        let dir = app(&rest, &[]);
        // What does not get smaller takes long enough.
        let mut state = 1u64;
        let noise: Vec<u8> = std::iter::repeat_with(|| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()
        })
        .take(20_000_000)
        .flatten()
        .collect();
        fs::write(at(&dir, "data/noise"), noise).expect("write");
        let image = |dir: &TempDir| {
            let made = fs::read_dir(at(dir, "target/shiba/bundle/dmg"));
            made.into_iter().flatten().count()
        };
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            let mut command = crate::shibac_cmd();
            command
                .arg("bundle")
                .current_dir(at(&dir, ""))
                .process_group(0);
            command.stdout(std::process::Stdio::null());
            command.stderr(std::process::Stdio::null());
            let mut child = command.spawn().expect("run");
            let mut tries = 0;
            while !is_attached(&dir) {
                assert!(
                    child.try_wait().expect("wait").is_none(),
                    "it ended too soon"
                );
                tries += 1;
                assert!(tries < 3000, "`hdiutil` never started");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            // SAFETY: the number is that of a child that was not waited for.
            unsafe { libc::kill(child.id() as i32, signal) };
            let status = child.wait().expect("wait");
            assert_eq!(status.signal(), Some(signal));
            assert_eq!(image(&dir), 0);
            if signal == libc::SIGTERM {
                assert!(!is_attached(&dir));
                assert_eq!(stages(&dir), 0);
            }
        }
        // The second process sees that the first is gone and may clean up itself. What it leaves,
        // the next run removes.
        for _ in 0..30 {
            if stages(&dir) == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        assert_eq!(image(&dir), 0);
        fs::remove_file(at(&dir, "data/noise")).expect("remove");
        let (code, all) = bundle(&dir, &[]);
        assert_eq!(code, 0, "{all}");
        assert!(!is_attached(&dir));
        assert_eq!((stages(&dir), image(&dir)), (0, 1));
    }

    #[test]
    fn a_file_that_cannot_be_used_is_an_error_at_its_name() {
        let dir = app(BUNDLE, &[("away.icns", "icns"), ("app/not.icns", "PNG...")]);
        std::os::unix::fs::symlink("../away.icns", at(&dir, "link.icns")).expect("link");
        for (line, why) in [
            ("icon = \"none.icns\"", "7: `none.icns` cannot be read"),
            ("icon = \"icons\"", "7: `icons` cannot be read"),
            (
                "icon = \"not.icns\"",
                "7: `not.icns` is not an `.icns` file",
            ),
            ("icon = \"link.icns\"", "7: `link.icns` leaves the package"),
            (
                "macos.info-plist = \"data/a.txt\"",
                "7: this is no dictionary of keys",
            ),
            (
                "macos.info-plist = \"id.plist\"",
                "7: `id.plist` sets `CFBundleIdentifier`",
            ),
            (
                "macos.entitlements = \"data/a.txt\"",
                "7: the application is not signed",
            ),
            (
                "macos.signing-identity = \"no such identity 4711\"",
                "7: the application is not signed",
            ),
            (
                "macos.info-plist = \"old.plist\"",
                "7: `old.plist` sets `LSMinimumSystemVersion`, but not to 11.0 or later",
            ),
        ] {
            let table = manifest(&format!("{HEAD}{BUNDLE}{line}\n"));
            fs::write(at(&dir, "shiba.toml"), table).expect("write");
            let id = "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>x</string>\
                      </dict></plist>";
            fs::write(at(&dir, "id.plist"), id).expect("write");
            let old = id.replace("CFBundleIdentifier", "LSMinimumSystemVersion");
            fs::write(at(&dir, "old.plist"), old.replace(">x<", ">10.9<")).expect("write");
            let found = refused(&dir, &["--targets", "app"]);
            assert!(found.starts_with(why), "{line}: {found}");
            // Neither an application without a signature nor what it was made of is left.
            let made = at(&dir, "target/shiba/bundle/macos/app.app");
            assert!(!made.exists(), "{line}");
            assert_eq!(stages(&dir), 0, "{line}");
        }
    }

    #[test]
    fn two_files_for_one_place_are_an_error() {
        for (more, why) in [
            (
                "[resources]\n\"data/a.txt\" = \"Icon.ICNS\"\n\n",
                "would be installed as",
            ),
            (
                "[resources]\n\"data/a.txt\" = \"other{exe}\"\n\n",
                "would be installed as `other`",
            ),
        ] {
            let rest = format!(
                "{more}{BUNDLE}icon = \"icons/icon.icns\"\nprograms = {{ app = \"Other\" }}\n"
            );
            let why_not = refused(&app(&rest, &[]), &["--targets", "app"]);
            assert!(why_not.contains(why), "{why_not}");
        }
    }

    /// The command of a project runs only when it is asked for.
    #[test]
    fn the_front_end_is_there_or_its_command_is_told() {
        let table = "front-end = { dir = \"../dist\", command = \"mkdir dist; echo x > dist/i; \
                     echo $TAURI_ENV_PLATFORM\", command-dir = \"..\" }\n";
        let dir = app(&format!("{BUNDLE}{table}"), &[]);
        let args = ["--targets", "app"];
        let why = refused(&dir, &args);
        assert!(
            why.starts_with("7: the front end `../dist` is empty or not there"),
            "{why}"
        );
        assert!(why.contains("the shell command `mkdir dist;"), "{why}");
        assert!(!dir.path().join("dist").exists());
        let (code, all) = bundle(&dir, &["--targets", "app", "--run-before"]);
        assert_eq!(code, 0, "{all}");
        assert!(all.contains("shibac: running `mkdir dist;"), "{all}");
        assert!(all.contains("\ndarwin\n"), "{all}");
        let (code, all) = bundle(&dir, &args);
        assert_eq!(code, 0, "{all}");
        assert!(all.contains("makes it and was not run"), "{all}");

        let rest = format!("{BUNDLE}front-end = {{ dir = \"data\", command = \"exit 3\" }}\n");
        let why = refused(&app(&rest, &[]), &["--targets", "app", "--run-before"]);
        assert!(why.contains("the command failed"), "{why}");
    }

    /// `rs_tauri` looks where the bundle has its files.
    #[test]
    fn a_tauri_program_finds_its_resources() {
        let packages = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/rs_tauri");
        let rest = format!(
            "[dependencies]\nrs_tauri = {{ path = {:?} }}\n\n[resources]\n\"data\" = \"data\"\n\
             \"data/a.txt\" = \"tool{{exe}}\"\n\n{BUNDLE}\n[profile.release]\npanic = \"unwind\"\n",
            text(&packages.canonicalize().expect("packages"))
        );
        let main = r#"use rs_tauri::Builder
use rs_tauri::Context
use rs_tauri::Manager
use rs_tauri::path::BaseDirectory

const CONFIG: &str = "{\"identifier\": \"org.example.app\", \"app\": {\"windows\": []}}"

fn main() {
    let app = Builder::default().build(Context::new(CONFIG, "1.2.3", vec![], vec![])).unwrap()
    let file = app.path().resolve("data/a.txt", BaseDirectory::Resource).unwrap()
    let tool = app.path().resolve_external_bin("tool").unwrap()
    println("{} {}", std::fs::read_to_string(&file).unwrap(), tool.is_file())
}
"#;
        let dir = app(&rest, &[("app/src/main.shiba", main)]);
        let (code, all) = bundle(&dir, &["--targets", "app"]);
        assert_eq!(code, 0, "{all}");
        let program = at(&dir, "target/shiba/bundle/macos/app.app/Contents/MacOS/app");
        // macOS may add a line on stderr.
        assert!(run(text(&program), &[]).starts_with("a true\n"));
    }
}

mod nsis {
    use std::process::Command;

    use super::*;

    /// Where the script is: the computer's own target has no folder of its name.
    fn place(dir: &TempDir) -> PathBuf {
        let is_own = cfg!(all(windows, target_arch = "x86_64"));
        let target = if is_own {
            ""
        } else {
            "x86_64-pc-windows-msvc/"
        };
        at(dir, &format!("target/shiba/{target}bundle/nsis/x64"))
    }

    /// The script of the installer, which every system can write.
    fn script(dir: &TempDir) -> String {
        let target = ["--script-only", "--target", "x86_64-pc-windows-msvc"];
        let (code, all) = bundle(dir, &target);
        assert_eq!(code, 0, "{all}");
        assert!(all.contains("installer.nsi"), "{all}");
        fs::read_to_string(place(dir).join("installer.nsi")).expect("a script")
    }

    fn makensis() -> Option<PathBuf> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut folders: Vec<PathBuf> = std::env::split_paths(&path).collect();
        for folder in [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            r"C:\Program Files (x86)\NSIS",
        ] {
            folders.push(folder.into());
        }
        let name = format!("makensis{}", std::env::consts::EXE_SUFFIX);
        let named = std::env::var_os("SHIBA_MAKENSIS").map(PathBuf::from);
        let all = named.into_iter();
        all.chain(folders.iter().map(|folder| folder.join(&name)))
            .find(|path| path.is_file())
    }

    /// Runs the compiler of NSIS on `script` with files that are no real programs.
    fn compile(dir: &TempDir, script: &str) {
        let Some(makensis) = makensis() else {
            eprintln!("skipped: this computer has no `makensis`");
            return;
        };
        for line in script.lines() {
            let Some(rest) = line.trim().strip_prefix("File \"/oname=") else {
                continue;
            };
            let from = rest.split("\" \"").nth(1).expect("a file");
            let from = PathBuf::from(from.trim_end_matches('"'));
            if from.is_absolute() {
                fs::create_dir_all(from.parent().expect("parent")).expect("mkdir");
                fs::write(&from, "MZ").expect("write");
            }
        }
        let place = place(dir);
        let output = Command::new(makensis)
            .args(["-V2", "-WX", "-INPUTCHARSET", "UTF8", "installer.nsi"])
            .current_dir(&place)
            .output()
            .expect("run makensis");
        let said = String::from_utf8_lossy(&output.stdout);
        let more = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{said}{more}");
        assert!(place.join("bundle.exe").is_file());
    }

    const ALL: &str = r#"[[bin]]
name = "more"

[resources]
"data" = "data"
"tool-{target}{exe}" = "tool{exe}"

[bundle]
identifier = "org.example.app"
product-name = "My & App"
publisher = "Example"
copyright = "(c) me"
homepage = "https://example.org"
programs = { app = "my-app" }

[bundle.nsis]
install-mode = "both"
installer-hooks = "hooks.nsh"
installer-icon = "app.ico"
start-menu-folder = "Example"
languages = ["English", "German", "Japanese"]
webview2 = "embed"
webview2-installer = "w.exe"
minimum-webview2-version = "120.0.1"
allow-downgrades = false
"#;

    /// All that Tauri's template offers to a file of hooks.
    const HOOKS: &str = r#"!macro NSIS_HOOK_PREINSTALL
  !insertmacro CheckIfAppIsRunning "$INSTDIR\old.exe" "Old"
  DetailPrint "${PRODUCTNAME} ${VERSION} ${BUNDLEID} ${MANUFACTURER} ${ARCH} ${TAURIDIR}"
!macroend
!macro NSIS_HOOK_POSTINSTALL
  nsExec::ExecToLog '"$INSTDIR\${MAINBINARYNAME}.exe" --set-up'
  Pop $0
  ${If} $PassiveMode = 1
  ${OrIf} $NoShortcutMode = 1
    WriteRegStr SHCTX "${MANUPRODUCTKEY}" "x" "$AppStartMenuFolder"
  ${EndIf}
!macroend
!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
    nsExec::ExecToLog '"$INSTDIR\tool.exe" --clean'
    Pop $0
  ${EndIf}
!macroend
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $DeleteAppDataCheckboxState = 1
    DeleteRegKey SHCTX "${UNINSTKEY}\x"
  ${EndIf}
!macroend
"#;

    fn whole(rest: &str) -> TempDir {
        let dir = app(
            rest,
            &[
                ("app/src/bin/more.shiba", MAIN),
                ("app/hooks.nsh", HOOKS),
                ("app/w.exe", "MZ"),
                ("app/tool-x86_64-pc-windows-msvc.exe", "MZ"),
            ],
        );
        // One pixel, as an icon of an old kind.
        let mut icon = vec![
            0, 0, 1, 0, 1, 0, 1, 1, 0, 0, 1, 0, 32, 0, 48, 0, 0, 0, 22, 0, 0, 0,
        ];
        icon.extend([40, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 1, 0, 32, 0, 0, 0]);
        icon.resize(22 + 48, 0);
        fs::write(at(&dir, "app.ico"), icon).expect("write");
        dir
    }

    #[test]
    fn a_script_has_what_the_table_names() {
        let dir = whole(ALL);
        let text = script(&dir);
        for line in [
            "!define PRODUCTNAME \"My & App\"",
            "!define PRODUCTNAME_AMP \"My && App\"",
            "!define MANUFACTURER \"Example\"",
            "!define BUNDLEID \"org.example.app\"",
            "!define VERSION \"1.2.3\"",
            "!define VERSIONWITHBUILD \"1.2.3.0\"",
            "!define ARCH \"x64\"",
            "!define INSTALLMODE \"both\"",
            "!define MAINBINARYNAME \"my-app\"",
            // Where Tauri's installer looks for the program that it replaces, and this one too.
            "!define UNINSTKEY \"Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\\
             ${PRODUCTNAME}\"",
            "!define MANUKEY \"Software\\${MANUFACTURER}\"",
            "!define MANUPRODUCTKEY \"${MANUKEY}\\${PRODUCTNAME}\"",
            "!define STARTMENUFOLDER \"Example\"",
            "!define ALLOWDOWNGRADES \"false\"",
            "!define INSTALLWEBVIEW2MODE \"embed\"",
            "!define MINIMUMWEBVIEW2VERSION \"120.0.1\"",
            "  !insertmacro ${do} \"German\"",
            "  !insertmacro CheckIfAppIsRunning \"$INSTDIR\\my-app.exe\" \"${PRODUCTNAME}\"",
            "  !insertmacro CheckIfAppIsRunning \"$INSTDIR\\more.exe\" \"more.exe\"",
            "  !insertmacro CheckIfAppIsRunning \"$INSTDIR\\tool.exe\" \"tool.exe\"",
            "  CreateDirectory \"$INSTDIR\\data\"",
            "  Delete \"$INSTDIR\\data\\a.txt\"",
            "  RMDir \"$INSTDIR\\data\"",
        ] {
            assert!(text.lines().any(|one| one == line), "no `{line}`:\n{text}");
        }
        // The registry's names go into `Delete` only without these.
        for name in ["$OldMainBinaryName", "$PreviousInstallDir"] {
            for letter in ["*", "?", "/"] {
                let line = format!("  !insertmacro REFUSE {name} \"{letter}\"");
                assert!(text.lines().any(|one| one == line), "no `{line}`");
            }
        }
        assert!(text.contains("Tauri Apps Contributors"));
        compile(&dir, &text);
        // Files that a project has in the folder of the script are gone before it is written.
        let place = place(&dir);
        let bad = "!system 'touch made'\n!error \"included\"\n";
        fs::write(place.join("MUI2.nsh"), bad).expect("write");
        compile(&dir, &script(&dir));
        assert!(!place.join("made").exists());
        let (_, all) = bundle(&dir, &["--script-only"]);
        assert!(all.contains("`hooks.nsh` is code of the project"), "{all}");
        assert!(
            all.contains("it can run commands while `makensis`"),
            "{all}"
        );
    }

    /// The project to try an installer with on Windows.
    #[test]
    fn the_project_of_the_design_has_a_script() {
        let design = include_str!("../../../docs/design/bundle.md");
        let (_, rest) = design.split_once("```toml\n[package]").expect("a project");
        let (table, _) = rest.split_once("```").expect("its end");
        let dir = app("", &[]);
        fs::write(at(&dir, "shiba.toml"), format!("[package]{table}")).expect("write");
        let text = script(&dir);
        for line in [
            "!define INSTALLWEBVIEW2MODE \"skip\"",
            "!define SHELLCONTEXT \"current\"",
        ] {
            assert!(text.contains(line), "{text}");
        }
        compile(&dir, &text);
    }

    #[test]
    fn a_script_needs_only_the_identifier() {
        for rest in [
            "",
            "[bundle.nsis]\ninstall-mode = \"perMachine\"\n",
            "[bundle.nsis]\nwebview2 = \"skip\"\nallow-downgrades = false\n",
        ] {
            let dir = app(&format!("{BUNDLE}{rest}"), &[]);
            compile(&dir, &script(&dir));
        }
    }

    /// Text that is a command, a variable or the end of a string elsewhere.
    #[test]
    fn a_name_is_never_a_command() {
        let rest = r#"[resources]
"data/a.txt" = "$INSTDIR `$x`; #.txt"
"data" = "$`$$(x) !system 'touch made'"

[bundle]
identifier = "org.example.app"
product-name = "A' `!system 'touch made'` $TEMP $(^Name) $$ # ; &1"
publisher = "!system `touch made` $0"
copyright = '" !system "touch made" "$EXEDIR" $(x) $ {VERSION} \'
homepage = "https://example.org/?a=$TEMP&b=1"

[bundle.nsis]
start-menu-folder = "$SMPROGRAMS `x` ; !error 'no'"
"#;
        let dir = app(rest, &[]);
        let text = script(&dir);
        for line in [
            "!define PRODUCTNAME \"A' $\\`!system 'touch made'$\\` $$TEMP $$(^Name) $$$$ # ; &1\"",
            "!define MANUFACTURER \"!system $\\`touch made$\\` $$0\"",
            "!define COPYRIGHT \"$\\\" !system $\\\"touch made$\\\" $\\\"$$EXEDIR$\\\" $$(x) $$ \
             {VERSION} \\\"",
            "  Delete \"$INSTDIR\\$$INSTDIR $\\`$$x$\\`; #.txt\"",
        ] {
            assert!(text.lines().any(|one| one == line), "no `{line}`:\n{text}");
        }
        compile(&dir, &text);
        let place = place(&dir);
        for folder in [&place, &at(&dir, ""), &dir.path().to_path_buf()] {
            assert!(!folder.join("made").exists(), "{}", folder.display());
        }
    }

    #[test]
    fn what_windows_cannot_have_is_an_error() {
        let refused_for = |rest: &str| {
            let dir = whole(rest);
            fs::write(at(&dir, "pipe.ico"), "PNG").expect("write");
            refused(&dir, &["--script-only"])
        };
        let nsis = format!("{BUNDLE}[bundle.nsis]\n");
        for (rest, why) in [
            (
                format!("{nsis}installer-hooks = \"none.nsh\"\n"),
                "`none.nsh` cannot be read",
            ),
            (
                format!("{nsis}installer-icon = \"pipe.ico\"\n"),
                "`pipe.ico` is not an `.ico` file",
            ),
            (
                format!("{nsis}webview2 = \"embed\"\nwebview2-installer = \"pipe.ico\"\n"),
                "`pipe.ico` is not a program for Windows",
            ),
            (
                format!("[resources]\n\"data/a.txt\" = \"Uninstall.exe\"\n\n{BUNDLE}"),
                "would be installed as `Uninstall.exe`",
            ),
        ] {
            let found = refused_for(&rest);
            assert!(found.contains(why), "{rest}: {found}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn an_installer_has_the_name_that_tauri_gives_it() {
        let Some(makensis) = makensis() else {
            eprintln!("skipped: this computer has no `makensis`");
            return;
        };
        let dir = app(
            &format!("[resources]\n\"data\" = \"data\"\n\n{BUNDLE}"),
            &[],
        );
        let makensis = makensis.to_str().expect("utf-8").to_string();
        let (code, all) = bundle(&dir, &["--makensis", &makensis]);
        assert_eq!(code, 0, "{all}");
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            _ => "x64",
        };
        let made = format!("target/shiba/bundle/nsis/app_1.2.3_{arch}-setup.exe");
        assert!(at(&dir, &made).is_file(), "{all}");
    }

    #[cfg(windows)]
    #[test]
    fn a_missing_compiler_is_told_before_the_build() {
        let dir = app(BUNDLE, &[]);
        let (code, all) = bundle(&dir, &["--makensis", "none.exe"]);
        assert_eq!(code, 2, "{all}");
        assert!(all.contains("which is no file"), "{all}");
        assert!(!at(&dir, "target/shiba/release/app.exe").exists());
    }
}
