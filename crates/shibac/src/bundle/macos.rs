//! `<Product>.app` and the disk image with it.

use std::fmt::Write;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use shiba_pkg::bundle::{version_fault, Bundle};
use shiba_pkg::files;

use super::{distinct, failed, folder, name, place, stage, tool, Done, Failed, Item, Named, Plan};

/// The first macOS for Apple's own processors.
const OLDEST: &str = "11.0";
const VARIABLE: &str = "MACOSX_DEPLOYMENT_TARGET";

/// The oldest macOS that the programs are built for, which is that of this computer otherwise.
pub fn prepare(bundle: &Bundle) -> Done<()> {
    if let Some(asked) = &bundle.macos.minimum_system_version {
        std::env::set_var(VARIABLE, &asked.text);
        return Ok(());
    }
    let set = std::env::var_os(VARIABLE).filter(|value| !value.is_empty());
    let Some(set) = set else {
        std::env::set_var(VARIABLE, OLDEST);
        return Ok(());
    };
    let set = set.to_string_lossy();
    version_fault(&set, 1..=3).map_or(Ok(()), |why| {
        Err(Failed::Usage(format!("{VARIABLE}: {}", super::shown(&why))))
    })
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
    let last = plan.out.join("macos");
    folder(plan.ctx, &last)?;
    let last = last.join(format!("{}.app", plan.bundle.product_name.text));
    let stage = stage(&plan.out)?;
    let app = stage.path().join(last.file_name().unwrap_or_default());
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
    let oldest = oldest(plan, &inner)?;
    let icon = icon.map(|icon| icon.place.display().to_string());
    let info = info(plan, named, icon.as_deref(), &oldest)?;
    let list = contents.join("Info.plist");
    fs::write(&list, info).map_err(|why| failed("cannot write", &list, &why))?;
    if no_sign {
        place(&app, &last)?;
        return Ok(last);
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
        sign(plan, command.arg(path).current_dir(stage.path()))?;
    }
    let mut verify = Command::new("/usr/bin/codesign");
    verify.args(["--verify", "--deep", "--strict"]).arg(&app);
    tool(verify.current_dir(stage.path())).map_err(Failed::Work)?;
    place(&app, &last)?;
    notes.push(if identity == "-" {
        "the application has an ad hoc signature: on other computers macOS asks before it runs"
            .to_string()
    } else {
        "the application is signed but not notarized, which `shibac` does not do".to_string()
    });
    Ok(last)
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

/// The bytes only: `codesign` refuses some of the attributes that `fs::copy` takes along.
fn copy(from: &Path, to: &Path, is_program: bool) -> Done<()> {
    let write = || -> io::Result<()> {
        if let Some(dir) = to.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut old = files::open(from)?;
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

/// The oldest macOS that the application is for. All `programs` have to run there: one that was
/// built for the macOS of this computer would not start on an older one.
fn oldest(plan: &Plan, programs: &[PathBuf]) -> Done<String> {
    let asked = plan.bundle.macos.minimum_system_version.as_ref();
    let text = asked.map_or_else(
        || std::env::var(VARIABLE).unwrap_or_else(|_| OLDEST.to_string()),
        |asked| asked.text.clone(),
    );
    for path in programs {
        let Some(needs) = files::read(path).ok().and_then(|bytes| built_for(&bytes)) else {
            continue;
        };
        if needs > parts(&text) {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let why = format!(
                "`{name}` needs macOS {}.{}.{}, but the application is for {text}: build it for \
                 that, or set `minimum-system-version` in `[bundle.macos]`",
                needs.0, needs.1, needs.2
            );
            let span = asked.map_or(plan.bundle.identifier.span, |asked| asked.span);
            return Err(Failed::At(span, why));
        }
    }
    Ok(text)
}

fn parts(version: &str) -> (u32, u32, u32) {
    let mut parts = version.split('.').map(|part| part.parse().unwrap_or(0));
    let mut next = || parts.next().unwrap_or(0);
    (next(), next(), next())
}

/// The macOS that a Mach-O program names in its load commands; the newest, if it is for several
/// processors.
fn built_for(bytes: &[u8]) -> Option<(u32, u32, u32)> {
    let word = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    if word(0)? != 0xcafe_babe {
        return one_built_for(bytes);
    }
    (0..word(4)?.min(20) as usize)
        .filter_map(|nth| {
            let at = 8 + 20 * nth;
            let (from, size) = (word(at + 8)? as usize, word(at + 12)? as usize);
            one_built_for(bytes.get(from..from.checked_add(size)?)?)
        })
        .max()
}

fn one_built_for(bytes: &[u8]) -> Option<(u32, u32, u32)> {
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
            let own = more.trim();
            let own = own.strip_prefix("<string>");
            let own = own.and_then(|own| own.strip_suffix("</string>"));
            if key == "LSMinimumSystemVersion"
                && !own.is_some_and(|own| {
                    version_fault(own, 1..=3).is_none() && parts(own) >= parts(oldest)
                })
            {
                let why = format!(
                    "`{}` sets `{key}`, but not to {oldest} or later, which the programs are \
                     built for",
                    value.text
                );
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
    let last = plan.out.join("dmg");
    folder(plan.ctx, &last)?;
    let last = last.join(format!("{}.dmg", name(plan)?));
    let stage = stage(&plan.out)?;
    let image = stage.path().join("image.dmg");
    let whole = stage.path().join("whole");
    fs::create_dir(&whole).map_err(|why| failed("cannot make", &whole, &why))?;
    let inside = whole.join(app.file_name().unwrap_or_default());
    let mut ditto = Command::new("/usr/bin/ditto");
    ditto.arg(app).arg(&inside).current_dir(stage.path());
    tool(&mut ditto).map_err(Failed::Work)?;
    let link = whole.join("Applications");
    #[cfg(unix)]
    std::os::unix::fs::symlink("/Applications", &link)
        .map_err(|why| failed("cannot make", &link, &why))?;
    #[cfg(not(unix))]
    let _ = link;
    let mut tries = 0;
    loop {
        let mut command = Command::new(HDIUTIL);
        command
            .args(["create", "-quiet", "-ov", "-fs", "HFS+", "-format", "UDZO"])
            .args(["-volname", &plan.bundle.product_name.text, "-srcfolder"])
            .arg(&whole)
            .arg(&image)
            .current_dir(stage.path());
        match tool(&mut command) {
            Ok(_) => break,
            // Something else, as a virus scanner, may look at the new volume.
            Err(why) if tries < 4 && why.contains("busy") => {
                tries += 1;
                detach(stage.path(), false);
                std::thread::sleep(std::time::Duration::from_secs(tries));
            }
            Err(why) => {
                release(stage.path());
                return Err(Failed::Work(why));
            }
        }
    }
    // As Tauri: an image with an ad hoc signature is refused on other computers.
    let identity = plan.bundle.macos.signing_identity.as_ref();
    if let Some(identity) = identity.filter(|identity| !no_sign && identity.text != "-") {
        let mut command = Command::new("/usr/bin/codesign");
        command
            .args(["--force", "--sign", &identity.text])
            .arg(&image)
            .current_dir(stage.path());
        sign(plan, &mut command)?;
    }
    let mut verify = Command::new(HDIUTIL);
    verify.args(["verify", "-quiet"]).arg(&image);
    tool(verify.current_dir(stage.path())).map_err(Failed::Work)?;
    place(&image, &last)?;
    Ok(last)
}

const HDIUTIL: &str = "/usr/bin/hdiutil";

/// Detaches the images in `stage` that a stopped `hdiutil` left behind, as another process has
/// them: whether none is left. macOS warns the user of one that is detached by force.
pub fn detach(stage: &Path, force: bool) -> bool {
    !cfg!(target_os = "macos") || detach_with(Path::new(HDIUTIL), stage, force)
}

/// Detaches them by force only if they stay in use.
pub fn release(stage: &Path) {
    for _ in 0..5 {
        if detach(stage, false) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    detach(stage, true);
}

fn detach_with(hdiutil: &Path, stage: &Path, force: bool) -> bool {
    let Ok(stage) = shiba_pkg::physical(stage) else {
        return true;
    };
    let Ok(said) = tool(Command::new(hdiutil).arg("info")) else {
        return false;
    };
    let mut is_free = true;
    for device in attached(&String::from_utf8_lossy(&said), &stage) {
        let mut command = Command::new(hdiutil);
        command.args(["detach", "-quiet", &device]);
        command.args(force.then_some("-force"));
        is_free &= tool(&mut command).is_ok();
    }
    is_free
}

/// The whole disks of the images below `stage`, from what `hdiutil info` says.
fn attached(said: &str, stage: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut is_ours = false;
    for line in said.lines() {
        if let Some(path) = line.strip_prefix("image-path") {
            let path = path.trim_start().trim_start_matches(':').trim_start();
            is_ours = Path::new(path).starts_with(stage);
        } else if is_ours && line.starts_with("/dev/disk") {
            found.extend(line.split_whitespace().next().map(str::to_string));
            is_ours = false;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::{attached, built_for};
    use std::path::Path;

    /// With a stand-in for `hdiutil`, which says that an image is in use unless it is forced.
    #[cfg(unix)]
    #[test]
    fn force_is_only_used_if_it_is_asked_for() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let stage = shiba_pkg::physical(dir.path()).expect("physical");
        let hdiutil = stage.join("hdiutil");
        let text = format!(
            "#!/bin/sh\ncd '{0}'\nif [ $1 = info ]; then\nprintf 'image-path : {0}/i.dmg\\n\
             /dev/disk5\\tx\\n'\nexit\nfi\necho \"$*\" >> log\n[ \"$4\" = -force ]\n",
            stage.display()
        );
        fs::write(&hdiutil, text).expect("write");
        fs::set_permissions(&hdiutil, fs::Permissions::from_mode(0o755)).expect("mode");
        assert!(!super::detach_with(&hdiutil, &stage, false));
        assert!(super::detach_with(&hdiutil, &stage, true));
        let log = fs::read_to_string(stage.join("log")).expect("log");
        assert_eq!(
            log,
            "detach -quiet /dev/disk5\ndetach -quiet /dev/disk5 -force\n"
        );
    }

    #[test]
    fn only_images_of_the_stage_are_detached() {
        let said = "====\nimage-path      : /a/other.dmg\n/dev/disk4\tx\n/dev/disk4s1\tx\n====\n\
                    image-path      : /a/.stage-1/i.dmg\n/dev/disk5\tx\n/dev/disk5s1\tx\t/V\n";
        assert_eq!(attached(said, Path::new("/a/.stage-1")), ["/dev/disk5"]);
        assert!(attached(said, Path::new("/a/.stage-")).is_empty());
    }

    #[test]
    fn a_program_for_two_processors_needs_the_newer_system() {
        let one = |version: u32| {
            let mut bytes = vec![0; 56];
            bytes[..4].copy_from_slice(&0xfeed_facfu32.to_le_bytes());
            bytes[16] = 1;
            bytes[32] = 0x32;
            bytes[36] = 24;
            bytes[44..48].copy_from_slice(&version.to_le_bytes());
            bytes
        };
        let mut both = [0xcafe_babeu32, 2, 0, 0, 100, 56, 0, 0, 0, 200, 56, 0]
            .map(u32::to_be_bytes)
            .concat();
        both.resize(100, 0);
        both.extend(one(0x000b_0000));
        both.resize(200, 0);
        both.extend(one(0x000d_0100));
        assert_eq!(built_for(&both), Some((13, 1, 0)));
    }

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
