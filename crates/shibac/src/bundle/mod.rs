//! `shibac bundle`: an application and an installer from `[bundle]` (docs/design/bundle.md).

mod macos;
mod nsis;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use shiba_diag::{codes, Diagnostic};
use shiba_pkg::bundle::{Bundle, Target, Text};
use shiba_pkg::Resource;
use shiba_span::Span;
use target_lexicon::{Architecture, OperatingSystem};

use crate::commands;
use crate::context::Context;
use crate::report::{Report, Status};
use crate::resources;
use crate::stopped;

/// What the command line asks for.
pub struct Options {
    pub targets: Vec<String>,
    pub run_before: bool,
    pub no_sign: bool,
    pub makensis: Option<PathBuf>,
    /// Write the installer's script, and neither build nor run anything.
    pub script_only: bool,
}

/// Why there is no bundle.
enum Failed {
    /// A value of `shiba.toml`, and what is wrong with it.
    At(Span, String),
    /// The command line, or what is on this computer.
    Usage(String),
    /// A tool or the file system.
    Work(String),
    Report(Box<Report>),
}

type Done<T> = Result<T, Failed>;

/// One file to install.
struct Item {
    /// From the output folder of the build.
    from: PathBuf,
    /// From the folder of the program, or of the resources.
    place: PathBuf,
    span: Span,
}

/// What every kind of bundle has.
struct Plan<'a> {
    ctx: &'a Context,
    bundle: &'a Bundle,
    version: String,
    /// The program that a user starts.
    main: Item,
    /// The other programs of the package, and those of `[resources]`.
    helpers: Vec<Item>,
    resources: Vec<Item>,
    /// Where the bundles go.
    out: PathBuf,
}

/// Where the bundles of `ctx` go, beside the folder of its build.
fn out(ctx: &Context) -> PathBuf {
    (ctx.out_dir.parent().unwrap_or(&ctx.out_dir)).join("bundle")
}

/// Runs the command in a second process, so that one that is stopped leaves nothing: its exit
/// code. `None` if it is to be run here.
pub fn apart(ctx: &Context) -> Option<u8> {
    let free = cfg!(target_os = "macos").then_some(&macos::detach as stopped::Free);
    stopped::apart(&[out(ctx)], free)
}

const STAGE: &str = ".stage-";

/// A new, empty folder for the work of one tool: what it makes gets its place when it is whole,
/// and nothing that was there before is read. The caller holds the lock of `out`.
fn stage(out: &Path) -> Done<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(&stopped::prefix(STAGE))
        .rand_bytes(12)
        .tempdir_in(out)
        .map_err(|why| failed("cannot make a folder in", out, &why))
}

