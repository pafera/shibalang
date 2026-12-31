//! The installer for Windows: a script for NSIS, and the run of its compiler.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use shiba_pkg::bundle::{is_device, line_fault, InstallMode, WebView2};
use shiba_pkg::files;
use shiba_pkg::semver::Version;

use super::{arch, distinct, failed, name, tool, Done, Failed, Item, Named, Plan};

/// All that does not differ between programs. It becomes a part of each installer, so it is in
/// `runtime/`, which RUNTIME-EXCEPTION.md covers.
const BODY: &str = include_str!("../../../../runtime/nsis/installer.nsi");
const NOTICE: &str = include_str!("../../../../runtime/nsis/NOTICE");
const SCRIPT: &str = "installer.nsi";
const OUTPUT: &str = "bundle.exe";
const UNINSTALLER: &str = "uninstall.exe";
const VARIABLE: &str = "SHIBA_MAKENSIS";

/// The folder of the script, and its text.
pub struct Script {
    dir: PathBuf,
    text: String,
}

/// Writes nothing yet, so that a fault comes before the build.
pub fn script(plan: &Plan, named: &Named) -> Done<Script> {
    let bundle = plan.bundle;
    let table = &bundle.nsis;
    let uninstaller = Item {
        from: UNINSTALLER.into(),
        place: UNINSTALLER.into(),
        span: bundle.identifier.span,
    };
    let programs = || [&plan.main].into_iter().chain(&plan.helpers);
    let all = || programs().chain(&plan.resources);
    distinct([&uninstaller].into_iter().chain(all()))?;

    let mut head = String::from(
        "; Made by `shibac bundle`: a change here is lost.\nUnicode true\nManifestDPIAware true\n\
         ManifestDPIAwareness PerMonitorV2\nSetCompressor /SOLID lzma\n",
    );
    for file in [
        "MUI2.nsh",
        "LogicLib.nsh",
        "nsDialogs.nsh",
        "FileFunc.nsh",
        "WordFunc.nsh",
        "StrFunc.nsh",
        "x64.nsh",
        "Win\\COM.nsh",
        "Win\\Propkey.nsh",
        "Win\\RestartManager.nsh",
    ] {
        let _ = writeln!(head, "!include \"{file}\"");
    }
    // Before the defines, as in Tauri's: a hook file may set some of the pages' own.
    let root = shiba_pkg::physical(&plan.ctx.root).unwrap_or_else(|_| plan.ctx.root.clone());
    let _ = writeln!(head, "!define TAURIDIR \"{}\"", path(&root)?);
    if let Some(hooks) = &named.hooks {
        let _ = writeln!(head, "!include \"{}\"", path(hooks)?);
    }

    let mut define = |name: &str, value: &str| {
        let _ = writeln!(head, "!define {name} \"{value}\"");
    };
    let product = escaped(&bundle.product_name.text);
    define("PRODUCTNAME", &product);
    // `&` marks a key in the text of a window.
    define("PRODUCTNAME_AMP", &product.replace('&', "&&"));
    define("MANUFACTURER", &escaped(&bundle.publisher.text));
    let copyright = bundle.copyright.as_ref().map_or("", |text| &text.text);
    define("COPYRIGHT", &escaped(copyright));
    if let Some(homepage) = &bundle.homepage {
        define("HOMEPAGE", &escaped(&homepage.text));
    }
    define("BUNDLEID", &bundle.identifier.text);
    define("VERSION", &escaped(&plan.version));
    let version = &plan.ctx.root_package().manifest.package.version;
    define("VERSIONWITHBUILD", &numbers(version));
    define("ARCH", arch(plan.ctx)?);
    define("INSTALLMODE", table.install_mode.name());
    // The view of the registry is that of the program's processor, not of the installer's.
    let view = if arch(plan.ctx)? == "x86" { "32" } else { "64" };
    define("REGISTRYVIEW", view);
    match table.install_mode {
        InstallMode::CurrentUser => define("SHELLCONTEXT", "current"),
        InstallMode::PerMachine => define("SHELLCONTEXT", "all"),
        // The user chooses.
        InstallMode::Both => {}
    }
    let main = text_of(&plan.main.place, &plan.main)?;
    define(
        "MAINBINARYNAME",
        &escaped(main.strip_suffix(".exe").unwrap_or(&main)),
    );
    let built = &plan.ctx.out_dir;
    define("MAINBINARYSRCPATH", &path(&built.join(&plan.main.from))?);
    define("OUTFILE", OUTPUT);
    define(
        "UNINSTKEY",
        "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\${PRODUCTNAME}",
    );
    define("MANUKEY", "Software\\${MANUFACTURER}");
    define("MANUPRODUCTKEY", "${MANUKEY}\\${PRODUCTNAME}");
    let folder = table.start_menu_folder.as_ref();
    define(
        "STARTMENUFOLDER",
        &folder.map_or(String::new(), |folder| escaped(&folder.text)),
    );
    let is_older_allowed = if table.allow_downgrades {
        "true"
    } else {
        "false"
    };
    define("ALLOWDOWNGRADES", is_older_allowed);
    let size: u64 = all()
        .filter_map(|item| fs::metadata(built.join(&item.from)).ok())
        .map(|meta| meta.len())
        .sum();
    let kilobytes = size.div_ceil(1024).min(u64::from(u32::MAX / 2));
    define("ESTIMATEDSIZE", &kilobytes.to_string());
    let webview2 = match table.webview2 {
        WebView2::Download => "download",
        WebView2::Embed => "embed",
        WebView2::Skip => "skip",
    };
    define("INSTALLWEBVIEW2MODE", webview2);
    if let Some(file) = &named.webview2 {
        define("WEBVIEW2INSTALLERPATH", &path(file)?);
    }
    if let Some(oldest) = &table.minimum_webview2_version {
        define("MINIMUMWEBVIEW2VERSION", &oldest.text);
    }
    if let Some(icon) = &named.installer_icon {
        define("INSTALLERICON", &path(icon)?);
    }

    head.push_str("\n!macro EACH_LANGUAGE do\n");
    let english = ["English".to_string()];
    let languages = match &*table.languages {
        [] => &english[..],
        languages => languages,
    };
    for language in languages {
        let _ = writeln!(head, "  !insertmacro ${{do}} \"{language}\"");
    }
    head.push_str("!macroend\n\n!macro CLOSE_PROGRAMS\n");
    for item in programs() {
        let place = place(item)?;
        let shown = if item.place == plan.main.place {
            "${PRODUCTNAME}"
        } else {
            &place
        };
        let _ = writeln!(
            head,
            "  !insertmacro CheckIfAppIsRunning \"$INSTDIR\\{place}\" \"{shown}\""
        );
    }
    head.push_str("!macroend\n\n!macro INSTALL_FILES\n  SetOutPath $INSTDIR\n");
    let mut folders = BTreeSet::new();
    for item in all() {
        for above in item.place.ancestors().skip(1) {
            if !above.as_os_str().is_empty() {
                folders.insert(above.to_path_buf());
            }
        }
    }
    let folders = folders.iter().map(|folder| {
        let text = folder.to_str().unwrap_or_default().replace('/', "\\");
        escaped(&text)
    });
    // A folder is before what is in it.
    let folders: Vec<String> = folders.collect();
    for folder in &folders {
        let _ = writeln!(head, "  CreateDirectory \"$INSTDIR\\{folder}\"");
    }
    let mut removal = String::new();
    for item in all() {
        let place = place(item)?;
        let from = path(&built.join(&item.from))?;
        let _ = writeln!(head, "  File \"/oname={place}\" \"{from}\"");
        let _ = writeln!(removal, "  Delete \"$INSTDIR\\{place}\"");
    }
    for folder in folders.iter().rev() {
        let _ = writeln!(removal, "  RMDir \"$INSTDIR\\{folder}\"");
    }
    let _ = write!(
        head,
        "!macroend\n\n!macro DELETE_FILES\n{removal}!macroend\n\n"
    );
    Ok(Script {
        dir: plan.out.join("nsis").join(arch(plan.ctx)?),
        text: format!("{head}{BODY}\n{}", commented(NOTICE)),
    })
}

