//! `<Product>.app` and the disk image with it.

use std::fmt::Write;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use shiba_pkg::bundle::Bundle;

use super::{distinct, failed, name, tool, Done, Failed, Item, Named, Plan};

/// The first macOS for Apple's own processors.
const OLDEST: &str = "11.0";
const VARIABLE: &str = "MACOSX_DEPLOYMENT_TARGET";

/// The oldest macOS that the programs are built for, which is that of this computer otherwise.
pub fn prepare(bundle: &Bundle) {
    let is_set = std::env::var_os(VARIABLE).is_some_and(|value| !value.is_empty());
    match &bundle.macos.minimum_system_version {
        Some(asked) => std::env::set_var(VARIABLE, &asked.text),
        None if !is_set => std::env::set_var(VARIABLE, OLDEST),
        None => {}
    }
}

pub fn app(plan: &Plan, named: &Named, no_sign: bool, notes: &mut Vec<String>) -> Done<PathBuf> {
    let icon = named
        .icon
        .as_ref()
        .and_then(|icon| Some((icon, icon.file_name()?)));
    let icon = icon.map(|(from, name)| Item {
        from: from.clone(),
        place: name.into(),
        span: plan
            .bundle
            .icon
            .as_ref()
            .map_or(plan.main.span, |icon| icon.span),
    });
    distinct(plan.resources.iter().chain(&icon))?;
    let folder = plan.out.join("macos");
    let app = folder.join(format!("{}.app", plan.bundle.product_name.text));
    fs::create_dir_all(&folder).map_err(|why| failed("cannot make", &folder, &why))?;
    clear(&app)?;
    let contents = app.join("Contents");
    let (programs, resources) = (contents.join("MacOS"), contents.join("Resources"));
    for dir in [&programs, &resources] {
        fs::create_dir_all(dir).map_err(|why| failed("cannot make", dir, &why))?;
    }
    let built = &plan.ctx.out_dir;
    let mut inner = Vec::new();
    for item in plan.helpers.iter().chain([&plan.main]) {
        let to = programs.join(&item.place);
        copy(&built.join(&item.from), &to, true)?;
        inner.push(to);
    }
    // `join` keeps the path of the icon, which is whole.
    for item in plan.resources.iter().chain(&icon) {
        copy(&built.join(&item.from), &resources.join(&item.place), false)?;
    }
    let oldest = oldest(plan, &inner, notes);
    let icon = icon.map(|icon| icon.place.display().to_string());
    let info = info(plan, named, icon.as_deref(), &oldest)?;
    let place = contents.join("Info.plist");
    fs::write(&place, info).map_err(|why| failed("cannot write", &place, &why))?;
    if no_sign {
        return Ok(app);
    }
    // From the inside out: the signature of the whole has those of its parts.
    let macos = &plan.bundle.macos;
    let identity = macos
        .signing_identity
        .as_ref()
        .map_or("-", |identity| &identity.text);
    for path in inner.iter().chain([&app]) {
        let mut command = Command::new("/usr/bin/codesign");
        command.args(["--force", "--sign", identity]);
        if macos.hardened_runtime {
            command.args(["--options", "runtime"]);
        }
        if let Some(entitlements) = &named.entitlements {
            command.arg("--entitlements").arg(entitlements);
        }
        sign(plan, command.arg(path))?;
    }
    let mut verify = Command::new("/usr/bin/codesign");
    verify.args(["--verify", "--deep", "--strict"]).arg(&app);
    tool(&mut verify).map_err(Failed::Work)?;
    notes.push(if identity == "-" {
        "the application has an ad hoc signature: on other computers macOS asks before it runs"
            .to_string()
    } else {
        "the application is signed but not notarized, which `shibac` does not do".to_string()
    });
    Ok(app)
}

fn sign(plan: &Plan, command: &mut Command) -> Done<()> {
    let macos = &plan.bundle.macos;
    let value = macos
        .signing_identity
        .as_ref()
        .or(macos.entitlements.as_ref());
    tool(command).map(drop).map_err(|why| match value {
        Some(value) => Failed::At(value.span, format!("the application is not signed: {why}")),
        None => Failed::Work(why),
    })
}

/// Removes what an earlier run made; a link itself, not what it leads to.
fn clear(path: &Path) -> Done<()> {
    let done = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(_) => Ok(()),
    };
    done.map_err(|why| failed("cannot remove", path, &why))
}