/// Makes the folder `out` and holds it, and removes the stages of runs that were killed.
fn hold(ctx: &Context, out: &Path) -> Done<Option<std::sync::Arc<crate::target_lock::Held>>> {
    folder(ctx, out)?;
    let alone = crate::target_lock::hold(out);
    if alone.is_some() {
        for entry in fs::read_dir(out).into_iter().flatten().flatten() {
            let is_stage = entry.file_name().to_string_lossy().starts_with(STAGE);
            if is_stage && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                macos::release(&entry.path());
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
    Ok(alone)
}

/// Makes `dir`, which is below the folder that builds write to; no link leads out of that.
fn folder(ctx: &Context, dir: &Path) -> Done<()> {
    let base = &ctx.target_dir;
    let made = fs::create_dir_all(base).and_then(|()| {
        let below = dir.strip_prefix(base).map_err(std::io::Error::other)?;
        resources::folder(base, &below.join("x"), &mut BTreeSet::new())
    });
    made.map_err(|why| failed("cannot make", dir, &why))
}

/// Gives what is whole its place. What an earlier run made is moved beside `from`, into the stage,
/// and deleted last: one that is stopped leaves no half of it.
fn place(from: &Path, to: &Path) -> Done<()> {
    let old = from.with_file_name("old");
    let is_there = fs::symlink_metadata(to).is_ok();
    if is_there {
        fs::rename(to, &old).map_err(|why| failed("cannot replace", to, &why))?;
    }
    if let Err(why) = fs::rename(from, to) {
        let mut said = format!("cannot make `{}`: {why}", to.display());
        if let Some(why) = is_there.then(|| fs::rename(&old, to).err()).flatten() {
            said.push_str(&format!("; the old one is lost: {why}"));
        }
        return Err(Failed::Work(said));
    }
    if is_there {
        clear(&old)?;
    }
    Ok(())
}

/// The folder of all builds has to be one: a bundle deletes in there.
fn no_link(ctx: &Context) -> Done<()> {
    let dir = &ctx.target_dir;
    if !fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_symlink()) {
        return Ok(());
    }
    Err(Failed::Usage(format!(
        "`{}` is a symbolic link: name the folder that it leads to, or another one, with \
         `--target-dir <folder>` or the variable SHIBA_TARGET_DIR",
        dir.display()
    )))
}

pub fn run(ctx: &Context, options: &Options) -> Report {
    match make(ctx, options) {
        Ok(report) => report,
        Err(Failed::Report(report)) => *report,
        Err(Failed::At(span, why)) => at(ctx, span, why),
        Err(Failed::Usage(why)) => Report::usage(format!("shibac bundle: {why}")),
        Err(Failed::Work(why)) => Report::internal(format!("shibac bundle: {why}")),
    }
}

/// An error at `span` of `shiba.toml`.
fn at(ctx: &Context, span: Span, why: String) -> Report {
    let mut report = Report {
        status: Status::Errors,
        ..Report::new()
    };
    let path = ctx.root.join(shiba_pkg::MANIFEST);
    let text = fs::read_to_string(&path).unwrap_or_default();
    let is_there = text.get(span.lo as usize..span.hi as usize).is_some();
    let file = report.sources.add_file(&path, text);
    let span = if is_there {
        Span::new(file, span.lo, span.hi)
    } else {
        Span::new(file, 0, 0)
    };
    (report.diagnostics).push(Diagnostic::error(codes::E1024, span, why));
    report.base = Some(ctx.root.clone());
    report
}

fn make(ctx: &Context, options: &Options) -> Done<Report> {
    let Some(bundle) = &ctx.root_package().manifest.bundle else {
        let why = "`shiba.toml` has no `[bundle]`; it needs at least \
                   `identifier = \"org.example.app\"` there";
        return Err(Failed::At(Span::dummy(), why.to_string()));
    };
    let targets = targets(ctx, bundle, options)?;
    let named = Named::find(ctx, bundle, &targets)?;
    let mut notes = Vec::new();
    front_end(ctx, bundle, options, &mut notes)?;
    let plan = plan(ctx, bundle)?;
    no_link(ctx)?;
    if options.script_only {
        let _alone = hold(ctx, &plan.out)?;
        let file = nsis::script(&plan, &named)?.write(&plan)?;
        let mut report = Report::new();
        report.text = Some(format!("wrote {}\n", below(ctx, &file)));
        report.artifacts.push(file.display().to_string());
        if let Some(hooks) = &bundle.nsis.installer_hooks {
            report
                .note
                .push_str(&format!("note: {}\n", nsis::warning(&hooks.text)));
        }
        return Ok(report);
    }
    // Both before the build, which takes longer.
    let mut makensis = None;
    if targets.contains(&Target::Nsis) {
        nsis::script(&plan, &named)?;
        let found = nsis::compiler(options.makensis.as_deref())?;
        nsis::check(&found)?;
        makensis = Some(found);
    }
    if targets.contains(&Target::App) || targets.contains(&Target::Dmg) {
        macos::prepare(bundle)?;
    }
    let mut report = commands::build(ctx, None, None, false);
    if report.status != Status::Ok {
        return Err(Failed::Report(Box::new(report)));
    }
    let _alone = hold(ctx, &plan.out)?;
    let mut made: Vec<(Target, PathBuf)> = Vec::new();
    if targets.contains(&Target::App) || targets.contains(&Target::Dmg) {
        let app = macos::app(&plan, &named, options.no_sign, &mut notes)?;
        made.push((Target::App, app.clone()));
        if targets.contains(&Target::Dmg) {
            made.push((Target::Dmg, macos::dmg(&plan, &app, options.no_sign)?));
        }
    }
    if let Some(makensis) = makensis {
        made.push((Target::Nsis, nsis::installer(&plan, &named, &makensis)?));
        nsis::notes(&plan, &mut notes);
    }
    let mut text = String::new();
    for (target, path) in &made {
        text.push_str(&format!(
            "bundled {} → {}\n",
            target.name(),
            below(ctx, path)
        ));
        report.artifacts.push(path.display().to_string());
    }
    report.text = Some(text);
    for note in notes {
        report.note.push_str(&format!("note: {note}\n"));
    }
    report.data = serde_json::json!({
        "bundles": made
            .iter()
            .map(|(target, path)| serde_json::json!({
                "target": target.name(),
                "path": path.display().to_string(),
            }))
            .collect::<Vec<_>>(),
    });
    Ok(report)
}

/// `path` from the package on, if it is in there.
fn below(ctx: &Context, path: &Path) -> String {
    let path = path.strip_prefix(&ctx.root).unwrap_or(path);
    path.display().to_string()
}

/// Removes what an earlier run made; a link itself, not what it leads to.
fn clear(path: &Path) -> Done<()> {
    let done = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(_) => return Ok(()),
    };
    done.map_err(|why| failed("cannot replace", path, &why))
}

