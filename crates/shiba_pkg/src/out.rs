//! The names that a build itself uses in its output folder, where the programs are too.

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
    BUILD = "build";
    C = ".c";
    CHECK_TEST = "check-test";
    CIMPORT = "cimport";
    CPP = "cpp";
    FFI = "ffi";
    INCREMENTAL = "incremental";
    PYTHON = "python";
    TESTS = "tests";
}

pub const LOCK_STAMPS: &str = "lock-stamps.json";
pub const STD: &str = "__std.shiba";

/// What a program is called on some system.
const PROGRAM: [&str; 3] = ["", ".exe", ".wasm"];
/// What a build may put beside it, after its name.
const PARTS: [&str; 9] = [
    ".o", ".panic.o", ".pdb", ".def", ".h", ".py", ".lib", ".dll", "-sys",
];
const LIBRARY: [&str; 3] = [".a", ".so", ".dylib"];

/// Every name that a build with `programs` may use there, but for the numbered objects.
pub fn names<'a>(programs: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut all: Vec<String> = (FOLDERS.iter().chain([&LOCK_STAMPS, &STD]))
        .map(ToString::to_string)
        .collect();
    for program in programs {
        let ends = PROGRAM.iter().chain(&PARTS);
        all.extend(ends.map(|end| format!("{program}{end}")));
        all.extend(LIBRARY.iter().map(|end| format!("lib{program}{end}")));
    }
    all
}

/// Why nothing else can be at `place`, a path from the output folder with `/`, in any case.
pub fn fault<'a>(place: &str, programs: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let first = place.split('/').next().unwrap_or_default().to_lowercase();
    let programs: Vec<String> = programs.into_iter().map(str::to_lowercase).collect();
    for program in &programs {
        if PROGRAM.iter().any(|end| first == format!("{program}{end}")) {
            return Some(format!("`{place}` would overwrite the program `{program}`"));
        }
    }
    // `app.1.o`, one object for each thread.
    let is_object = |program: &String| {
        let number = (first.strip_prefix(program.as_str()))
            .and_then(|rest| rest.strip_prefix('.')?.strip_suffix(".o"));
        number.is_some_and(|number| number.bytes().all(|one| one.is_ascii_digit()))
    };
    let is_used = names(programs.iter().map(String::as_str)).contains(&first)
        || programs.iter().any(is_object);
    is_used.then(|| format!("`{place}` is a name that the build itself uses beside the program"))
}

#[cfg(test)]
mod tests {
    use super::{fault, FOLDERS};

    #[test]
    fn nothing_goes_into_a_folder_of_the_build() {
        for folder in FOLDERS {
            assert!(fault(folder, ["app"]).is_some(), "{folder}");
            let below = format!("{}/x/y", folder.to_uppercase());
            assert!(fault(&below, ["app"]).is_some(), "{below}");
        }
        for place in [
            "App", "app/x", "app.exe", "two.WASM", "app.o", "app.12.o", "libapp.a",
        ] {
            assert!(fault(place, ["app", "two"]).is_some(), "{place}");
        }
        for place in ["apps", "app.txt", "data/app", "builds/x", "app.a.o", "c"] {
            assert!(fault(place, ["app", "two"]).is_none(), "{place}");
        }
    }
}