/// The bytes only: `codesign` refuses some of the attributes that `fs::copy` takes along.
fn copy(from: &Path, to: &Path, is_program: bool) -> Done<()> {
    let write = || -> io::Result<()> {
        if let Some(dir) = to.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut old = File::open(from)?;
        let mut new = File::create_new(to)?;
        io::copy(&mut old, &mut new)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = old.metadata()?.permissions().mode() & 0o755 | 0o644;
            let mode = if is_program { 0o755 } else { mode };
            new.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        let _ = is_program;
        Ok(())
    };
    write().map_err(|why| {
        Failed::Work(format!(
            "cannot copy `{}` to `{}`: {why}",
            from.display(),
            to.display()
        ))
    })
}

/// The oldest macOS that all `programs` run on.
fn oldest(plan: &Plan, programs: &[PathBuf], notes: &mut Vec<String>) -> String {
    let asked = plan.bundle.macos.minimum_system_version.as_ref();
    let asked = asked.map_or_else(
        || std::env::var(VARIABLE).unwrap_or_else(|_| OLDEST.to_string()),
        |asked| asked.text.clone(),
    );
    let mut oldest = parts(&asked);
    let mut text = asked;
    for path in programs {
        let Some(needs) = fs::read(path).ok().and_then(|bytes| built_for(&bytes)) else {
            continue;
        };
        if needs > oldest {
            oldest = needs;
            text = format!("{}.{}", needs.0, needs.1);
            if needs.2 > 0 {
                let _ = write!(text, ".{}", needs.2);
            }
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            notes.push(format!(
                "`{name}` needs macOS {text}, so the application does"
            ));
        }
    }
    text
}

fn parts(version: &str) -> (u32, u32, u32) {
    let mut parts = version.split('.').map(|part| part.parse().unwrap_or(0));
    let mut next = || parts.next().unwrap_or(0);
    (next(), next(), next())
}

/// The macOS that a Mach-O program of one 64-bit processor names in its load commands.
fn built_for(bytes: &[u8]) -> Option<(u32, u32, u32)> {
    let word = |at: usize| {
        let four = bytes.get(at..at.checked_add(4)?)?;
        Some(u32::from_le_bytes(four.try_into().ok()?))
    };
    if word(0)? != 0xfeed_facf {
        return None;
    }
    let mut at = 32usize;
    for _ in 0..word(16)?.min(10_000) {
        let version = match word(at)? {
            // LC_BUILD_VERSION, LC_VERSION_MIN_MACOSX
            0x32 => Some(word(at + 12)?),
            0x24 => Some(word(at + 8)?),
            _ => None,
        };
        if let Some(version) = version {
            return Some((version >> 16, version >> 8 & 0xff, version & 0xff));
        }
        at = at.checked_add(word(at + 4)?.max(8) as usize)?;
    }
    None
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The keys that Tauri writes, and over them those of the project's own file.
fn info(plan: &Plan, named: &Named, icon: Option<&str>, oldest: &str) -> Done<String> {
    let bundle = plan.bundle;
    let mut keys: Vec<(String, String)> = Vec::new();
    let mut text = |key: &str, value: &str| {
        keys.push((
            key.to_string(),
            format!("\t<string>{}</string>", escaped(value)),
        ));
    };
    let program = plan.main.place.to_string_lossy();
    text("CFBundleDevelopmentRegion", "English");
    text("CFBundleDisplayName", &bundle.product_name.text);
    text("CFBundleExecutable", &program);
    text("CFBundleIdentifier", &bundle.identifier.text);
    text("CFBundleInfoDictionaryVersion", "6.0");
    text("CFBundleName", &bundle.product_name.text);
    text("CFBundlePackageType", "APPL");
    text("CFBundleShortVersionString", &plan.version);
    text("CFBundleVersion", &plan.version);
    text("LSMinimumSystemVersion", oldest);
    if let Some(category) = &bundle.category {
        let whole = format!("public.app-category.{category}");
        text("LSApplicationCategoryType", &whole);
    }
    if let Some(icon) = icon {
        text("CFBundleIconFile", icon);
    }
    if let Some(copyright) = &bundle.copyright {
        text("NSHumanReadableCopyright", &copyright.text);
    }
    keys.push((
        "NSHighResolutionCapable".to_string(),
        "\t<true/>".to_string(),
    ));
    if let (Some(path), Some(value)) = (&named.info_plist, &bundle.macos.info_plist) {
        let wrong = |why: String| Failed::At(value.span, why);
        for (key, more) in own_info(path).map_err(wrong)? {
            if [
                "CFBundleExecutable",
                "CFBundleIdentifier",
                "CFBundlePackageType",
            ]
            .contains(&&*key)
            {
                let why = format!("`{}` sets `{key}`, which `shibac bundle` does", value.text);
                return Err(wrong(why));
            }
            keys.retain(|(old, _)| *old != key);
            keys.push((key, more));
        }
    }
    let mut whole = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST \
         1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n\
         <dict>\n",
    );
    for (key, value) in keys {
        // The keys of a file have their escapes.
        let _ = writeln!(whole, "\t<key>{key}</key>\n{value}");
    }
    whole.push_str("</dict>\n</plist>\n");
    Ok(whole)
}

