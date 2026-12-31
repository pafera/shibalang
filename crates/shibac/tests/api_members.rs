//! `shibac api`/`doc`/`map` show variants, trait methods and fields;
//! `--docs` prints whole docs; `--search` spans std and the dependencies.

use std::fs;
use std::path::Path;

fn shibac(dir: &Path, args: &[&str]) -> (i32, String) {
    let output = crate::shibac_cmd()
        .current_dir(dir)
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

const LIB: &str = r"/// Where a shape goes.
///
/// Second paragraph.
pub enum Place {
    /// Nowhere.
    Nowhere,
    At(i32, String),
    Span { lo: u32, hi: u32 },
}

pub struct Point<T> {
    pub x: T,
    /// Hidden from no one.
    pub y: T,
    secret: i32,
}

pub struct Pair(pub i32, i32)

/// Things that name themselves.
pub trait Named {
    type Id
    const LIMIT: usize = 3
    fn name(&self) -> String
    fn shout(&self) -> String {
        self.name()
    }
}

struct Inner { n: i32 }

impl Inner {
    pub fn leak(&self) -> i32 {
        self.n
    }
}

pub struct Wrap<S, C> { s: S, c: C }

pub trait Service {
    type Conn
}

impl<S, C> Wrap<S, C> where S: Service<Conn = C> {
    pub fn into_conn(self) -> C {
        self.c
    }
}
";

fn package() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(dir.path().join("src/lib.shiba"), LIB).expect("lib");
    dir
}

#[test]
fn api_lists_variants_fields_and_trait_methods() {
    let dir = package();
    let (code, text) = shibac(dir.path(), &["api"]);
    assert_eq!(code, 0, "{text}");
    for line in [
        "pub variant Place::Nowhere\n",
        "pub variant Place::At(i32, String)\n",
        "pub variant Place::Span { lo: u32, hi: u32 }\n",
        "pub field Point<T>::x: T\n",
        "pub field Point<T>::y: T\n",
        "pub field Pair::0: i32\n",
        "pub type Named::Id\n",
        "pub const Named::LIMIT: usize = ..\n",
        "pub fn Named::name(&self) -> String\n",
        "pub fn Named::shout(&self) -> String { .. }\n",
    ] {
        assert!(text.contains(line), "missing {line:?}: {text}");
    }
    assert!(!text.contains("secret"), "{text}");
    assert!(!text.contains("Pair::1"), "{text}");
}

#[test]
fn api_hides_impls_of_types_that_are_not_pub() {
    let dir = package();
    let (_, text) = shibac(dir.path(), &["api"]);
    assert!(!text.contains("Inner"), "{text}");
}

#[test]
fn an_impl_method_declares_what_it_names() {
    let dir = package();
    let (_, text) = shibac(dir.path(), &["api"]);
    assert!(
        text.contains("pub fn Wrap<S, C>::into_conn(self) -> C where S: Service<Conn = C>\n"),
        "{text}"
    );
}

#[test]
fn an_item_path_covers_its_members() {
    let dir = package();
    let (code, text) = shibac(dir.path(), &["api", "app::Place"]);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("pub variant Place::At(i32, String)"),
        "{text}"
    );
    assert!(!text.contains("Point"), "{text}");
}

#[test]
fn docs_prints_the_whole_comment() {
    let dir = package();
    let (_, text) = shibac(dir.path(), &["api", "--docs"]);
    assert!(
        text.contains("/// Where a shape goes.\n///\n/// Second paragraph.\npub enum Place"),
        "{text}"
    );
    assert!(
        text.contains("/// Nowhere.\npub variant Place::Nowhere"),
        "{text}"
    );
}

#[test]
fn doc_and_map_show_members() {
    let dir = package();
    let (code, text) = shibac(dir.path(), &["doc"]);
    assert_eq!(code, 0, "{text}");
    let md = fs::read_to_string(dir.path().join("target/doc/app.md")).expect("doc");
    assert!(
        md.contains("### `pub variant Place::Nowhere`\n\nNowhere."),
        "{md}"
    );
    assert!(md.contains("Second paragraph."), "{md}");
    let (code, text) = shibac(dir.path(), &["map"]);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("pub variant Place::At(i32, String)"),
        "{text}"
    );
}

