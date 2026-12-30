//! Integers that nothing gives a type, `i32` in Rust and `i64` in shiba, in random forms: where
//! `rustc`'s build prints something else than the imported one, the import has written `i32` or
//! `PORT.md` names the line. `SHIBA_INTEGER_FORMS=5000` tries that many.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

use crate::import::{shibac, tree};

/// Everything here answers in another way for an `i32` and an `i64`.
const TYPES: &str = r#"#![allow(warnings, arithmetic_overflow, unconditional_panic)]
use std::any::Any;
use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::ops::{Add, AddAssign, Mul, Shl, Sub};

#[derive(Debug, Clone, Copy)]
struct V;
#[derive(Debug, Clone, PartialEq)]
struct T(&'static str);
#[derive(Debug)]
struct Set(&'static str, usize);
trait Show {
    fn show(&self) -> String;
    fn label(&self) -> &'static str { "default" }
}
trait Make { fn make() -> Self; }
fn size<T>(_: T) -> usize { std::mem::size_of::<T>() }
fn make<T: Make>() -> T { T::make() }
impl std::fmt::Display for dyn Show {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "<{}>", self.show()) }
}
"#;

const IMPLS: &str = r#"
impl PartialEq<INT> for V { fn eq(&self, _: &INT) -> bool { println!("eq INT"); true } }
impl PartialOrd<INT> for V {
    fn partial_cmp(&self, _: &INT) -> Option<std::cmp::Ordering> { println!("cmp INT"); None }
}
impl Add<INT> for V { type Output = String; fn add(self, n: INT) -> String { format!("V+INT {n}") } }
impl Sub<INT> for V { type Output = String; fn sub(self, n: INT) -> String { format!("V-INT {n}") } }
impl Mul<INT> for V { type Output = String; fn mul(self, n: INT) -> String { format!("V*INT {n}") } }
impl Shl<INT> for V { type Output = String; fn shl(self, n: INT) -> String { format!("V<<INT {n}") } }
impl AddAssign<INT> for V { fn add_assign(&mut self, n: INT) { println!("V+=INT {n}"); } }
impl From<INT> for T { fn from(_: INT) -> T { T("INT") } }
impl Show for INT { fn show(&self) -> String { format!("INT {self}") } }
impl Make for INT { fn make() -> INT { std::mem::size_of::<INT>() as INT } }
impl FromIterator<INT> for Set {
    fn from_iter<I: IntoIterator<Item = INT>>(all: I) -> Set { Set("INT", all.into_iter().count()) }
}
"#;

struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % end
    }

    fn of<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len())]
    }

    /// An integer of no type; `v` and `w` are such variables.
    fn int(&mut self) -> String {
        let few = ["5", "-1", "-4", "7", "0", "v", "w", "1", "-v", "300"];
        match self.below(9) {
            0 => format!("({} + {})", self.of(&few), self.of(&few)),
            1 => format!(
                "(if t {{ {} }} else {{ {} }})",
                self.of(&few),
                self.of(&few)
            ),
            2 => format!("({} * 3 - 9)", self.of(&few)),
            3 => format!("(1 << {})", self.of(&["3", "31", "30", "k"])),
            4 => format!("{{ let a = {}; a }}", self.of(&few)),
            _ => self.of(&few).to_string(),
        }
    }

    fn list(&mut self) -> String {
        let (a, b) = (self.int(), self.int());
        match self.below(4) {
            0 => format!("vec![{a}, {b}]"),
            1 => format!("[{a}; 2]"),
            2 => format!("Some({a})"),
            _ => format!("[{a}, {b}]"),
        }
    }

    /// A `println!` whose template names what it writes in every way there is.
    fn print(&mut self) -> String {
        let mut text = String::new();
        let (mut given, mut named) = (Vec::new(), Vec::new());
        for _ in 0..=self.below(4) {
            let how = self.of(&[
                "", ":x", ":?", ":#x", ":b", ":>9", ":x<4", ":o", ":08X", ":e",
            ]);
            match self.below(8) {
                0 | 1 => {
                    let _ = write!(text, "{{{}{how}}} ", self.of(&["v", "w"]));
                }
                2 => {
                    let name = format!("n{}", named.len());
                    let _ = write!(text, "{{{name}{how}}} ");
                    named.push(format!("{name} = {}", self.int()));
                }
                3 => {
                    let how = self.of(&[":x?", ":?", ":X?"]);
                    let _ = write!(text, "{{{how}}} ");
                    given.push(self.list());
                }
                4 => {
                    text.push_str("{:.*} ");
                    given.push("2".to_string());
                    given.push("1.5".to_string());
                }
                5 => {
                    text.push_str("{{x:x}} {:1$} ");
                    // Only right as the first: else it names another.
                    if !given.is_empty() {
                        text.truncate(text.len() - "{:1$} ".len());
                        continue;
                    }
                    given.push(self.int());
                    given.push("6".to_string());
                    text.push_str("{} ");
                }
                _ => {
                    let _ = write!(text, "{{{how}}} ");
                    given.push(self.int());
                }
            }
        }
        given.append(&mut named);
        let given: String = given.iter().map(|one| format!(", {one}")).collect();
        let make = self.of(&["println!(@);", "let s = format!(@); println!(\"{s}\");"]);
        make.replace('@', &format!("\"{text}\"{given}"))
    }

    fn convert(&mut self) -> String {
        let (n, m) = (self.int(), self.int());
        match self.below(10) {
            0 => format!("let t: T = {n}.into(); println!(\"{{t:?}}\");"),
            1 => format!("fn g(t: bool, k: u32) -> T {{ let (v, w) = (3, -2); {n}.into() }} println!(\"{{:?}}\", g(t, k));"),
            2 => format!("let l: Vec<T> = vec![{n}.into(), {m}.into()]; println!(\"{{l:?}}\");"),
            3 => format!("let l: Vec<T> = [{n}, {m}].into_iter().map(|x| x.into()).collect(); println!(\"{{l:?}}\");"),
            4 => format!("let f: f64 = {n}.into(); println!(\"{{f}}\");"),
            5 => format!("println!(\"{{}}\", i64::from({n}));"),
            6 => format!("println!(\"{{:?}}\", T::from({n}));"),
            7 => format!("let s: Set = [{n}, {m}].into_iter().collect(); println!(\"{{s:?}}\");"),
            8 => format!("println!(\"{{:?}}\", (0..3).map(|x| x + {n}).collect::<Set>());"),
            _ => format!("println!(\"{{}} {{:?}}\", {n}.to_string(), {n}.cmp(&{m}));"),
        }
    }

    fn cast(&mut self) -> String {
        let (n, m) = (self.int(), self.int());
        let number = self.of(&[
            "u8", "i8", "u32", "u64", "i64", "i128", "f64", "usize", "i16",
        ]);
        match self.below(9) {
            0 => format!("let b = Box::new({n}) as Box<dyn Show>; println!(\"{{}}\", b.show());"),
            1 => format!("let b = &{n} as &dyn Any; println!(\"{{}}\", b.is::<i32>());"),
            2 => format!("let b = Box::new({n}) as Box<dyn Any>; println!(\"{{}}\", b.downcast_ref::<i32>().is_some());"),
            3 => format!("let b: Box<dyn Show> = Box::new({n}); println!(\"{{}} {{b}}\", b.show());"),
            4 => format!("let l: Vec<Box<dyn Show>> = vec![Box::new({n}), Box::new({m})]; for one in &l {{ println!(\"{{}}\", one.show()); }}"),
            5 => format!("let l = [&{n} as &dyn Show, &{m}]; println!(\"{{}} {{}}\", l[0].show(), l[1].show());"),
            6 => format!("let b: &dyn Show = &{n}; println!(\"{{b}}\");"),
            _ => format!("println!(\"{{}}\", {n} as {number});"),
        }
    }

    fn operate(&mut self) -> String {
        let n = self.int();
        let op = self.of(&["==", "<", ">=", "!="]);
        let sum = self.of(&["+", "-", "*", "<<"]);
        match self.below(9) {
            0 | 1 => format!("println!(\"{{}}\", V {op} {n});"),
            2 => format!("println!(\"{{}}\", V {sum} {n});"),
            3 => format!("println!(\"{{}}\", {n} + V);"),
            4 => format!("let mut o = V; o += {n};"),
            5 => format!("println!(\"{{}}\", vec![V] == vec![{n}]);"),
            6 => format!("assert_eq!(V, {n}); assert!(V == {n}, \"no {{}}\", 1);"),
            7 => format!("let o = V; if o {op} {n} {{ println!(\"yes\"); }}"),
            _ => format!("println!(\"{{:?}}\", [V, V].iter().filter(|o| **o == {n}).count());"),
        }
    }

    fn other(&mut self) -> String {
        let (n, m) = (self.int(), self.int());
        match self.below(20) {
            12 => format!("let a = [{n}, {m}].iter().copied().filter(|x| *x > 9).max().unwrap_or_default() - 1; println!(\"{{a:#x}}\");"),
            13 => format!("let a = match ({n}, {m}) {{ (x, 3) | (3, x) => x, _ => 0 }}; println!(\"{{a:x}}\");"),
            14 => {
                let to = self.of(&["Arc<_>", "Mutex<_>", "Cell<_>", "Option<_>", "Box<_>"]);
                format!("let a: {to} = {n}.into(); println!(\"{{}}\", std::mem::size_of_val(&a));")
            }
            15 => format!("for (a, b) in (2147483645 + {n}..).zip(\"abcd\".chars()) {{ println!(\"{{a}}{{b}}\"); }}"),
            16 => format!("println!(\"{{:?}}\", (2147480000 + {n}..).step_by(1000).take(9).last());"),
            17 => format!("let a: Vec<i64> = [0, 4, 65536].iter().map(|i| -(i * 32768) as i64 + 0 * ({n}) as i64).collect(); println!(\"{{a:?}}\");"),
            18 => format!("let d = if t {{ -1 }} else {{ {n} }}; println!(\"{{}}\", -2147483648 {} d);", self.of(&["%", "/"])),
            19 => format!("let mut a = {n}; for _ in 0..{} {{ a *= -7; a -= {m}; }} println!(\"{{a}}\");", self.of(&["2", "9", "20"])),
            0 => format!("println!(\"{{}}\", size({n}));"),
            1 => format!("let a = Some({n}); println!(\"{{}}\", size(a));"),
            2 => format!("let mut a = {n}; a += {m}; a <<= 2; println!(\"{{a:x}}\");"),
            3 => format!("let a = loop {{ break make() }}; println!(\"{{}} {{a}}\", a == {n});"),
            4 => format!("let a = if t {{ Some({n}) }} else {{ Some(make()) }}; println!(\"{{a:?}}\");"),
            5 => format!("let a = make(); println!(\"{{}} {{a}}\", a == {n});"),
            6 => format!("let a: i64 = [{n}, {m}].iter().map(|x| *x as i64).sum(); println!(\"{{a}}\");"),
            7 => format!("match {n} {{ 5 => println!(\"five\"), a => println!(\"{{a}} {{}}\", a.show()) }}"),
            8 => format!("let a = [{n}, {m}]; println!(\"{{:?}} {{}}\", a.iter().max(), a.contains(&make()));"),
            9 => format!("println!(\"{{}}\", {n}.count_ones());"),
            10 => format!("println!(\"{{}}\", ({n}).max(make()));"),
            _ => format!("let a = ({n}, \"a\"); println!(\"{{a:?}} {{}}\", a.0.show());"),
        }
    }

    fn form(&mut self) -> String {
        let form = match self.below(10) {
            0..3 => self.print(),
            3 | 4 => self.convert(),
            5 | 6 => self.cast(),
            7 | 8 => self.operate(),
            _ => self.other(),
        };
        match self.below(6) {
            0 => format!("if t {{ {form} }}"),
            1 => format!("for _ in 0..2 {{ {form} }}"),
            2 => format!("let work = || {{ {form} }}; work();"),
            _ => form,
        }
    }
}

