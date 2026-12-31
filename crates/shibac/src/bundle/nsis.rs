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

/// All that does not differ between programs. It is our own, not Tauri's template.
const BODY: &str = include_str!("nsis.nsi");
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
    let main = text_of(&plan.main.place, &plan.main)?;
    define(
        "MAINBINARYNAME",
        &escaped(main.strip_suffix(".exe").unwrap_or(&main)),
    );
    let built = &plan.ctx.out_dir;
    define("MAINBINARYSRCPATH", &path(&built.join(&plan.main.from))?);
    define("OUTFILE", "bundle.exe");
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
        text: head + BODY,
    })
}

impl Script {
    pub fn write(&self) -> Done<PathBuf> {
        fs::create_dir_all(&self.dir).map_err(|why| failed("cannot make", &self.dir, &why))?;
        let file = self.dir.join("installer.nsi");
        // NSIS knows UTF-8 by its mark.
        fs::write(&file, format!("\u{feff}{}", self.text))
            .map_err(|why| failed("cannot write", &file, &why))?;
        Ok(file)
    }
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
            "`nsis` needs `makensis`, the compiler of NSIS 3.08 or later, which is not on this \
             computer. Install it with {how} or from https://nsis.sourceforge.io, or name it with \
             `--makensis <file>` or the variable {VARIABLE}"
        ))
    })
}

/// Whether `said`, as `v3.13` or `v3.10-1`, is a version that has what the script uses.
fn is_new(said: &str) -> bool {
    let mut parts = said.trim().trim_start_matches('v').split(['.', '-']);
    let mut next = || parts.next().and_then(|part| part.parse::<u32>().ok());
    let (Some(major), Some(minor)) = (next(), next()) else {
        // One that somebody built may have another name.
        return true;
    };
    (major, minor) >= (3, 8)
}

pub fn installer(plan: &Plan, named: &Named, compiler: &Path) -> Done<PathBuf> {
    let said = tool(Command::new(compiler).arg("-VERSION")).map_err(Failed::Usage)?;
    let said = String::from_utf8_lossy(&said).trim().to_string();
    if !is_new(&said) {
        let why = format!(
            "`{}` is NSIS {said}: 3.08 or later is needed",
            compiler.display()
        );
        return Err(Failed::Usage(why));
    }
    let script = script(plan, named)?;
    let file = script.write()?;
    let made = script.dir.join("bundle.exe");
    super::clear(&made)?;
    let mut command = Command::new(compiler);
    command
        .args(["-V2", "-INPUTCHARSET", "UTF8", "installer.nsi"])
        .current_dir(&script.dir);
    tool(&mut command).map_err(|why| {
        let Some(hooks) = plan.bundle.nsis.installer_hooks.as_ref() else {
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
    let place = plan
        .out
        .join("nsis")
        .join(format!("{}-setup.exe", name(plan)?));
    super::clear(&place)?;
    fs::rename(&made, &place).map_err(|why| failed("cannot make", &place, &why))?;
    Ok(place)
}

/// What a user has to know of the installer.
pub fn notes(plan: &Plan, notes: &mut Vec<String>) {
    let table = &plan.bundle.nsis;
    if let Some(hooks) = &table.installer_hooks {
        notes.push(format!(
            "`{}` is code of the project that the installer runs",
            hooks.text
        ));
    }
    if table.install_mode != InstallMode::CurrentUser {
        notes.push("the installer asks for the rights of an administrator".to_string());
    }
    notes.push("the installer is not signed, so Windows warns before it runs".to_string());
}

#[cfg(test)]
mod tests {
    use super::{escaped, is_new, numbers};
    use shiba_pkg::semver::Version;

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
    fn old_compilers_are_known() {
        for (said, is_it) in [
            ("v3.13", true),
            ("v3.08\n", true),
            ("v3.10-1", true),
            ("v3.05", false),
            ("v2.51", false),
            ("4 of my own", true),
        ] {
            assert_eq!(is_new(said), is_it, "{said}");
        }
    }

    #[test]
    fn quotes_and_dollars_stay_text() {
        assert_eq!(escaped("a\"$b`'"), "a$\\\"$$b$\\`'");
    }
}