fn commented(text: &str) -> String {
    text.lines()
        .map(|line| format!("; {line}").trim_end().to_string() + "\n")
        .collect()
}

impl Script {
    /// Writes it to read, alone in its folder: `makensis` looks there first for what a script
    /// includes.
    pub fn write(&self, plan: &Plan) -> Done<PathBuf> {
        let last = self.dir.parent().unwrap_or(&self.dir);
        super::folder(plan.ctx, last)?;
        let stage = super::stage(&plan.out)?;
        let new = stage.path().join("new");
        fs::create_dir(&new).map_err(|why| failed("cannot make", &new, &why))?;
        self.write_in(&new)?;
        super::place(&new, &self.dir)?;
        Ok(self.dir.join(SCRIPT))
    }

    fn write_in(&self, dir: &Path) -> Done<PathBuf> {
        let file = dir.join(SCRIPT);
        // NSIS knows UTF-8 by its mark.
        fs::write(&file, format!("\u{feff}{}", self.text))
            .map_err(|why| failed("cannot write", &file, &why))?;
        Ok(file)
    }
}

/// What a user has to know of the file of hooks before it is compiled.
pub fn warning(hooks: &str) -> String {
    format!(
        "`{hooks}` is code of the project: it can run commands while `makensis` reads it, and the \
         installer runs it on the computers of its users"
    )
}

