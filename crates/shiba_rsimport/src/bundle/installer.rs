//! `[bundle]` of the new `shiba.toml`, for `shibac bundle`, from `tauri.conf.json`.

use std::path::{Path, PathBuf};

use serde_json::Value;
use shiba_pkg::bundle::{line_fault, name_fault, Target};
use shiba_pkg::{files, Manifest};
use shiba_span::FileId;

use super::{ends, quoted, Content, File, Work};
use crate::{paths, shown, Finding, Kind};

type Lines = Vec<(&'static str, String)>;

/// What `tauri build` would make, as far as `shibac bundle` makes it.
#[derive(Default)]
pub struct Installer {
    /// Each a key and its value in TOML.
    top: Lines,
    macos: Lines,
    nsis: Lines,
    front: Option<Front>,
    /// `mainBinaryName`.
    main: Option<String>,
    config: PathBuf,
}

/// The front end, by paths in the project.
struct Front {
    dir: PathBuf,
    command: Option<(String, PathBuf)>,
}

/// The package that has the table.
pub struct Home<'a> {
    pub dir: &'a Path,
    pub name: &'a str,
    /// Whether the first program is the package's own, `src/main.shiba`.
    pub is_own: bool,
    /// The programs: the name in shiba, and that in Cargo. The one that starts is first.
    pub programs: Vec<(String, String)>,
}

/// Why `shibac` would refuse a manifest with `tables`.
fn refused(tables: &str, home: Option<&Home>) -> Option<String> {
    let name = home.map_or("app", |home| home.name);
    let mut text = format!("[package]\nname = {}\nversion = \"0.1.0\"\n", quoted(name));
    if let Some(home) = home {
        for (bin, _) in &home.programs[usize::from(home.is_own)..] {
            text.push_str(&format!("[[bin]]\nname = {}\n", quoted(bin)));
        }
    }
    let (_, sink) = Manifest::parse(&(text + tables), FileId(0));
    let first = sink.diagnostics().first()?;
    Some(first.message.lines().last().unwrap_or_default().to_string())
}

impl Installer {
    /// The tables, after `before`, which has `[windows]`.
    pub fn tables(&self, home: &Home, before: &str) -> Result<String, Box<Finding>> {
        let write = |lines: &Lines| -> String {
            (lines.iter())
                .map(|(key, value)| format!("{key} = {value}\n"))
                .collect()
        };
        let mut text = format!("\n[bundle]\n{}", write(&self.top));
        if let Some((main, _)) = home.programs.first() {
            if !home.is_own && home.programs.len() > 1 {
                text.push_str(&format!("main = {}\n", quoted(main)));
            }
        }
        let mut names = String::new();
        for (at, (built, cargo)) in home.programs.iter().enumerate() {
            let name = self.main.as_ref().filter(|_| at == 0).unwrap_or(cargo);
            if name != built {
                names.push_str(&format!("{} = {}\n", quoted(built), quoted(name)));
            }
        }
        if !names.is_empty() {
            text.push_str(&format!("\n[bundle.programs]\n{names}"));
        }
        if let Some(front) = &self.front {
            // A directory of `--with` has another place in the new project.
            let of = |path: &Path| quoted(&paths::relative(home.dir, &paths::placed(path)));
            text.push_str(&format!("\n[bundle.front-end]\ndir = {}\n", of(&front.dir)));
            if let Some((command, dir)) = &front.command {
                let (command, dir) = (quoted(command), of(dir));
                text.push_str(&format!("command = {command}\ncommand-dir = {dir}\n"));
            }
        }
        for (name, lines) in [("macos", &self.macos), ("nsis", &self.nsis)] {
            if !lines.is_empty() {
                text.push_str(&format!("\n[bundle.{name}]\n{}", write(lines)));
            }
        }
        match refused(&format!("{before}{text}"), Some(home)) {
            None => Ok(text),
            Some(why) => Err(Box::new(Finding::new(
                Kind::NotConverted,
                &self.config,
                0,
                format!("`[bundle]` is not written: {why}"),
            ))),
        }
    }
}

const NSIS: &str = "/bundle/windows/nsis";

