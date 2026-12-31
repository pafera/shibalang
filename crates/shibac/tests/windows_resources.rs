//! `[windows]` in `shiba.toml`: the icon, the version block and the manifest of a program.

use std::fs;
use std::path::Path;
use std::process::Output;

use tempfile::TempDir;

/// A package `app` with `table` in its manifest and an icon of one picture in `icons/a.ico`.
fn package(table: &str, main: &str) -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "shiba.toml", manifest("1.2.3", table));
    write(dir.path(), "src/main.shiba", main);
    write(dir.path(), "icons/a.ico", icon(1));
    dir
}

fn manifest(version: &str, rest: &str) -> String {
    format!("[package]\nname = \"app\"\nversion = \"{version}\"\n\n{rest}")
}

fn write(dir: &Path, path: &str, bytes: impl AsRef<[u8]>) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().expect("a folder")).expect("mkdir");
    fs::write(path, bytes).expect("write");
}

fn shibac(dir: &Path, args: &[&str]) -> Output {
    let mut command = crate::shibac_cmd();
    command.current_dir(dir).args(args);
    command.output().expect("run shibac")
}

fn said(run: &Output) -> String {
    [&run.stdout, &run.stderr]
        .map(|text| String::from_utf8_lossy(text).into_owned())
        .concat()
}

/// A picture of 16 x 16 pixels, all of the colour `shade`.
fn picture(shade: u8) -> Vec<u8> {
    let mut out = Vec::new();
    for word in [40u32, 16, 32, 0x0020_0001, 0, 0, 0, 0, 0, 0] {
        out.extend(word.to_le_bytes());
    }
    out.extend([shade, shade, shade, 0xFF].repeat(256));
    out.extend([0; 64]);
    out
}

fn icon(shade: u8) -> Vec<u8> {
    let bytes = picture(shade);
    let mut out = vec![0, 0, 1, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0];
    out.extend((bytes.len() as u32).to_le_bytes());
    out.extend(22u32.to_le_bytes());
    out.extend(bytes);
    out
}

#[test]
fn the_table_is_checked_on_every_system() {
    let dir = package("", "fn main() {}\n");
    write(dir.path(), "icons/not.ico", "no");
    for (table, code, line, message) in [
        ("icon = \"icons/none.ico\"", "E1023", 6, "cannot be read"),
        ("icon = \"icons/not.ico\"", "E1023", 6, "not an `.ico` file"),
        ("icon = \"../a.ico\"", "E1023", 6, "outside the package"),
        ("manifest = \"icons/a.ico\"", "E1023", 6, "UTF-8"),
        (
            "copyright = \"a\\nb\"",
            "E1023",
            6,
            "has a control character",
        ),
        ("icons = \"icons/a.ico\"", "E1003", 6, "did you mean `icon`"),
    ] {
        let text = manifest("1.2.3", &format!("[windows]\n{table}\n"));
        write(dir.path(), "shiba.toml", text);
        let run = shibac(dir.path(), &["check"]);
        assert_eq!(run.status.code(), Some(1), "{table}: {}", said(&run));
        let place = format!("\"line\":{line},");
        for part in [code, message, &place] {
            assert!(said(&run).contains(part), "{table}: {}", said(&run));
        }
    }
    write(
        dir.path(),
        "shiba.toml",
        manifest("1.2.70000", "[windows]\n"),
    );
    let run = shibac(dir.path(), &["check"]);
    assert_eq!(run.status.code(), Some(0), "{}", said(&run));
    // One that uses the package does not look at its table.
    write(dir.path(), "user/shiba.toml", "[package]\nname = \"user\"\nversion = \"1.0.0\"\n\n[dependencies]\napp = { path = \"..\" }\n");
    write(dir.path(), "user/src/main.shiba", "fn main() {}\n");
    let bad = manifest(
        "1.2.3",
        "[windows]\nicon = \"../a.ico\"\ncopyright = \"a\\nb\"\n",
    );
    write(dir.path(), "shiba.toml", bad);
    let run = shibac(&dir.path().join("user"), &["check"]);
    assert_eq!(run.status.code(), Some(0), "{}", said(&run));
    // After a good check, only the icon changes.
    let good = manifest("1.2.3", "[windows]\nicon = \"icons/a.ico\"\n");
    write(dir.path(), "shiba.toml", good);
    let run = shibac(dir.path(), &["check"]);
    assert_eq!(run.status.code(), Some(0), "{}", said(&run));
    write(dir.path(), "icons/a.ico", &icon(1)[..100]);
    let run = shibac(dir.path(), &["check"]);
    assert!(said(&run).contains("outside the file"), "{}", said(&run));
}