fn failed(what: &str, path: &Path, why: &dyn std::fmt::Display) -> Failed {
    Failed::Work(format!("{what} `{}`: {why}", path.display()))
}

/// What to make: that of the command line, else of the manifest, else all that the system has.
fn targets(ctx: &Context, bundle: &Bundle, options: &Options) -> Done<Vec<Target>> {
    let is_mac = matches!(
        ctx.target.operating_system,
        OperatingSystem::MacOSX(_) | OperatingSystem::Darwin(_)
    );
    let is_windows = ctx.target.operating_system == OperatingSystem::Windows;
    let has = |target: Target| match target {
        Target::App | Target::Dmg => is_mac,
        Target::Nsis => is_windows,
    };
    let mut found = Vec::new();
    for name in &options.targets {
        let Some(target) = Target::of(name) else {
            let why = format!("`{name}` is none of `app`, `dmg` and `nsis`");
            return Err(Failed::Usage(why));
        };
        if !has(target) {
            let why = format!("`{name}` cannot be made for `{}`", ctx.target);
            return Err(Failed::Usage(why));
        }
        found.push(target);
    }
    if found.is_empty() {
        let named = match &*bundle.targets {
            [] => &Target::ALL[..],
            named => named,
        };
        found.extend(named.iter().copied().filter(|target| has(*target)));
    }
    if found.is_empty() {
        return Err(Failed::Usage(format!(
            "there is nothing to make for `{}`: `app` and `dmg` are for macOS, `nsis` is for Windows",
            ctx.target
        )));
    }
    if is_mac && !cfg!(target_os = "macos") {
        let why = "`app` and `dmg` need the tools of macOS, so they are made there only";
        return Err(Failed::Usage(why.to_string()));
    }
    found.sort_unstable();
    found.dedup();
    Ok(found)
}

/// The files that `[bundle]` names, physical.
#[derive(Default)]
struct Named {
    icon: Option<PathBuf>,
    entitlements: Option<PathBuf>,
    info_plist: Option<PathBuf>,
    hooks: Option<PathBuf>,
    installer_icon: Option<PathBuf>,
    webview2: Option<PathBuf>,
}

