//! The names that a build itself uses in its output folder, where the programs are too.
//! What it alone uses begins with a dot, so that a program can have a `tests` or `python`.

use std::collections::BTreeSet;

/// Makes a constant of each folder, and the list of all, so that none is missing from it.
macro_rules! folders {
    ($($name:ident = $text:literal;)*) => {
        $(pub const $name: &str = $text;)*
        /// Every folder that a build makes there.
        pub const FOLDERS: &[&str] = &[$($name),*];
    };
}

folders! {
    BIN = "bin";
    BUILD = ".build";
    C = ".c";
    CHECK_TEST = ".check-test";
    CIMPORT = ".cimport";
    CPP = ".cpp";
    FFI = ".ffi";
    INCREMENTAL = ".incremental";
    PYTHON = ".python";
    TESTS = ".tests";
}

pub const LOCK_STAMPS: &str = "lock-stamps.json";
pub const STD: &str = "__std.shiba";
/// The files of a build, but for those with the name of a program.
const FILES: [&str; 4] = [
    LOCK_STAMPS,
    STD,
    // `shiba_diag::progress`
    "progress-build.tsv",
    "progress-check.tsv",
];

/// What a program is called on some system.
const PROGRAM: [&str; 3] = ["", ".exe", ".wasm"];
/// What a build may put beside it, after its name.
const PARTS: [&str; 9] = [
    ".o", ".panic.o", ".pdb", ".def", ".h", ".py", ".lib", ".dll", "-sys",
];
const LIBRARY: [&str; 3] = [".a", ".so", ".dylib"];

/// What the builds of some programs have in the output folder.
pub struct Own {
    /// In small letters.
    programs: Vec<String>,
    /// The files with their names, there and in [`BIN`], but for the numbered objects.
    files: BTreeSet<String>,
}

impl Own {
    pub fn new<'a>(programs: impl IntoIterator<Item = &'a str>) -> Own {
        let programs: Vec<String> = programs.into_iter().map(str::to_lowercase).collect();
        let mut files = BTreeSet::new();
        for program in &programs {
            let ends = PROGRAM.iter().chain(&PARTS);
            files.extend(ends.map(|end| format!("{program}{end}")));
            files.extend(LIBRARY.iter().map(|end| format!("lib{program}{end}")));
        }
        Own { programs, files }
    }

    /// Every path that a build may use, but for [`BIN`] itself, which others may use too.
    pub fn paths(&self) -> impl Iterator<Item = String> + '_ {
        let folders = FOLDERS.iter().filter(|name| **name != BIN);
        let fixed = folders.chain(&FILES).map(ToString::to_string);
        let below = self.files.iter().map(|name| format!("{BIN}/{name}"));
        fixed.chain(self.files.iter().cloned()).chain(below)
    }

    /// Why nothing else can be at `place`, a path from the output folder with `/`, in any case.
    #[must_use]
    pub fn fault(&self, place: &str) -> Option<String> {
        let (first, rest) = place.split_once('/').unwrap_or((place, ""));
        let first = first.to_lowercase();
        if first == BIN && !rest.is_empty() {
            let name = rest.split('/').next().unwrap_or_default();
            return self.program(place, &name.to_lowercase(), "bin/");
        }
        if FOLDERS.contains(&&*first) {
            return Some(used(place, &first, "folder"));
        }
        if FILES.contains(&&*first) {
            return Some(used(place, &first, "file"));
        }
        self.program(place, &first, "")
    }

    /// The same for `name`, which is in the folder `dir`.
    fn program(&self, place: &str, name: &str, dir: &str) -> Option<String> {
        for program in &self.programs {
            let end = name.strip_prefix(program.as_str());
            if end.is_some_and(|end| PROGRAM.contains(&end)) {
                let why = format!("`{place}` would overwrite the program `{program}`");
                return Some(format!("{why}; {}", other(place)));
            }
            // `app.1.o`, one object for each thread.
            let number = end.and_then(|end| end.strip_prefix('.')?.strip_suffix(".o"));
            if number.is_some_and(|number| number.bytes().all(|one| one.is_ascii_digit())) {
                return Some(used(place, &format!("{dir}{name}"), "file"));
            }
        }
        (self.files.contains(name)).then(|| used(place, &format!("{dir}{name}"), "file"))
    }
}

fn used(place: &str, own: &str, kind: &str) -> String {
    let other = other(place);
    format!(
        "`{place}` is in the way of `{own}`, a {kind} that builds make beside the program; {other}"
    )
}

/// What to do about `place`.
#[must_use]
pub fn other(place: &str) -> String {
    let name = place.rsplit('/').next().unwrap_or_default();
    format!("choose another place, such as `files/{name}`")
}

#[cfg(test)]
mod tests {
    use super::{Own, BIN, FOLDERS};

    #[test]
    fn nothing_goes_into_a_folder_of_the_build() {
        let own = Own::new(["app", "two"]);
        for folder in FOLDERS {
            let why = own.fault(folder).expect(folder);
            assert!(why.contains(&format!("`{folder}`, a folder")), "{why}");
            let below = format!("{}/x/y", folder.to_uppercase());
            let is_free = own.fault(&below).is_none();
            assert_eq!(is_free, *folder == BIN, "{below}");
            // The others are where nobody else has files.
            assert!(folder.starts_with('.') || *folder == BIN);
        }
        for place in [
            "App",
            "app/x",
            "app.exe",
            "two.WASM",
            "app.o",
            "app.12.o",
            "libapp.a",
            "bin/app",
            "BIN/two/x",
            "bin/two.pdb",
            "bin/app.3.o",
        ] {
            let why = own.fault(place).expect(place);
            assert!(why.contains("another place, such as `files/"), "{why}");
        }
        for place in [
            "apps",
            "app.txt",
            "data/app",
            "builds/x",
            "app.a.o",
            "c",
            "bin/tool",
            "bin/x/app",
            "tests/x",
            "python/x",
            "build",
            "cpp/x",
            "ffi",
            "incremental/x",
        ] {
            assert_eq!(own.fault(place), None, "{place}");
        }
    }
}
