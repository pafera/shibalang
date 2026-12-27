//! `shibac api <pkg>::<module>::<Item>` prints only that item.

fn api(args: &[&str]) -> (i32, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = crate::shibac_cmd()
        .current_dir(dir.path())
        .args(args)
        .output()
        .expect("run shibac");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.code().unwrap_or(-1), text)
}

/// The question a model asks is about a type, not a module.
#[test]
fn an_item_path_prints_only_that_item() {
    let (code, text) = api(&["api", "std::json::Object"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("pub struct Object"), "{text}");
    assert!(text.contains("fn Object::keys(&self)"), "{text}");
    assert!(!text.contains("fn Number::"), "{text}");
}

/// `--json` carries the same filtered set.
#[test]
fn an_item_path_filters_the_json_items() {
    let (code, text) = api(&["api", "std::json::Object", "--json"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("\"pub struct Object\""), "{text}");
    assert!(!text.contains("fn Number::"), "{text}");
}

/// A miss names the items that do exist, so the next query is cheap.
#[test]
fn an_unknown_item_lists_the_modules_items() {
    let (code, text) = api(&["api", "std::json::Nope"]);
    assert_ne!(code, 0, "{text}");
    assert!(text.contains("has no item `Nope`"), "{text}");
    assert!(text.contains("items: "), "{text}");
    assert!(text.contains("JsonError"), "{text}");
}

/// `--item` filters a module, or the whole package, to one item.
#[test]
fn the_item_flag_filters_a_module_and_a_package() {
    let (code, text) = api(&["api", "std::fs", "--item", "read_to_string"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("fn read_to_string"), "{text}");
    assert!(!text.contains("fn write"), "{text}");
    let (code, text) = api(&["api", "std", "--item", "read_to_string"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("fn read_to_string"), "{text}");
    let (code, text) = api(&["api", "std::fs", "--item", "no_such_item"]);
    assert_ne!(code, 0, "{text}");
    assert!(text.contains("has no item `no_such_item`"), "{text}");
}

/// A free function is an item too: `std::fs::read_to_string`.
#[test]
fn a_free_function_path_prints_only_that_function() {
    let (code, text) = api(&["api", "std::fs::read_to_string"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("fn read_to_string"), "{text}");
    assert!(!text.contains("fn write"), "{text}");
}

/// A generic struct's declaration is about the struct, so
/// `api std::str::Split` answers instead of claiming the module has no such
/// item while listing it.
#[test]
fn a_generic_struct_is_found_by_its_name() {
    for (path, declared) in [
        ("std::str::Split", "pub struct Split<"),
        ("std::str::Lines", "pub struct Lines<"),
        ("std::str::Chars", "pub struct Chars<"),
        ("std::str::Bytes", "pub struct Bytes<"),
        ("std::iter_ext::Rev", "pub struct Rev<"),
        ("std::path::Path", "pub struct Path<"),
    ] {
        let (code, text) = api(&["api", path]);
        assert_eq!(code, 0, "{path}: {text}");
        assert!(text.contains(declared), "{path}: {text}");
    }
}

/// `HashMap` is `pub use … Map as HashMap`, so the alias answers with
/// the type it stands for.
#[test]
fn a_reexported_alias_answers_with_its_target() {
    let (code, text) = api(&["api", "std::collections::HashMap"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("pub struct Map<"), "{text}");
}

/// E0715's note points at `shibac api std::iter_ext::Rev`, so that path
/// must resolve — it did not before, and the note led to a dead end.
#[test]
fn the_e0715_note_path_resolves() {
    let (code, text) = api(&["api", "std::iter_ext::Rev"]);
    assert_eq!(code, 0, "{text}");
    assert!(!text.contains("has no item"), "{text}");
}

/// `std::http::v2` names a package as if it were std: the miss says
/// which path to ask, and that path answers outside a package too.
#[test]
fn a_std_prefixed_package_path_names_the_package() {
    let (code, text) = api(&["api", "std::http::v2"]);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("`http` is a package, not a module of `std`: run `shibac api http::v2`"),
        "{text}"
    );
    let (code, text) = api(&["api", "http::v2"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("pub "), "{text}");
    // A real std module is not redirected.
    let (code, text) = api(&["api", "std::fs::File"]);
    assert_eq!(code, 0, "{text}");
}

/// A path descends into inline `mod`s, and `pub use m::*` makes the
/// items of `m` items of the module that re-exports them.
#[test]
fn an_item_path_resolves_inline_modules_and_globs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).expect("src");
    std::fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"pk\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    std::fs::write(
        src.join("lib.shiba"),
        "pub mod inner {\n    pub fn deep() {}\n    pub mod more {\n        pub fn deeper() {}\n    }\n}\npub fn top() {}\n",
    )
    .expect("lib");
    std::fs::write(src.join("sub.shiba"), "pub fn from_glob() {}\n").expect("sub");
    std::fs::write(src.join("re.shiba"), "pub use sub::*\npub fn own() {}\n").expect("re");
    let run = |arg: &str| {
        let out = crate::shibac_cmd()
            .current_dir(dir.path())
            .args(["--no-daemon", "api", arg])
            .output()
            .expect("run shibac");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };
    for (arg, want) in [
        ("pk::inner", "pub fn deep()"),
        ("pk::inner::deep", "pub fn deep()"),
        ("pk::inner::more", "pub fn deeper()"),
        ("pk::inner::more::deeper", "pub fn deeper()"),
        ("pk::re", "pub fn from_glob()"),
    ] {
        let (code, text) = run(arg);
        assert_eq!(code, 0, "{arg}: {text}");
        assert!(text.contains(want), "{arg}: {text}");
    }
    // Plain `api pk` lists the inline modules' items under the
    // module that owns them.
    let (code, text) = run("pk");
    assert_eq!(code, 0, "{text}");
    for want in [
        "pub fn top()",
        "pub fn inner::deep()",
        "pub fn inner::more::deeper()",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    let (code, _) = run("pk::inner::nope::deeper");
    assert_ne!(code, 0);
}

/// Two items of the same name in different inline modules stay distinct in
/// `api`, and a path into an inline module still answers.
#[test]
fn inline_module_items_keep_their_module_prefix() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).expect("src");
    std::fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"pk\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    std::fs::write(
        src.join("lib.shiba"),
        concat!(
            "pub mod inline {\n",
            "    pub struct Inner {\n",
            "        pub x: i32\n",
            "    }\n",
            "    impl Inner {\n",
            "        pub fn get(&self) -> i32 {\n",
            "            self.x\n",
            "        }\n",
            "    }\n",
            "    pub fn f() -> i32 {\n",
            "        1\n",
            "    }\n",
            "}\n",
            "pub fn f() -> i32 {\n",
            "    2\n",
            "}\n",
        ),
    )
    .expect("lib");
    let run = |args: &[&str]| {
        let out = crate::shibac_cmd()
            .current_dir(dir.path())
            .args(["--no-daemon", "api"])
            .args(args)
            .output()
            .expect("run shibac");
        (
            out.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    };
    let (code, text) = run(&["pk"]);
    assert_eq!(code, 0, "{text}");
    let lines: Vec<&str> = text.lines().collect();
    for want in [
        "pub struct inline::Inner",
        "pub field inline::Inner::x: i32",
        "pub fn inline::Inner::get(&self) -> i32",
        "pub fn inline::f() -> i32",
        "pub fn f() -> i32",
    ] {
        assert!(lines.contains(&want), "{want}: {text}");
    }
    assert_eq!(
        lines
            .iter()
            .filter(|line| **line == "pub fn inline::f() -> i32")
            .count(),
        1,
        "{text}"
    );
    let (code, text) = run(&["pk::inline::f"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(text.trim(), "pub fn f() -> i32");
    let (code, text) = run(&["pk::inline::Inner::get"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(text.trim(), "pub fn Inner::get(&self) -> i32");
    let (code, text) = run(&["pk", "--item", "inline::f"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(text.trim(), "pub fn inline::f() -> i32");
}

/// `api` finds a `const fn` (free or a method) by name, however the path is
/// spelled.
#[test]
fn const_fn_items_resolve() {
    for (args, want) in [
        (
            vec!["api", "std::mem::size_of"],
            "pub const fn size_of<T>() -> usize",
        ),
        (
            vec!["api", "std::mem", "--item", "size_of"],
            "pub const fn size_of<T>() -> usize",
        ),
        (
            vec!["api", "std::sync::Mutex::new"],
            "pub const fn Mutex<T>::new(value: T) -> Mutex<T>",
        ),
        (
            vec!["api", "std::sync::Mutex", "--item", "new"],
            "pub const fn Mutex<T>::new(value: T) -> Mutex<T>",
        ),
    ] {
        let (code, text) = api(&args);
        assert_eq!(code, 0, "{args:?}: {text}");
        assert!(text.contains(want), "{args:?}: {text}");
    }
    let (code, text) = api(&["api", "std::mem", "--item", "align_of"]);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("pub const fn align_of<T>() -> usize"),
        "{text}"
    );
    assert!(!text.contains("size_of"), "{text}");
    let (code, text) = api(&["api", "std::sync::Mutex", "--item", "lock"]);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("pub fn Mutex<T>::lock(&self) -> MutexGuard<T>"),
        "{text}"
    );
    // An unknown item still lists what the module does have, const fns too.
    let (code, text) = api(&["api", "std::mem", "--item", "nope"]);
    assert_ne!(code, 0, "{text}");
    assert!(text.contains("has no item `nope`"), "{text}");
    assert!(text.contains("size_of"), "{text}");
    let (code, text) = api(&["api", "std::sync::Mutex", "--item", "nope"]);
    assert_ne!(code, 0, "{text}");
    assert!(text.contains("has no item `Mutex::nope`"), "{text}");
    assert!(text.contains("items: ") && text.contains("Mutex"), "{text}");
}

/// With a type path, `--item` names that type's member only.
#[test]
fn the_item_flag_after_a_type_path_lists_only_its_member() {
    let (code, text) = api(&["api", "std::sync::Mutex", "--item", "new"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("fn Mutex<T>::new("), "{text}");
    assert!(!text.contains("RwLock"), "{text}");
}

/// `--item` may repeat the type path's last segment.
#[test]
fn the_item_flag_may_repeat_the_type_name() {
    for item in ["Mutex::new", "Mutex"] {
        let (code, text) = api(&["api", "std::sync::Mutex", "--item", item]);
        assert_eq!(code, 0, "{item}: {text}");
        assert!(text.contains("fn Mutex<T>::new("), "{item}: {text}");
        assert!(!text.contains("RwLock"), "{item}: {text}");
    }
}