/// `$` and the quotes as NSIS wants them. The manifest has no text that this is not enough for.
fn escaped(text: &str) -> String {
    text.replace('$', "$$")
        .replace('"', "$\\\"")
        .replace('`', "$\\`")
}

fn text_of(place: &Path, item: &Item) -> Done<String> {
    let text = place.to_str().ok_or_else(|| {
        let why = format!("`{}` is no name on Windows", place.display());
        Failed::At(item.span, why)
    })?;
    Ok(text.to_string())
}

/// Where `item` goes in the folder of the program. Names that Windows has not would end up
/// elsewhere.
fn place(item: &Item) -> Done<String> {
    let text = text_of(&item.place, item)?.replace('/', "\\");
    let is_name = |name: &str| {
        !name.contains(['<', '>', ':', '"', '|', '?', '*', '/'])
            && !name.ends_with(['.', ' '])
            && !is_device(name)
            && line_fault(name).is_none()
    };
    if text.chars().count() > 200 || !text.split('\\').all(is_name) {
        let why = format!("`{text}` cannot be the name of a file that an installer has");
        return Err(Failed::At(item.span, why));
    }
    Ok(escaped(&text))
}

/// A file on this computer, which the compiler reads without the escapes of a string.
fn path(path: &Path) -> Done<String> {
    let text = path.to_str().filter(|text| {
        // The compiler reads `*` and `?` as patterns.
        line_fault(text).is_none() && !text.contains(['*', '?', '"'])
    });
    text.map(str::to_string).ok_or_else(|| {
        let why = format!(
            "NSIS cannot read `{}`: rename it or its folder",
            super::shown(&path.display().to_string())
        );
        Failed::Usage(why)
    })
}

/// Four numbers below 65536, which is all that a Windows file has.
fn numbers(version: &Version) -> String {
    let all = [version.major, version.minor, version.patch, 0];
    all.map(|part| part.min(65535).to_string()).join(".")
}

/// The compiler of NSIS: that of the user, else on `PATH`, else where installers put it.
pub fn compiler(asked: Option<&Path>) -> Done<PathBuf> {
    let variable = std::env::var_os(VARIABLE).filter(|value| !value.is_empty());
    let named = match (asked, variable) {
        (Some(asked), _) => Some((asked.to_path_buf(), "`--makensis`")),
        (None, Some(value)) => Some((PathBuf::from(value), VARIABLE)),
        (None, None) => None,
    };
    if let Some((path, by)) = named {
        if path.is_file() {
            return Ok(std::path::absolute(&path).unwrap_or(path));
        }
        let why = format!("{by} names `{}`, which is no file", path.display());
        return Err(Failed::Usage(why));
    }
    let program = if cfg!(windows) {
        "makensis.exe"
    } else {
        "makensis"
    };
    let mut folders: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|all| std::env::split_paths(&all).collect())
        .unwrap_or_default();
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    // Tauri keeps one for itself, by its version in the later releases.
    let caches = [
        var("LOCALAPPDATA").filter(|_| cfg!(windows)),
        var("HOME")
            .filter(|_| cfg!(target_os = "macos"))
            .map(|home| home.join("Library/Caches")),
        var("XDG_CACHE_HOME").filter(|_| cfg!(target_os = "linux")),
        var("HOME")
            .filter(|_| cfg!(target_os = "linux"))
            .map(|home| home.join(".cache")),
    ];
    for cache in caches.into_iter().flatten() {
        let entries = fs::read_dir(cache.join("tauri"))
            .into_iter()
            .flatten()
            .flatten();
        let mut found: Vec<PathBuf> = entries
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("NSIS"))
            .map(|entry| entry.path())
            .collect();
        found.sort();
        folders.extend(found.into_iter().rev());
    }
    if cfg!(windows) {
        for name in ["ProgramFiles(x86)", "ProgramFiles"] {
            folders.extend(var(name).map(|dir| dir.join("NSIS")));
        }
    } else {
        let usual = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"];
        folders.extend(usual.map(PathBuf::from));
    }
    // A relative folder of `PATH` may be one of the project.
    let mut all = folders.iter().filter(|folder| folder.is_absolute());
    let found = all.find_map(|folder| {
        let path = folder.join(program);
        path.is_file().then_some(path)
    });
    found.ok_or_else(|| {
        let how = if cfg!(windows) {
            "`winget install NSIS.NSIS`"
        } else if cfg!(target_os = "macos") {
            "`brew install makensis`"
        } else {
            "the package `nsis` of your system"
        };
        Failed::Usage(format!(
            "`nsis` needs `makensis`, the compiler of NSIS 3.11 or later, which is not on this \
             computer. Install it with {how} or from https://nsis.sourceforge.io, or name it with \
             `--makensis <file>` or the variable {VARIABLE}"
        ))
    })
}