impl Work<'_> {
    /// What `shibac bundle` needs. Tauri makes nothing if `active` is not set.
    pub(super) fn installer(&mut self) {
        if self.get("/bundle/active").and_then(Value::as_bool) != Some(true) {
            return;
        }
        let Some(identifier) = self.string("/identifier") else {
            let text = "`[bundle]` is not written: the configuration has no `identifier`";
            self.in_config(Kind::NotConverted, "bundle", text.to_string());
            return;
        };
        let line = format!("identifier = {}\n", quoted(&identifier));
        if let Some(why) = refused(&format!("[bundle]\n{line}"), None) {
            let text = format!("`[bundle]` is not written: {why}");
            self.in_config(Kind::NotConverted, &identifier, text);
            return;
        }
        let mut made = Installer {
            config: self.config.clone(),
            top: vec![("identifier", quoted(&identifier))],
            ..Installer::default()
        };
        let targets: Vec<String> = (self.targets().iter())
            .filter_map(|name| Target::of(name))
            .map(|target| quoted(target.name()))
            .collect();
        if !targets.is_empty() {
            made.top
                .push(("targets", format!("[{}]", targets.join(", "))));
        }
        self.texts(&mut made);
        self.for_macos(&mut made);
        self.for_nsis(&mut made);
        made.front = self.front();
        if let Some(main) = self.string("/mainBinaryName") {
            let tables = format!(
                "[bundle]\n{line}[bundle.programs]\napp = {}\n",
                quoted(&main)
            );
            match refused(&tables, None) {
                None => made.main = Some(main),
                Some(why) => self.left_out("/mainBinaryName", &main, &why),
            }
        }
        self.commands();
        self.links();
        self.bundle.installer = Some(made);
    }

    /// `bundle.targets`; none for all.
    pub(super) fn targets(&self) -> Vec<String> {
        match self.get("/bundle/targets") {
            Some(Value::String(one)) if one != "all" => vec![one.clone()],
            Some(Value::Array(all)) => (all.iter().filter_map(Value::as_str))
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Adds the text at `path` to `lines` as `key`, if `[bundle]` can have it.
    fn text(&mut self, lines: &mut Lines, table: &str, key: &'static str, path: &str) {
        let Some(value) = self.string(path).filter(|text| !text.is_empty()) else {
            return;
        };
        let modes = ["currentUser", "perMachine", "both"];
        if key == "install-mode" && !modes.contains(&&*value) {
            let why = format!(
                "`{}` is none of `currentUser`, `perMachine` and `both`",
                shown(&value)
            );
            self.left_out(path, &value, &why);
            return;
        }
        let written = quoted(&value);
        let table = format!("\n[bundle]\nidentifier = \"org.example.app\"\n{table}\n{key} = ");
        match refused(&format!("{table}{written}\n"), None) {
            None => lines.push((key, written)),
            Some(why) => self.left_out(path, &value, &why),
        }
    }

    fn left_out(&mut self, path: &str, value: &str, why: &str) {
        let name = path.trim_start_matches('/').replace('/', ".");
        let text = format!("`{name}` is left out of `[bundle]`: {why}");
        self.in_config(Kind::NotConverted, value, text);
    }

    /// Adds the file `value`, which `path` names, and copies it.
    fn one_file(
        &mut self,
        lines: &mut Lines,
        key: &'static str,
        path: &str,
        value: &str,
    ) -> Option<PathBuf> {
        let from = self.config.parent().unwrap_or(Path::new("")).to_path_buf();
        match self.file(&from, value) {
            Ok((own, file)) => {
                lines.push((key, quoted(&own)));
                let by = (self.config.clone(), self.line(value));
                self.bundle.files.push(File {
                    content: Content::Copy(file.clone()),
                    place: PathBuf::from(&own),
                    by,
                });
                Some(file)
            }
            Err(why) => {
                self.left_out(path, value, &format!("`{}`: {why}", shown(value)));
                None
            }
        }
    }

    fn file_at(&mut self, lines: &mut Lines, key: &'static str, path: &str) -> Option<PathBuf> {
        let value = self.string(path).filter(|text| !text.is_empty())?;
        self.one_file(lines, key, path, &value)
    }

    fn texts(&mut self, made: &mut Installer) {
        // `[windows]` has these, but there any text will do.
        for (key, name, fault) in [
            (
                "product-name",
                "product-name",
                name_fault as fn(&str) -> Option<String>,
            ),
            ("publisher", "company-name", name_fault),
            ("copyright", "copyright", line_fault),
        ] {
            let all = &self.bundle.texts;
            let Some((_, value)) = all.iter().find(|(one, _)| *one == name).cloned() else {
                continue;
            };
            let Some(why) = fault(&value) else {
                continue;
            };
            let plain = |c: char| match c {
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' if key != "copyright" => '-',
                '$' => ' ',
                c if line_fault(&format!("a{c}a")).is_some() => ' ',
                c => c,
            };
            let clean: String = value.chars().map(plain).take(100).collect();
            let clean = clean.trim().trim_start_matches(['.', '-', ' ']);
            let mut clean = clean.trim_end_matches(['.', ' ']).to_string();
            if fault(&clean).is_some() {
                clean.clone_from(&self.package.name);
            }
            let text = format!(
                "`{key}` of `[bundle]` is `{}`, not `{}`: {why}",
                shown(&clean),
                shown(&value)
            );
            self.in_config(Kind::Check, &value, text);
            made.top.push((key, quoted(&clean)));
        }
        self.text(&mut made.top, "", "homepage", "/bundle/homepage");
        self.text(&mut made.top, "", "category", "/bundle/category");
        let icons = self.get("/bundle/icon").and_then(Value::as_array);
        let icons = icons.into_iter().flatten().filter_map(Value::as_str);
        let icon = icons.filter(|icon| ends(icon, "icns")).map(str::to_string);
        if let Some(icon) = icon.into_iter().next() {
            self.one_file(&mut made.top, "icon", "/bundle/icon", &icon);
        }
    }

    fn for_macos(&mut self, made: &mut Installer) {
        const TABLE: &str = "[bundle.macos]";
        let lines = &mut made.macos;
        let version = "/bundle/macOS/minimumSystemVersion";
        self.text(lines, TABLE, "minimum-system-version", version);
        let identity = "/bundle/macOS/signingIdentity";
        self.text(lines, TABLE, "signing-identity", identity);
        if self.get("/bundle/macOS/hardenedRuntime") == Some(&Value::Bool(false)) {
            lines.push(("hardened-runtime", "false".to_string()));
        }
        self.file_at(lines, "entitlements", "/bundle/macOS/entitlements");
        // Tauri takes this one even if nothing names it.
        let beside = "Info.plist";
        let from = self.config.parent().unwrap_or(Path::new(""));
        let is_beside = self.source.join(from).join(beside).is_file();
        let named = "/bundle/macOS/infoPlist";
        if is_beside && self.string(named).is_some_and(|name| name != beside) {
            let why =
                "`Info.plist` beside the configuration is taken, and `[bundle]` has one: put \
                       the keys of both into it";
            let name = self.string(named).unwrap_or_default();
            self.left_out(named, &name, why);
        }
        if is_beside {
            self.one_file(lines, "info-plist", named, beside);
        } else {
            self.file_at(lines, "info-plist", named);
        }
    }

    fn for_nsis(&mut self, made: &mut Installer) {
        const TABLE: &str = "[bundle.nsis]";
        let lines = &mut made.nsis;
        let at = |key: &str| format!("{NSIS}/{key}");
        self.text(lines, TABLE, "install-mode", &at("installMode"));
        if let Some(hooks) = self.file_at(lines, "installer-hooks", &at("installerHooks")) {
            let text = files::read(self.source.join(&hooks)).unwrap_or_default();
            let text = String::from_utf8_lossy(&text).to_lowercase();
            let value = self.string(&at("installerHooks")).unwrap_or_default();
            let told = format!(
                "`{}` is code of the project that `shibac bundle` gives to NSIS: it can run \
                 commands on this computer while the installer is made, and runs in the installer",
                shown(&paths::slashed(&hooks))
            );
            self.in_config(Kind::Check, &value, told);
            let is_word = |word: &str| text.lines().any(|line| line.trim().starts_with(word));
            if is_word("!include") || is_word("file ") || text.contains("nsis_tauri_utils::") {
                let text = format!(
                    "`{}` may name files and plugins of its own: only the file itself was copied",
                    shown(&paths::slashed(&hooks))
                );
                self.in_config(Kind::Check, &value, text);
            }
        }
        self.file_at(lines, "installer-icon", &at("installerIcon"));
        self.text(lines, TABLE, "start-menu-folder", &at("startMenuFolder"));
        let all = self.get(&at("languages")).and_then(Value::as_array);
        let all = all.into_iter().flatten().filter_map(Value::as_str);
        let (known, other): (Vec<String>, Vec<String>) = (all.map(str::to_string))
            .partition(|name| shiba_pkg::bundle::LANGUAGES.contains(&name.as_str()));
        for name in other {
            let why = format!("NSIS has no language `{}`", shown(&name));
            self.left_out(&at("languages"), &name, &why);
        }
        if !known.is_empty() {
            let known: Vec<String> = known.iter().map(|name| quoted(name)).collect();
            lines.push(("languages", format!("[{}]", known.join(", "))));
        }
        let mode = self.string("/bundle/windows/webviewInstallMode/type");
        match mode.as_deref() {
            Some("skip") => lines.push(("webview2", quoted("skip"))),
            Some(other) if other != "downloadBootstrapper" => {
                let why = "the installer downloads WebView2; for one in the installer, get \
                           Microsoft's program and name it in `webview2-installer`";
                let other = other.to_string();
                self.left_out("/bundle/windows/webviewInstallMode", &other, why);
            }
            _ => {}
        }
        let silent = "/bundle/windows/webviewInstallMode/silent";
        if self.get(silent) == Some(&Value::Bool(false)) {
            self.left_out(
                silent,
                "silent",
                "WebView2 is always installed without its window",
            );
        }
        let oldest = at("minimumWebview2Version");
        let oldest = match self.get(&oldest) {
            Some(_) => oldest,
            None => "/bundle/windows/minimumWebview2Version".to_string(),
        };
        self.text(lines, TABLE, "minimum-webview2-version", &oldest);
        if self.get("/bundle/windows/allowDowngrades") == Some(&Value::Bool(false)) {
            lines.push(("allow-downgrades", "false".to_string()));
        }
    }

    /// A command that has no key.
    fn commands(&mut self) {
        let path = "/build/beforeBundleCommand";
        let command = match self.get(path) {
            Some(Value::String(command)) => command.clone(),
            Some(value) => {
                let script = value.get("script").and_then(Value::as_str);
                script.unwrap_or_default().to_string()
            }
            None => return,
        };
        let why = format!(
            "`shibac bundle` does not run `{}` between the build and the bundle",
            shown(&command)
        );
        self.left_out(path, &command, &why);
    }

    /// What Tauri's installer writes into the registry for links and files.
    fn links(&mut self) {
        let desktop = self.get("/plugins/deep-link/desktop");
        let all: Vec<&Value> = match desktop {
            Some(Value::Array(all)) => all.iter().collect(),
            Some(one) => vec![one],
            None => Vec::new(),
        };
        let schemes: Vec<String> = (all.iter())
            .filter_map(|one| one.get("schemes"))
            .flat_map(|schemes| match schemes {
                Value::Array(all) => all.iter().filter_map(Value::as_str).collect(),
                one => one.as_str().into_iter().collect::<Vec<_>>(),
            })
            .map(shown)
            .collect();
        if !schemes.is_empty() {
            let names: Vec<String> = schemes.iter().map(|one| format!("`{one}`")).collect();
            let keys: Vec<String> = (schemes.iter())
                .map(|one| format!("`Software\\Classes\\{one}`"))
                .collect();
            let text = format!(
                "the links {} are not given to the program: neither `Info.plist` \
                 (`CFBundleURLTypes`) nor the installer has them. If the installer replaces that \
                 of Tauri, its registry keys {} stay, also after the program is uninstalled",
                names.join(", "),
                keys.join(", ")
            );
            self.in_config(Kind::NotConverted, "deep-link", text);
        }
        if self.get("/bundle/fileAssociations").is_some() {
            let text =
                "`bundle.fileAssociations` is left out: the program is not the one for these \
                        files. If the installer replaces that of Tauri, its registry keys below \
                        `Software\\Classes` stay";
            self.in_config(Kind::NotConverted, "fileAssociations", text.to_string());
        }
    }

    /// `frontendDist` and `beforeBuildCommand`.
    fn front(&mut self) -> Option<Front> {
        let Value::String(dist) = self.get("/build/frontendDist")?.clone() else {
            let why = "it is a list of files, and `[bundle.front-end]` has one folder";
            self.left_out("/build/frontendDist", "frontendDist", why);
            return None;
        };
        if dist.contains("://") {
            return None;
        }
        let from = self.config.parent().unwrap_or(Path::new("")).to_path_buf();
        let known = |path: &Path| paths::known(path).filter(|path| path.is_relative());
        let Some(dir) = known(&from.join(&dist)) else {
            self.left_out("/build/frontendDist", &dist, "it is outside the project");
            return None;
        };
        let command = match self.get("/build/beforeBuildCommand") {
            Some(Value::String(command)) => Some((command.clone(), None)),
            Some(Value::Object(map)) => {
                let text = |key: &str| Some(map.get(key)?.as_str()?.to_string());
                text("script").map(|script| (script, text("cwd")))
            }
            _ => None,
        };
        let command = command.filter(|(command, _)| !command.trim().is_empty());
        let command = command.and_then(|(command, cwd)| {
            let dir = match cwd {
                Some(cwd) => known(&from.join(cwd))?,
                // Where the project of the front end is, as Tauri looks for it.
                None => (from.ancestors())
                    .find(|dir| self.source.join(dir).join("package.json").is_file())
                    .or(from.parent())
                    .unwrap_or(Path::new(""))
                    .to_path_buf(),
            };
            Some((command, dir))
        });
        Some(Front { dir, command })
    }
}