/// A published package can be installed, however its table spells the paths.
#[test]
fn a_published_package_has_its_files_by_plain_names() {
    let dir = package("", "fn main() {}\n");
    let index = tempfile::tempdir().expect("tempdir");
    let url = format!("file://{}", index.path().display());
    for (at, icon) in ["icons/a.ico", "icons/./a.ico", "./icons//a.ico"]
        .iter()
        .enumerate()
    {
        let table = format!("[windows]\nicon = \"{icon}\"\n");
        write(
            dir.path(),
            "shiba.toml",
            manifest(&format!("1.0.{at}"), &table),
        );
        let mut command = crate::shibac_cmd();
        command
            .current_dir(dir.path())
            .arg("publish")
            .env("SHIBA_REGISTRY", &url);
        let run = command.output().expect("run");
        assert_eq!(run.status.code(), Some(0), "{}", said(&run));
        let tar = index.path().join(format!("packages/app/app-1.0.{at}.tar"));
        let bytes = fs::read(&tar).expect("the tarball");
        let name = b"icons/a.ico\0";
        assert!(
            bytes.chunks(512).any(|block| block.starts_with(name)),
            "{icon}"
        );
    }
    let table = "[windows]\nicon = \"icons/a.ico::$DATA\"\n";
    write(dir.path(), "shiba.toml", manifest("1.1.0", table));
    let run = shibac(dir.path(), &["check"]);
    assert!(said(&run).contains("E1023"), "{}", said(&run));
}

/// The others work without the icon.
#[test]
fn only_what_uses_the_files_reads_them() {
    let dir = package(
        "[windows]\nicon = \"icons/none.ico\"\n",
        "fn main() {}\n\n#[test]\nfn t() {}\n",
    );
    for command in ["check", "build", "run", "test", "bench", "publish"] {
        let run = shibac(dir.path(), &[command]);
        assert_ne!(run.status.code(), Some(0), "{command}");
        for part in ["E1023", "cannot be read", "\"line\":6,"] {
            assert!(said(&run).contains(part), "{command}: {}", said(&run));
        }
    }
    for command in ["fmt", "tree", "doc", "update"] {
        let run = shibac(dir.path(), &[command]);
        assert_eq!(run.status.code(), Some(0), "{command}: {}", said(&run));
    }
    // What the table says itself is wrong for all.
    let bad = manifest("1.2.3", "[windows]\ncopyright = \"a\\nb\"\n");
    write(dir.path(), "shiba.toml", bad);
    assert!(said(&shibac(dir.path(), &["tree"])).contains("E1023"));
}

/// Every resource of a program, as (type, name, bytes), read from its `.rsrc` section.
#[cfg(windows)]
fn resources(program: &Path) -> Vec<(u32, u32, Vec<u8>)> {
    let bytes = fs::read(program).expect("the program");
    let half = |at: usize| usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four")) as usize;
    let pe = word(0x3C);
    let table = word(pe + 24 + 112 + 16);
    if table == 0 {
        return Vec::new();
    }
    let sections = pe + 24 + half(pe + 20);
    let place = |rva: usize| {
        (0..half(pe + 6))
            .map(|at| sections + 40 * at)
            .find(|&at| (word(at + 12)..word(at + 12) + word(at + 8)).contains(&rva))
            .map(|at| rva - word(at + 12) + word(at + 20))
            .expect("a section")
    };
    let start = place(table);
    // A folder: 16 bytes, then for each entry its number and where it leads.
    let entries = |at: usize| -> Vec<(usize, usize)> {
        let count = half(start + at + 12) + half(start + at + 14);
        let entry = |index: usize| start + at + 16 + 8 * index;
        let read = |index: usize| (word(entry(index)), word(entry(index) + 4) & 0x7FFF_FFFF);
        (0..count).map(read).collect()
    };
    let mut found = Vec::new();
    for (kind, names) in entries(0) {
        for (name, languages) in entries(names) {
            for (_, data) in entries(languages) {
                let (at, size) = (place(word(start + data)), word(start + data + 4));
                found.push((kind as u32, name as u32, bytes[at..at + size].to_vec()));
            }
        }
    }
    found
}

#[cfg(windows)]
fn holds(bytes: &[u8], text: &str) -> bool {
    let text: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    bytes.windows(text.len()).any(|part| part == text)
}

#[cfg(windows)]
#[test]
fn a_program_has_its_icon_version_and_manifest() {
    let table = "[windows]\nicon = \"icons/a.ico\"\nproduct-name = \"Größe 1\"\n";
    let dir = package(table, "fn main() {\n    println(\"hi\")\n}\n");
    let mut builds = vec![("debug", "cranelift"), ("release", "cranelift")];
    if cfg!(feature = "llvm") {
        builds.extend([("debug", "llvm"), ("release", "llvm")]);
    }
    for (profile, backend) in builds {
        let choice = format!("{table}\n[profile.{profile}]\nbackend = \"{backend}\"\n");
        write(dir.path(), "shiba.toml", manifest("1.2.3", &choice));
        let args: &[&str] = match profile {
            "release" => &["build", "--release"],
            _ => &["build"],
        };
        let run = shibac(dir.path(), args);
        assert_eq!(run.status.code(), Some(0), "{}", said(&run));
        let program = dir.path().join(format!("target/shiba/{profile}/app.exe"));
        let found = resources(&program);
        let ids: Vec<(u32, u32)> = found.iter().map(|one| (one.0, one.1)).collect();
        assert_eq!(ids, [(3, 1), (14, 32512), (16, 1), (24, 1)], "{backend}");
        assert_eq!(found[0].2, picture(1));
        for text in ["1.2.3", "app.exe", "Größe 1"] {
            assert!(holds(&found[2].2, text), "{text}");
        }
        assert!(String::from_utf8_lossy(&found[3].2).contains("Common-Controls"));
        let ran = std::process::Command::new(&program).output().expect("run");
        assert!(ran.status.success() && ran.stdout.starts_with(b"hi"));
    }
}