impl Named {
    /// Those that `targets` need.
    fn find(ctx: &Context, bundle: &Bundle, targets: &[Target]) -> Done<Named> {
        let mut named = Named::default();
        if targets.contains(&Target::App) || targets.contains(&Target::Dmg) {
            named.icon = file(
                ctx,
                bundle.icon.as_ref(),
                Some((b"icns", "an `.icns` file")),
            )?;
            named.entitlements = file(ctx, bundle.macos.entitlements.as_ref(), None)?;
            named.info_plist = file(ctx, bundle.macos.info_plist.as_ref(), None)?;
        }
        if targets.contains(&Target::Nsis) {
            let table = &bundle.nsis;
            let icon = Some((&b"\0\0\x01\0"[..], "an `.ico` file"));
            let program = Some((&b"MZ"[..], "a program for Windows"));
            named.hooks = file(ctx, table.installer_hooks.as_ref(), None)?;
            named.installer_icon = file(ctx, table.installer_icon.as_ref(), icon)?;
            named.webview2 = file(ctx, table.webview2_installer.as_ref(), program)?;
        }
        Ok(named)
    }
}

/// The file `value`, if it is in the package and starts as `kind` does.
fn file(ctx: &Context, value: Option<&Text>, kind: Option<(&[u8], &str)>) -> Done<Option<PathBuf>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let wrong = |why: String| Failed::At(value.span, format!("`{}` {why}", value.text));
    let root = shiba_pkg::physical(&ctx.root).unwrap_or_else(|_| ctx.root.clone());
    let path = shiba_pkg::physical(&root.join(&value.text))
        .map_err(|why| wrong(format!("cannot be read: {why}")))?;
    if !path.starts_with(&root) {
        return Err(wrong(
            "leaves the package through a symbolic link".to_string(),
        ));
    }
    let mut opened = shiba_pkg::files::open_real(&path)
        .map_err(|why| wrong(format!("cannot be read: {why}")))?;
    if let Some((start, name)) = kind {
        let mut first = vec![0; start.len()];
        let read = std::io::Read::read_exact(&mut opened, &mut first);
        if read.is_err() || first != start {
            return Err(wrong(format!("is not {name}")));
        }
    }
    Ok(Some(path))
}

/// `text` of a project as one line that a terminal shows as it is.
fn shown(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            let is_plain =
                !c.is_control() && shiba_pkg::bundle::line_fault(&format!("a{c}a")).is_none();
            let hidden = (!is_plain).then(|| c.escape_default());
            is_plain
                .then_some(c)
                .into_iter()
                .chain(hidden.into_iter().flatten())
        })
        .collect()
}

/// Sees that the front end is there. Its command is the project's, so it runs only if the user
/// asks for it.
fn front_end(
    ctx: &Context,
    bundle: &Bundle,
    options: &Options,
    notes: &mut Vec<String>,
) -> Done<()> {
    let Some(front) = &bundle.front_end else {
        if options.run_before {
            let why = "`--run-before` needs `command` in `[bundle.front-end]`";
            return Err(Failed::Usage(why.to_string()));
        }
        return Ok(());
    };
    let command = front.command.as_ref();
    if options.run_before {
        let Some(command) = command else {
            let why = "`--run-before` needs `command` here".to_string();
            return Err(Failed::At(front.dir.span, why));
        };
        let dir = match &front.command_dir {
            Some(dir) => ctx.root.join(&dir.text),
            None => ctx.root.clone(),
        };
        if !dir.is_dir() {
            let span = front
                .command_dir
                .as_ref()
                .map_or(command.span, |dir| dir.span);
            let why = format!(
                "the command cannot run in `{}`: it is no folder",
                dir.display()
            );
            return Err(Failed::At(span, why));
        }
        run_before(ctx, &command.text, &dir)
            .map_err(|why| Failed::At(command.span, format!("the command {why}")))?;
    }
    let dir = ctx.root.join(&front.dir.text);
    let is_there = fs::read_dir(&dir).is_ok_and(|mut all| all.next().is_some());
    let told = command.map(|command| shown(&command.text));
    match (is_there, told) {
        (true, Some(told)) if !options.run_before => notes.push(format!(
            "the front end is `{}` as it is now; `{told}` makes it and was not run (`--run-before` \
             runs it)",
            front.dir.text
        )),
        (true, _) => {}
        (false, told) => {
            let mut why = format!("the front end `{}` is empty or not there", front.dir.text);
            if let Some(told) = told.filter(|_| !options.run_before) {
                why.push_str(&format!(
                    "; the project makes it with the shell command `{told}`: run it, or let \
                     `shibac bundle --run-before` run it"
                ));
            }
            return Err(Failed::At(front.dir.span, why));
        }
    }
    Ok(())
}