/// A program with a line for each form of `forms`.
fn program(forms: &BTreeMap<usize, String>) -> String {
    let mut text = TYPES.to_string();
    for int in ["i32", "i64"] {
        text.push_str(&IMPLS.replace("INT", int));
    }
    for int in ["i32", "i64"] {
        let _ = writeln!(
            text,
            "impl Add<V> for {int} {{ type Output = String; \
             fn add(self, _: V) -> String {{ format!(\"{int}+V {{self}}\") }} }}"
        );
    }
    for (at, form) in forms {
        let _ = writeln!(
            text,
            "fn form{at}(t: bool, k: u32) {{\n    let (v, w) = (3, -2);\n    {form}\n}}"
        );
    }
    text.push_str("fn main() {\n");
    for at in forms.keys() {
        // An overflow ends one form only.
        let _ = writeln!(
            text,
            "    println!(\"#{at}\");\n    \
             if std::thread::spawn(|| form{at}(true, 4)).join().is_err() {{ println!(\"panic\"); }}"
        );
    }
    text.push_str("}\n");
    text
}

/// By line of `text`, the form it is of.
fn owners(text: &str) -> Vec<Option<usize>> {
    let mut now = None;
    let own = |line: &str| {
        let name = line.strip_prefix("fn form");
        if let Some(name) = name {
            now = name.split('(').next().and_then(|at| at.parse().ok());
        } else if line.starts_with("fn ") {
            now = None;
        }
        now
    };
    text.lines().map(own).collect()
}