#[test]
fn search_spans_std_and_the_dependencies() {
    let dir = package();
    let (code, text) = shibac(dir.path(), &["api", "--search", "SECOND PARAGRAPH"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("app::Place: pub enum Place"), "{text}");
    let (code, text) = shibac(dir.path(), &["api", "--search", "read_to_string"]);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("std::fs::read_to_string: pub fn read_to_string"),
        "{text}"
    );
    let (code, text) = shibac(dir.path(), &["api", "--search", "zzzqqq"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("no item matches"), "{text}");
}

#[test]
fn search_works_outside_a_package() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (code, text) = shibac(dir.path(), &["api", "--search", "read_to_string"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("std::fs::read_to_string"), "{text}");
}

/// The http package's connection internals are `pub(package)`.
#[test]
fn http_api_shows_no_connection_internals() {
    let http = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/http");
    let dir = tempfile::tempdir().expect("tempdir");
    let (code, text) = shibac(dir.path(), &["api", http.to_str().expect("utf8")]);
    assert_eq!(code, 0, "{text}");
    for hidden in ["Conn", "Wire", "Control", "Pool"] {
        assert!(!text.contains(&format!("{hidden}::")), "{hidden}: {text}");
    }
    assert!(
        text.contains("pub variant SseItem::Comment(String)"),
        "{text}"
    );
}

#[test]
fn api_hides_impls_of_a_hidden_type_declared_in_another_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(
        dir.path().join("src/lib.shiba"),
        "mod other\n\npub fn f() {\n}\n\npub(package) struct Hid {\n    pub n: i32\n}\n",
    )
    .expect("lib");
    fs::write(
        dir.path().join("src/other.shiba"),
        "use super::Hid\n\nimpl Hid {\n    pub fn leaked(&self) -> i32 {\n        self.n\n    }\n}\n",
    )
    .expect("other");
    let (_, text) = shibac(dir.path(), &["api"]);
    assert!(text.contains("pub fn f()"), "{text}");
    assert!(!text.contains("leaked"), "{text}");
}

#[test]
fn api_keeps_the_impls_of_a_pub_type_that_shares_a_private_ones_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    let src =
        |name: &str, text: &str| fs::write(dir.path().join("src").join(name), text).expect(name);
    src("lib.shiba", "mod a\nmod b\n\npub fn f() {\n}\n");
    src("a.shiba", "struct Twin {\n    n: i32\n}\n\nimpl Twin {\n    pub fn private_one(&self) -> i32 {\n        self.n\n    }\n}\n");
    src("b.shiba", "pub struct Twin {\n    pub n: i32\n}\n\nimpl Twin {\n    pub fn public_one(&self) -> i32 {\n        self.n\n    }\n}\n");
    let (_, text) = shibac(dir.path(), &["api"]);
    assert!(text.contains("public_one"), "{text}");
    assert!(!text.contains("private_one"), "{text}");
}

#[test]
fn doc_shows_the_types_a_derive_makes() {
    let lib = "#[derive(Clone, SoA, Serialize)]\n#[json(view(short(x)))]\npub struct P {\n    pub x: f32\n    y: i32\n}\n\n#[derive(SoA)]\nstruct Own {\n    z: i32\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir(dir.path().join("src")).expect("src");
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";
    fs::write(dir.path().join("shiba.toml"), manifest).expect("manifest");
    fs::write(dir.path().join("src/lib.shiba"), lib).expect("lib");
    let (code, text) = shibac(dir.path(), &["doc"]);
    assert_eq!(code, 0, "{text}");
    let md = fs::read_to_string(dir.path().join("target/doc/app.md")).expect("doc");
    let (code, api) = shibac(dir.path(), &["api"]);
    assert_eq!(code, 0, "{api}");
    for text in [&md, &api] {
        assert!(
            text.contains("pub field PVec::x: std::vec::Vec<f32>"),
            "{text}"
        );
        assert!(text.contains("PVec::push(&mut self, value: P)"), "{text}");
        for not in ["PVec::y", "Own", "__"] {
            assert!(!text.contains(not), "{not}\n{text}");
        }
    }
    // The views of the JSON derive are for `api` only.
    assert!(!md.contains("to_json_short"), "{md}");
    assert!(api.contains("to_json_short"), "{api}");
}

/// What only a reference to it gives a loop says so.
#[test]
fn a_loop_by_value_says_to_borrow() {
    let main = "#[derive(SoA)]\nstruct P {\n    x: f32\n}\n\nfn main() {\n    let all = PVec::new()\n    for row in all {}\n    for row in 1.5 {}\n}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir(dir.path().join("src")).expect("src");
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";
    fs::write(dir.path().join("shiba.toml"), manifest).expect("manifest");
    fs::write(dir.path().join("src/main.shiba"), main).expect("main");
    let (_, text) = shibac(dir.path(), &["check"]);
    let hint = "cannot be iterated by value, only by reference: write `&` or `&mut` before it";
    assert!(text.contains(&format!("`PVec` {hint}")), "{text}");
    assert_eq!(text.matches(hint).count(), 1, "{text}");
}