#[cfg(windows)]
#[test]
fn only_a_change_links_again() {
    let table = "[windows]\nicon = \"icons/a.ico\"\nmanifest = \"a.xml\"\n";
    let dir = package(table, "fn main() {}\n");
    write(
        dir.path(),
        "a.xml",
        "<assembly xmlns=\"urn:schemas-microsoft-com:asm.v1\" manifestVersion=\"1.0\"/>",
    );
    let program = dir.path().join("target/shiba/debug/app.exe");
    let build = || {
        let run = shibac(dir.path(), &["build"]);
        assert_eq!(run.status.code(), Some(0), "{}", said(&run));
        let written = fs::metadata(&program).and_then(|meta| meta.modified());
        (written.expect("a time"), resources(&program))
    };
    let first = build();
    assert_eq!(build(), first);
    // The same bytes, written again.
    write(dir.path(), "icons/a.ico", icon(1));
    assert_eq!(build(), first);
    write(dir.path(), "icons/a.ico", icon(2));
    let second = build();
    assert_eq!(second.1[0].2, picture(2));
    let xml =
        "<assembly xmlns=\"urn:schemas-microsoft-com:asm.v1\" manifestVersion=\"1.0\"> </assembly>";
    write(dir.path(), "a.xml", xml);
    let third = build();
    assert_eq!(third.1[3].2, xml.as_bytes());
    let named = format!("{table}company-name = \"Some Company\"\n");
    write(dir.path(), "shiba.toml", manifest("1.2.3", &named));
    assert!(holds(&build().1[2].2, "Some Company"));
    write(dir.path(), "shiba.toml", manifest("1.2.4", &named));
    let last = build();
    assert!(holds(&last.1[2].2, "1.2.4"));
    // From nothing, the same bytes again.
    let bytes = fs::read(&program).expect("read");
    fs::remove_dir_all(dir.path().join("target")).expect("remove");
    build();
    let same = fs::read(&program).expect("read") == bytes;
    assert!(same, "another program");
    // Without the table there is nothing.
    write(dir.path(), "shiba.toml", manifest("1.2.4", ""));
    assert_eq!(build().1, []);
}

/// `TaskDialogIndirect` is only in version 6 of the library, which the manifest asks for:
/// without it the program does not start.
#[cfg(windows)]
#[test]
fn a_test_program_has_the_manifest_and_a_library_nothing() {
    let c = "[dependencies.c.dialog]\nheader = \"src/dialog.h\"\nsources = [\"src/dialog.c\"]\n\
             link = [\"comctl32\"]\n";
    let main =
        "import c \"src/dialog.h\" as dialog\n\nfn main() {}\n\n#[test]\nfn is_there() {\n    \
                assert(unsafe { dialog::is_there() } == 1)\n}\n";
    let dir = package(&format!("[windows]\n\n{c}"), main);
    write(dir.path(), "src/dialog.h", "int is_there(void);\n");
    let body = "#include <windows.h>\n#include <commctrl.h>\n\nint is_there(void) {\n    \
                return TaskDialogIndirect(NULL, NULL, NULL, NULL) == E_INVALIDARG;\n}\n";
    write(dir.path(), "src/dialog.c", body);
    let run = shibac(dir.path(), &["test"]);
    assert_eq!(run.status.code(), Some(0), "{}", said(&run));
    write(dir.path(), "shiba.toml", manifest("1.2.3", c));
    let run = shibac(dir.path(), &["test"]);
    assert_ne!(run.status.code(), Some(0), "{}", said(&run));

    // The tests of a library are a program too.
    let of_lib = main.replace("fn main() {}\n\n", "");
    let dir = package(&format!("[windows]\n\n{c}"), "");
    fs::remove_file(dir.path().join("src/main.shiba")).expect("remove");
    write(dir.path(), "src/lib.shiba", of_lib);
    write(dir.path(), "src/dialog.h", "int is_there(void);\n");
    write(dir.path(), "src/dialog.c", body);
    let run = shibac(dir.path(), &["test"]);
    assert_eq!(run.status.code(), Some(0), "{}", said(&run));

    let dir = package("[windows]\n", "fn main() {}\n");
    fs::remove_file(dir.path().join("src/main.shiba")).expect("remove");
    let library = "pub extern \"c\" fn one() -> i32 {\n    1\n}\n";
    write(dir.path(), "src/lib.shiba", library);
    let run = shibac(dir.path(), &["build", "--emit", "cdylib"]);
    assert_eq!(run.status.code(), Some(0), "{}", said(&run));
    assert_eq!(
        resources(&dir.path().join("target/shiba/debug/app.dll")),
        []
    );
}