/// By form, what a program printed for it.
fn answers(text: &str) -> BTreeMap<usize, String> {
    let mut all: BTreeMap<usize, String> = BTreeMap::new();
    let mut now = 0;
    for line in text.lines() {
        if let Some(at) = line.strip_prefix('#').and_then(|at| at.parse().ok()) {
            now = at;
            all.entry(now).or_default();
        } else if let Some(own) = all.get_mut(&now) {
            own.push_str(line);
            own.push('\n');
        }
    }
    all
}

/// What `rustc`'s build prints, with the forms it does not take dropped from `forms`.
fn rust(dir: &Path, forms: &mut BTreeMap<usize, String>) -> BTreeMap<usize, String> {
    let (main, exe) = (dir.join("main.rs"), dir.join(crate::exe_name("app")));
    for _ in 0..4 {
        let text = program(forms);
        fs::write(&main, &text).expect("write");
        let built = Command::new("rustc")
            .args([
                "--edition=2021",
                "--error-format=short",
                "-Coverflow-checks=on",
                "-o",
            ])
            .arg(&exe)
            .arg(&main)
            .output()
            .expect("run rustc");
        if built.status.success() {
            let ran = Command::new(&exe).output().expect("run the Rust program");
            return answers(&String::from_utf8_lossy(&ran.stdout));
        }
        let said = String::from_utf8_lossy(&built.stderr).into_owned();
        let owners = owners(&text);
        let before = forms.len();
        for line in said.lines().filter(|line| line.contains(": error")) {
            let at = line.split("main.rs:").nth(1);
            let at = at.and_then(|at| at.split(':').next()?.parse::<usize>().ok());
            if let Some(form) = at.and_then(|at| *owners.get(at - 1)?) {
                forms.remove(&form);
            }
        }
        assert!(forms.len() < before, "{said}");
    }
    panic!("rustc still has errors");
}

/// The places `PORT.md` names for integers without a type.
fn noted(out: &Path) -> BTreeSet<usize> {
    let mut lines = BTreeSet::new();
    for name in ["PORT.md", "PORT-rest.md"] {
        let text = fs::read_to_string(out.join(name)).unwrap_or_default();
        for line in text
            .lines()
            .filter(|line| line.contains("An integer that nothing"))
        {
            for place in line.split("src/main.shiba:").skip(1) {
                // `src/main.shiba:3`, 7
                for one in place.split(", ") {
                    let end = one.find(|ch: char| !ch.is_ascii_digit());
                    lines.extend(one[..end.unwrap_or(one.len())].parse::<usize>());
                }
            }
        }
    }
    lines
}

/// The forms whose difference nothing says, and how many forms were compared and differed.
fn compare(mut forms: BTreeMap<usize, String>) -> (Vec<String>, usize, usize) {
    let work = tempfile::tempdir().expect("tempdir");
    let rust = rust(work.path(), &mut forms);
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    for _ in 0..5 {
        let dir = tree(&[
            ("rs/Cargo.toml", manifest),
            ("rs/src/main.rs", &program(&forms)),
        ]);
        let (code, data, all) = shibac(dir.path(), &["import", "rs", "out", "--json"]);
        assert_eq!(code, 0, "{all}");
        let out = dir.path().join("out");
        let text = fs::read_to_string(out.join("src/main.shiba")).expect("main.shiba");
        let owners = owners(&text);
        if data["data"]["errors"] != 0 {
            // A form that shiba does not take is told as an error.
            let (_, _, said) = shibac(&out, &["check", "--error-limit", "0"]);
            let before = forms.len();
            for line in said.lines() {
                let diag: Value = serde_json::from_str(line).unwrap_or(Value::Null);
                if diag["severity"] != "error" {
                    continue;
                }
                let at = diag["spans"][0]["line"].as_u64().unwrap_or(0) as usize;
                let form = at.checked_sub(1).and_then(|at| *owners.get(at)?);
                if let Some(form) = form.and_then(|form| forms.remove(&form)) {
                    println!("{}: {form}", diag["message"]);
                }
            }
            assert!(forms.len() < before, "{said}");
            continue;
        }
        let ran = crate::shibac_cmd().current_dir(&out).arg("run").output();
        let ran = ran.expect("run shibac");
        let shiba = answers(&String::from_utf8_lossy(&ran.stdout));
        assert_eq!(shiba.len(), forms.len(), "{ran:?}");
        let noted = noted(&out);
        let mut told = BTreeSet::new();
        for (at, line) in text.lines().enumerate() {
            if let (true, Some(form)) = (
                noted.contains(&(at + 1)) || holds_type(line),
                owners.get(at).copied().flatten(),
            ) {
                told.insert(form);
            }
        }
        let differ = |form: &&usize| shiba.get(*form) != rust.get(*form);
        let differing: Vec<usize> = forms.keys().filter(differ).copied().collect();
        let silent = differing.iter().filter(|form| !told.contains(form));
        let silent = silent.map(|form| {
            format!(
                "{}\n  rust  {:?}\n  shiba {:?}",
                forms[form],
                rust.get(form),
                shiba.get(form)
            )
        });
        return (silent.collect(), forms.len(), differing.len());
    }
    panic!("shiba still has errors");
}