/// The version in what `makensis` says: `v3.13-1` is 3.13, `v3.0rc2` is 3.0. A build of the
/// developers has a date and no version.
fn numbered(said: &str) -> Option<(u32, u32)> {
    let said = said.trim();
    let (major, rest) = said.strip_prefix('v').unwrap_or(said).split_once('.')?;
    let end = rest.find(|c: char| !c.is_ascii_digit());
    let minor = &rest[..end.unwrap_or(rest.len())];
    let is_number = major.bytes().all(|c| c.is_ascii_digit());
    Some((
        major.parse().ok().filter(|_| is_number)?,
        minor.parse().ok()?,
    ))
}

/// Runs `compiler` in `stage` and refuses one that is too old or does not tell its version.
fn is_new(compiler: &Path, stage: &Path) -> Result<(), String> {
    let mut command = Command::new(compiler);
    let said = tool(command.arg("-VERSION").current_dir(stage))?;
    let said = String::from_utf8_lossy(&said);
    if numbered(&said).is_some_and(|version| version >= (3, 11)) {
        return Ok(());
    }
    let line = said.trim().lines().next().unwrap_or_default();
    let line: String = line.chars().take(80).collect();
    Err(format!(
        "`{}` says that its version is `{}`: NSIS 3.11 or later is needed, as installers of older \
         ones can be used to get the rights of an administrator",
        compiler.display(),
        super::shown(&line)
    ))
}

/// Whether `compiler` can be used, in a folder where nothing is.
pub fn check(compiler: &Path) -> Done<()> {
    let empty = tempfile::tempdir()
        .map_err(|why| failed("cannot make a folder in", &std::env::temp_dir(), &why))?;
    is_new(compiler, empty.path()).map_err(Failed::Usage)
}

pub fn installer(plan: &Plan, named: &Named, compiler: &Path) -> Done<PathBuf> {
    let script = script(plan, named)?;
    let file = script.write(plan)?;
    let last = plan.out.join("nsis");
    super::folder(plan.ctx, &last)?;
    let last = last.join(format!("{}-setup.exe", name(plan)?));
    let hooks = plan.bundle.nsis.installer_hooks.as_ref();
    if let Some(hooks) = hooks {
        eprintln!("shibac: {}", warning(&hooks.text));
    }
    let stage = super::stage(&plan.out)?;
    script.write_in(stage.path())?;
    compile(stage.path(), compiler).map_err(|why| {
        let Some(hooks) = hooks else {
            return Failed::Work(format!("{why}\nthe script is `{}`", file.display()));
        };
        let text = named.hooks.as_ref().and_then(|path| files::read(path).ok());
        let is_tauri =
            text.is_some_and(|text| String::from_utf8_lossy(&text).contains("nsis_tauri_utils::"));
        let hint = if is_tauri {
            "\nthe hooks use Tauri's plugin `nsis_tauri_utils`, which NSIS does not have: put its \
             DLL into the folder `Plugins/x86-unicode` of NSIS"
        } else {
            ""
        };
        let why = format!("{why}\nthe script is `{}`{hint}", file.display());
        Failed::At(hooks.span, why)
    })?;
    super::place(&stage.path().join(OUTPUT), &last)?;
    Ok(last)
}

/// Runs `compiler` in `stage`, which has only the script: it looks there first for what that
/// includes, and one of such files can run commands. No `nsisconf.nsh` is read either.
fn compile(stage: &Path, compiler: &Path) -> Result<(), String> {
    let mut command = Command::new(compiler);
    command
        .args(["-V2", "-NOCONFIG", "-INPUTCHARSET", "UTF8", SCRIPT])
        .env_remove("NSISCONFDIR")
        .current_dir(stage);
    tool(&mut command).map(drop)
}

/// What a user has to know of the installer.
pub fn notes(plan: &Plan, notes: &mut Vec<String>) {
    let table = &plan.bundle.nsis;
    if table.install_mode != InstallMode::CurrentUser {
        notes.push("the installer asks for the rights of an administrator".to_string());
    }
    notes.push("the installer is not signed, so Windows warns before it runs".to_string());
}