/// The keys of a property list and their values as text, as `plutil` writes them: one key to a
/// line, those of the outermost dictionary behind one tab.
fn own_info(path: &Path) -> Result<Vec<(String, String)>, String> {
    let mut command = Command::new("/usr/bin/plutil");
    command
        .args(["-convert", "xml1", "-o", "-", "--"])
        .arg(path);
    let text = String::from_utf8(tool(&mut command)?).map_err(|why| why.to_string())?;
    if text.contains("\n<dict/>\n") {
        return Ok(Vec::new());
    }
    let inner = text.split_once("\n<dict>\n").and_then(|(_, rest)| {
        let (inner, _) = rest.rsplit_once("</dict>\n</plist>")?;
        Some(inner)
    });
    let inner = inner.ok_or("this is no dictionary of keys")?;
    let mut keys: Vec<(String, String)> = Vec::new();
    for line in inner.lines() {
        let key = line
            .strip_prefix("\t<key>")
            .and_then(|line| line.strip_suffix("</key>"));
        match (key, keys.last_mut()) {
            (Some(key), _) => keys.push((key.to_string(), String::new())),
            (None, Some((_, value))) => {
                if !value.is_empty() {
                    value.push('\n');
                }
                value.push_str(line);
            }
            (None, None) => return Err("`plutil` wrote it in another form".to_string()),
        }
    }
    Ok(keys)
}

/// A compressed image with the application and a link to the folder it is to go to.
pub fn dmg(plan: &Plan, app: &Path, no_sign: bool) -> Done<PathBuf> {
    let folder = plan.out.join("dmg");
    fs::create_dir_all(&folder).map_err(|why| failed("cannot make", &folder, &why))?;
    let image = folder.join(format!("{}.dmg", name(plan)?));
    clear(&image)?;
    let stage = tempfile::Builder::new()
        .prefix("stage")
        .tempdir_in(&folder)
        .map_err(|why| failed("cannot make a folder in", &folder, &why))?;
    let inside = stage.path().join(app.file_name().unwrap_or_default());
    tool(Command::new("/usr/bin/ditto").arg(app).arg(&inside)).map_err(Failed::Work)?;
    let link = stage.path().join("Applications");
    #[cfg(unix)]
    std::os::unix::fs::symlink("/Applications", &link)
        .map_err(|why| failed("cannot make", &link, &why))?;
    #[cfg(not(unix))]
    let _ = link;
    let mut tries = 0;
    loop {
        let mut command = Command::new("/usr/bin/hdiutil");
        command
            .args(["create", "-quiet", "-ov", "-fs", "HFS+", "-format", "UDZO"])
            .args(["-volname", &plan.bundle.product_name.text, "-srcfolder"])
            .arg(stage.path())
            .arg(&image);
        match tool(&mut command) {
            Ok(_) => break,
            // Something else, as a virus scanner, may look at the new volume.
            Err(why) if tries < 4 && why.contains("busy") => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_secs(tries));
            }
            Err(why) => return Err(Failed::Work(why)),
        }
    }
    // As Tauri: an image with an ad hoc signature is refused on other computers.
    let identity = plan.bundle.macos.signing_identity.as_ref();
    if let Some(identity) = identity.filter(|identity| !no_sign && identity.text != "-") {
        let mut command = Command::new("/usr/bin/codesign");
        command
            .args(["--force", "--sign", &identity.text])
            .arg(&image);
        sign(plan, &mut command)?;
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::built_for;

    #[test]
    fn a_cut_program_names_no_system() {
        let mut bytes = vec![0; 56];
        bytes[..4].copy_from_slice(&0xfeed_facfu32.to_le_bytes());
        bytes[16] = 1;
        bytes[32] = 0x32;
        bytes[36] = 24;
        bytes[44..48].copy_from_slice(&0x000b_0201u32.to_le_bytes());
        assert_eq!(built_for(&bytes), Some((11, 2, 1)));
        for end in 0..48 {
            assert_eq!(built_for(&bytes[..end]), None, "{end}");
        }
        bytes[16] = 200;
        bytes[32] = 1;
        assert_eq!(built_for(&bytes), None);
    }
}