fn run_before(ctx: &Context, text: &str, dir: &Path) -> Result<(), String> {
    eprintln!("shibac: running `{}` in `{}`", shown(text), dir.display());
    let mut command = if cfg!(windows) {
        let mut command = Command::new("cmd");
        command.args(["/S", "/C"]);
        command
    } else {
        let mut command = Command::new("sh");
        command.arg("-c");
        command
    };
    // As `cmd` wants it: the rest of the line, not an argument with escapes.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::raw_arg(&mut command, format!("\"{text}\""));
    #[cfg(not(windows))]
    command.arg(text);
    // What the tools of a front end know from Tauri.
    let (platform, family) = match ctx.target.operating_system {
        OperatingSystem::Windows => ("windows", "windows"),
        OperatingSystem::Linux => ("linux", "unix"),
        _ => ("darwin", "unix"),
    };
    let done = command
        .current_dir(dir)
        .env("TAURI_ENV_PLATFORM", platform)
        .env("TAURI_ENV_FAMILY", family)
        .env("TAURI_ENV_ARCH", ctx.target.architecture.to_string())
        .env("TAURI_ENV_TARGET_TRIPLE", ctx.target.to_string())
        .stdin(Stdio::null())
        .stdout(std::io::stderr())
        .status()
        .map_err(|why| format!("cannot run: {why}"))?;
    if done.success() {
        return Ok(());
    }
    Err(format!("failed: {done}"))
}

const LONGEST_VERSION: usize = 64;

/// The programs and files to install, checked before anything is compiled.
fn plan<'a>(ctx: &'a Context, bundle: &'a Bundle) -> Done<Plan<'a>> {
    let manifest = &ctx.root_package().manifest;
    let is_windows = ctx.target.operating_system == OperatingSystem::Windows;
    let exe = if is_windows { ".exe" } else { "" };
    let programs =
        commands::programs(ctx, None).map_err(|report| Failed::Report(Box::new(report)))?;
    let own = programs.iter().position(Option::is_none);
    let is_library = !ctx.root.join("src/main.shiba").is_file();
    let named = bundle.main.as_ref().and_then(|main| {
        let mut names = programs.iter().map(|program| {
            let bin = program.as_ref().map(|bin| &bin.name);
            bin.unwrap_or(&manifest.package.name)
        });
        names.position(|name| *name == main.text)
    });
    let main = match own {
        _ if named.is_some_and(|at| programs[at].is_some() || !is_library) => named.unwrap_or(0),
        Some(at) if !is_library => at,
        _ if manifest.bins.len() == 1 => programs.iter().position(Option::is_some).unwrap_or(0),
        _ => {
            let why =
                "the package has no `src/main.shiba`: name the program that a user starts with `main`";
            return Err(Failed::At(bundle.identifier.span, why.to_string()));
        }
    };
    let mut items = Vec::new();
    for (at, program) in programs.iter().enumerate() {
        let built = program
            .as_ref()
            .map_or(&manifest.package.name, |bin| &bin.name);
        if program.is_none() && is_library {
            continue;
        }
        let (name, span) = match bundle.programs.get(built) {
            Some(name) => (&name.text, name.span),
            None => (built, bundle.identifier.span),
        };
        let item = Item {
            from: format!("{built}{exe}").into(),
            place: format!("{name}{exe}").into(),
            span,
        };
        if at == main {
            items.insert(0, item);
        } else {
            items.push(item);
        }
    }
    let mut helpers = items.split_off(1);
    let main = items.remove(0);
    let mut files = Vec::new();
    let copies = resources::plan(ctx).map_err(|report| Failed::Report(Box::new(report)))?;
    for copy in copies {
        let entry = manifest
            .resources
            .iter()
            .find(|one| one.to_span == copy.span);
        let item = Item {
            from: copy.place.clone(),
            place: copy.place,
            span: copy.span,
        };
        if entry.is_some_and(is_program) {
            helpers.push(item);
        } else {
            files.push(item);
        }
    }
    // `Version::parse` refuses other letters too; here it becomes a part of paths and scripts.
    let version = manifest.package.version.to_string();
    let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
    if version.len() > LONGEST_VERSION || !version.chars().all(is_plain) {
        let why = format!(
            "this version cannot be in the name of a file: it has at most {LONGEST_VERSION} \
             letters, digits, `.` and `-`"
        );
        return Err(Failed::At(manifest.package.version_span, why));
    }
    let plan = Plan {
        ctx,
        bundle,
        version,
        main,
        helpers,
        resources: files,
        out: out(ctx),
    };
    distinct([&plan.main].into_iter().chain(&plan.helpers))?;
    Ok(plan)
}