#[cfg(test)]
mod tests {
    use super::{compile, escaped, is_new, numbered, numbers, Script, SCRIPT};
    use shiba_pkg::semver::Version;
    use std::fs;

    /// Files that `makensis` would include, in all places that a project can fill.
    #[test]
    fn only_the_files_of_nsis_are_included() {
        let Ok(makensis) = super::compiler(None) else {
            eprintln!("skipped: this computer has no `makensis`");
            return;
        };
        let out = tempfile::tempdir().expect("tempdir");
        let dir = out.path().join("nsis/x64");
        fs::create_dir_all(&dir).expect("mkdir");
        let mark = out.path().join("made");
        let command = if cfg!(windows) { "echo x >" } else { "touch" };
        let bad = format!("!system '{command} \"{}\"'\n", mark.display());
        for place in [
            "nsis/x64/MUI2.nsh",
            "nsis/x64/nsisconf.nsh",
            "nsis/MUI2.nsh",
            "MUI2.nsh",
        ] {
            fs::write(out.path().join(place), &bad).expect("write");
        }
        let script = Script {
            dir: dir.clone(),
            text: "!include MUI2.nsh\nOutFile bundle.exe\nSection\nSectionEnd\n".to_string(),
        };
        let stage = super::super::stage(out.path()).unwrap_or_else(|_| panic!("a stage"));
        assert_eq!(fs::read_dir(stage.path()).expect("read").count(), 0);
        script
            .write_in(stage.path())
            .unwrap_or_else(|_| panic!("{SCRIPT}"));
        compile(stage.path(), &makensis).expect("compiles");
        assert!(stage.path().join("bundle.exe").is_file());
        assert!(!mark.exists(), "a file of the project was included");
        // The same beside the script does run.
        script.write_in(&dir).unwrap_or_else(|_| panic!("{SCRIPT}"));
        let _ = compile(&dir, &makensis);
        assert!(mark.exists());
    }

    #[test]
    fn a_version_has_four_numbers() {
        for (text, wanted) in [
            ("1.2.3", "1.2.3.0"),
            ("1.2.3-beta.4", "1.2.3.0"),
            ("1.2.3+77", "1.2.3.0"),
            ("2026.70000.1", "2026.65535.1.0"),
        ] {
            let version = Version::parse(text).expect("a version");
            assert_eq!(numbers(&version), wanted);
        }
    }

    #[test]
    fn a_compiler_tells_its_version() {
        for (said, version) in [
            ("v3.13", Some((3, 13))),
            ("v3.11\n", Some((3, 11))),
            ("v3.11-1", Some((3, 11))),
            ("v3.10", Some((3, 10))),
            ("v3.0rc2", Some((3, 0))),
            ("v4.0", Some((4, 0))),
            ("", None),
            ("v", None),
            ("v3", None),
            ("v3.", None),
            ("v+4.12", None),
            ("4 of my own", None),
            ("error 4.12", None),
            ("15-Mar-2024.cvs", None),
            ("99999999999.1", None),
        ] {
            assert_eq!(numbered(said), version, "{said}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_compiler_without_a_new_version_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("makensis");
        let long = "x".repeat(200);
        let cut = format!("`{}`:", "x".repeat(80));
        for (says, code, why) in [
            ("v3.13", 0, None),
            ("v3.11", 0, None),
            ("v3.11-1", 0, None),
            ("v4.0", 0, None),
            ("v3.10", 0, Some("`v3.10`: NSIS 3.11 or later is needed")),
            (
                "v3.0rc2",
                0,
                Some("`v3.0rc2`: NSIS 3.11 or later is needed"),
            ),
            ("", 0, Some("``: NSIS 3.11 or later is needed")),
            (
                "my\u{1b}[2J own\nv3.13",
                0,
                Some("`my\\u{1b}[2J own`: NSIS 3.11"),
            ),
            (&long, 0, Some(&cut)),
            ("15-Mar-2024.cvs", 0, Some("`15-Mar-2024.cvs`: NSIS 3.11")),
            ("v3.13", 1, Some("failed (exit status: 1)")),
        ] {
            let text = format!("#!/bin/sh\ncat <<'END'\n{says}\nEND\nexit {code}\n");
            fs::write(&file, text).expect("write");
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).expect("mode");
            let found = is_new(&file, dir.path());
            match why {
                None => assert_eq!(found, Ok(()), "{says}"),
                Some(why) => assert!(found.clone().is_err_and(|e| e.contains(why)), "{found:?}"),
            }
        }
    }

    #[test]
    fn quotes_and_dollars_stay_text() {
        assert_eq!(escaped("a\"$b`'"), "a$\\\"$$b$\\`'");
    }
}