/// Whether the import wrote `i32` after a number of `line`.
fn holds_type(line: &str) -> bool {
    line.match_indices("i32")
        .any(|(at, _)| line[..at].ends_with(|ch: char| ch.is_ascii_digit()))
}

#[test]
fn what_the_type_of_an_integer_changes_is_written_or_told() {
    let count = std::env::var("SHIBA_INTEGER_FORMS").ok();
    let count = count.map_or(60, |count| count.parse().expect("a number"));
    let mut random = Random(0x2545_F491_4F6C_DD1D);
    let known = [
        "println!(\"{v} {:x}\", -1);",
        "let name = \"a\"; println!(\"{name} {:x?}\", [-1, 2]);",
        "println!(\"{x:x}\", x = -1);",
        "println!(\"{:.*} {:x}\", 2, 1.5, -4);",
        "println!(\"{:.*} {v} {:x} {w:x}\", 2, 1.5, -4);",
        "let t: T = 5.into(); println!(\"{t:?}\");",
        "println!(\"{:?}\", [1, 2].map(|x| -> T { x.into() }));",
        "let b = Box::new(5) as Box<dyn Any>; println!(\"{}\", b.is::<i32>());",
        "let b = &7 as &dyn Any; println!(\"{}\", b.is::<i32>());",
        "println!(\"{} {} {} {}\", V == 5, V < 1, V + 5, 5 + V);",
        "let mut o = V; o += 1;",
        "let mut a = 1; a <<= 31; println!(\"{a}\");",
        "let l = [1]; let m = l.iter().copied().filter(|x| *x > 9).max().unwrap_or_default() - 1; println!(\"{m:#x}\");",
        "println!(\"{:x}\", match (-2, 3) { (x, 3) | (3, x) => x, _ => 0 });",
        "let a: Arc<_> = 5.into(); println!(\"{}\", std::mem::size_of_val(&*a));",
        "let a: Mutex<_> = 5.into(); println!(\"{}\", std::mem::size_of_val(&a));",
        "let a: Cell<_> = 5.into(); println!(\"{}\", std::mem::size_of_val(&a));",
        "let a: Option<_> = 5.into(); println!(\"{}\", std::mem::size_of_val(&a));",
        "let a: Box<_> = 5.into(); println!(\"{}\", std::mem::size_of_val(&*a));",
        "for (a, b) in (2147483646..).zip(\"abcd\".chars()) { println!(\"{a}{b}\"); }",
        "println!(\"{:?}\", (2147480000..).step_by(1000).take(9).last());",
        "for i in [0, 65536] { println!(\"{}\", -(i * 32768)); }",
        "let d = if t { -1 } else { 2 }; println!(\"{}\", -2147483648 % d);",
        "println!(\"{v:}>5}|{:}<4}|{:}^+5} {:x}\", 7, 8, -1);",
    ];
    let mut forms: Vec<String> = known.map(str::to_string).to_vec();
    forms.extend((0..count).map(|_| random.form()));
    let (mut silent, mut compared, mut differed) = (Vec::new(), 0, 0);
    for some in forms.chunks(400) {
        let some = some.iter().cloned().enumerate().collect();
        let (more, all, other) = compare(some);
        silent.extend(more);
        compared += all;
        differed += other;
    }
    println!("{compared} forms compared, {differed} differ");
    assert!(
        silent.is_empty(),
        "{}:\n{}",
        silent.len(),
        silent.join("\n")
    );
    assert!(compared * 2 > forms.len(), "only {compared} compared");
}