/// Whether an entry of `[resources]` is a program, as its name ends as one.
fn is_program(entry: &Resource) -> bool {
    entry.to.ends_with("{exe}")
}

/// Refuses two items with one place, also where only case differs.
fn distinct<'a>(items: impl Iterator<Item = &'a Item>) -> Done<()> {
    let mut taken: BTreeMap<String, &Path> = BTreeMap::new();
    for item in items {
        let key = item
            .place
            .to_string_lossy()
            .replace('\\', "/")
            .to_lowercase();
        if let Some(other) = taken.insert(key, &item.from) {
            let why = format!(
                "both `{}` and `{}` would be installed as `{}`",
                other.display(),
                item.from.display(),
                item.place.display()
            );
            return Err(Failed::At(item.span, why));
        }
    }
    Ok(())
}

/// The processor as Tauri writes it into the names of its bundles.
fn arch(ctx: &Context) -> Done<&'static str> {
    let is_windows = ctx.target.operating_system == OperatingSystem::Windows;
    match ctx.target.architecture {
        Architecture::X86_64 => Ok("x64"),
        Architecture::X86_32(_) if is_windows => Ok("x86"),
        Architecture::Aarch64(_) if is_windows => Ok("arm64"),
        Architecture::Aarch64(_) => Ok("aarch64"),
        _ => Err(Failed::Usage(format!(
            "there is no bundle for `{}`",
            ctx.target
        ))),
    }
}

/// The name of a bundle without its ending.
fn name(plan: &Plan) -> Done<String> {
    let product = &plan.bundle.product_name.text;
    Ok(format!("{product}_{}_{}", plan.version, arch(plan.ctx)?))
}

/// Runs a tool, and gives what it wrote. What it says of an error is part of ours.
fn tool(command: &mut Command) -> Result<Vec<u8>, String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|why| format!("cannot run `{name}`: {why}"))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let mut said = String::from_utf8_lossy(&output.stdout).into_owned();
    said.push_str(&String::from_utf8_lossy(&output.stderr));
    let said: Vec<String> = said.lines().map(shown).collect();
    Err(format!(
        "`{name}` failed ({}):\n{}",
        output.status,
        said.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::place;
    use std::fs;

    #[test]
    fn a_result_replaces_the_old_one_only_as_a_whole() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (new, last) = (dir.path().join("stage/x.app"), dir.path().join("x.app"));
        let make = |path: &std::path::Path, text: &str| {
            fs::create_dir_all(path).expect("mkdir");
            fs::write(path.join("a"), text).expect("write");
        };
        let text = || fs::read_to_string(last.join("a")).expect("read");
        make(&last, "old");
        fs::create_dir(dir.path().join("stage")).expect("mkdir");
        // There is no new one, so the second step fails.
        assert!(place(&new, &last).is_err());
        assert_eq!(text(), "old");
        for (which, is_there) in [("one", true), ("two", false)] {
            make(&new, which);
            if !is_there {
                fs::remove_dir_all(&last).expect("remove");
            }
            assert!(place(&new, &last).is_ok());
            assert_eq!(text(), which);
            assert_eq!(
                fs::read_dir(dir.path().join("stage"))
                    .expect("read")
                    .count(),
                0
            );
        }
    }
}
