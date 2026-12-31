//! What `tauri-build` puts into and beside a program: `[windows]` and `[resources]` of the new
//! `shiba.toml`, from the build script and `tauri.conf.json`.

mod installer;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;
use shiba_pkg::Resource;

pub use installer::Home;

use crate::cargo::CargoPackage;
use crate::plain::{Place, Setting, What};
use crate::{paths, shown, Finding, Kind};

/// What the build script says of the program.
#[derive(Debug, Clone, Default)]
pub struct Asked {
    pub is_tauri: bool,
    /// Whether the script could be read.
    pub is_read: bool,
    /// The calls of `tauri-build`, and the line of each.
    pub settings: Vec<(usize, Setting)>,
    /// The files that the linker takes as the manifest, and whether each is so only sometimes.
    pub inputs: Vec<(usize, Place, bool)>,
}

/// What a file of the new package is.
pub enum Content {
    /// The file of this path in the project.
    Copy(PathBuf),
    Text(String),
}

pub struct File {
    pub content: Content,
    /// From the new package's directory.
    pub place: PathBuf,
    /// Where it is named.
    pub by: (PathBuf, usize),
}

/// A line of `[resources]`.
struct Entry {
    from: String,
    to: String,
    /// The setting that it is from, and what that names.
    setting: &'static str,
    said: String,
    line: usize,
    /// What it names in the project, if that is outside the package's folder.
    outside: Option<PathBuf>,
    files: Vec<File>,
    /// Where the files go beside the program.
    places: Vec<String>,
}

/// What the new packages of a Cargo package get.
#[derive(Default)]
pub struct Bundle {
    names: Vec<(&'static str, String)>,
    /// The same as the project has them, also those that `[windows]` cannot have.
    texts: Vec<(&'static str, String)>,
    manifest: Option<String>,
    resources: Vec<Entry>,
    /// The configuration that they are from.
    config: PathBuf,
    installer: Option<installer::Installer>,
    /// Whether the program that a user starts is in another package.
    pub is_apart: bool,
    /// For the programs only.
    pub files: Vec<File>,
    /// For the library too, whose tests are programs.
    pub shared: Vec<File>,
}

impl Bundle {
    /// Leaves out what a build of these programs would refuse: a place of its own, and one for
    /// two files. Tells of the others that are from outside the package.
    pub fn settle(&mut self, programs: &[&str]) -> Vec<Finding> {
        let own = shiba_pkg::out::Own::new(programs.iter().copied());
        let mut found = Vec::new();
        // By place, the file; and whether it is a folder of one.
        let mut taken: BTreeMap<String, (Option<PathBuf>, String)> = BTreeMap::new();
        for entry in std::mem::take(&mut self.resources) {
            // For one of `externalBin` any of its files stands for all.
            let source = |at: usize| match &(entry.files.get(at)).or(entry.files.first())?.content {
                Content::Copy(path) => Some(path.clone()),
                Content::Text(_) => None,
            };
            let mut why = None;
            let mut new = Vec::new();
            for (at, place) in entry.places.iter().enumerate() {
                why = why.or_else(|| own.fault(&shown(place)));
                let key = place.to_lowercase();
                let mut above: Vec<&str> =
                    key.match_indices('/').map(|(at, _)| &key[..at]).collect();
                above.push(&key);
                for (nth, part) in above.iter().enumerate() {
                    let is_file = nth + 1 == above.len();
                    let own = source(at).filter(|_| is_file);
                    let other = taken.get(*part).filter(|(old, _)| *old != own);
                    if let Some((_, name)) = other {
                        why = why.or_else(|| {
                            let (one, two) = (shown(place), shown(name));
                            Some(format!(
                                "`{one}` and `{two}` would be in each other's place"
                            ))
                        });
                    }
                    new.push(((*part).to_string(), (own, place.clone())));
                }
            }
            if let Some(why) = why {
                let text = format!(
                    "`{}` of `{}` is not put beside the program: {}",
                    shown(&entry.said),
                    entry.setting,
                    why
                );
                found.push(Finding::new(
                    Kind::NotConverted,
                    &self.config,
                    entry.line,
                    text,
                ));
                continue;
            }
            if let Some(path) = &entry.outside {
                let text = outside(&format!("`{}`", entry.setting), path, entry.files.len());
                found.push(Finding::new(Kind::Check, &self.config, entry.line, text));
            }
            for (key, value) in new {
                taken.entry(key).or_insert(value);
            }
            self.resources.push(entry);
        }
        found
    }

    pub fn has_installer(&self) -> bool {
        self.installer.is_some()
    }

    /// The files that go with `[resources]`.
    pub fn brought(&self) -> impl Iterator<Item = &File> {
        self.resources.iter().flat_map(|entry| &entry.files)
    }

    /// The tables for the package of the programs, `home`, or for another with programs of its
    /// own.
    pub fn tables(&self, home: Option<&Home>, findings: &mut Vec<Finding>) -> String {
        let is_main = home.is_some();
        let line = |key: &str, value: &str| format!("{key} = {}\n", quoted(value));
        let mut text = if is_main {
            "\n[windows]\n"
        } else {
            "\n[windows] # for the test programs\n"
        }
        .to_string();
        if let Some(manifest) = &self.manifest {
            text.push_str(&line("manifest", manifest));
        }
        if !is_main {
            return text;
        }
        for (key, value) in &self.names {
            text.push_str(&line(key, value));
        }
        if !self.resources.is_empty() {
            text.push_str("\n[resources]\n");
        }
        for entry in &self.resources {
            text.push_str(&line(&quoted(&entry.from), &entry.to));
        }
        let installer = self.installer.as_ref().filter(|_| !self.is_apart);
        if let (Some(home), Some(installer)) = (home, installer) {
            match installer.tables(home, &text) {
                Ok(more) => text.push_str(&more),
                Err(finding) => findings.push(*finding),
            }
        }
        text
    }
}

fn outside(setting: &str, path: &Path, count: usize) -> String {
    let path = match shown(&paths::slashed(path)) {
        path if path.is_empty() => "the project's own folder".to_string(),
        path => format!("`{path}`"),
    };
    let what = match count {
        1 => "a file".to_string(),
        _ => format!("{count} files"),
    };
    format!(
        "{setting} names {path}, which is outside the folder of the package: {what} from there \
         came into the new project, so read it before you share it"
    )
}

fn quoted(text: &str) -> String {
    toml::Value::String(text.to_string()).to_string()
}

/// What becomes of what `package` asks for.
pub fn read(source: &Path, package: &CargoPackage, findings: &mut Vec<Finding>) -> Option<Bundle> {
    let asked = package.asked.as_ref()?;
    let mut work = Work {
        source,
        package,
        script: package.script.clone().unwrap_or_default(),
        config: PathBuf::new(),
        text: String::new(),
        json: Value::Null,
        bundle: Bundle::default(),
        findings,
    };
    work.manifest(asked);
    if asked.is_tauri && work.open(asked) {
        work.icon(asked);
        work.names();
        work.resources();
        work.programs();
        work.installer();
        work.left();
    }
    Some(work.bundle)
}

struct Work<'a> {
    source: &'a Path,
    package: &'a CargoPackage,
    script: PathBuf,
    /// The configuration: its path, text and value.
    config: PathBuf,
    text: String,
    json: Value,
    bundle: Bundle,
    findings: &'a mut Vec<Finding>,
}

/// What is at a path that a setting names.
enum There {
    File,
    /// The files in it, from it, and whether some are left out.
    Folder(Vec<PathBuf>, bool),
}

/// More files than this are not for a program to bring along.
const MOST_FILES: usize = 100_000;

impl Work<'_> {
    fn in_script(&mut self, kind: Kind, line: usize, text: String) {
        let script = self.script.clone();
        self.findings.push(Finding::new(kind, &script, line, text));
    }

    /// Of the setting `value` in the configuration.
    fn in_config(&mut self, kind: Kind, value: &str, text: String) {
        let config = self.config.clone();
        let line = self.line(value);
        self.findings.push(Finding::new(kind, &config, line, text));
    }

    /// The line that has the text `value`, or 0.
    fn line(&self, value: &str) -> usize {
        let value = Value::String(value.to_string()).to_string();
        self.text
            .find(&value)
            .map_or(0, |at| self.text[..at].matches('\n').count() + 1)
    }

    /// The place in the new package of the project's `path`: what is outside the Cargo package
    /// goes where Tauri puts it.
    fn own(&self, path: &Path) -> PathBuf {
        relpath(&paths::relative(&self.package.dir, path))
    }

    /// What is at `path`, which is from `from`, and its path in the project; or why it cannot
    /// be copied.
    fn find(&self, from: &Path, path: &str) -> Result<(PathBuf, There), String> {
        let place = paths::known(&from.join(path))
            .filter(|place| place.is_relative())
            .ok_or("it is outside the project")?;
        if place.starts_with("..") {
            let why = "it is in a directory of `--with`, and only what is in the project is copied";
            return Err(why.to_string());
        }
        let mut whole = self.source.to_path_buf();
        for part in &place {
            whole.push(part);
            if part.to_string_lossy().starts_with('.') {
                return Err("it is hidden".to_string());
            }
            match std::fs::symlink_metadata(&whole) {
                Ok(kind) if kind.is_symlink() => return Err("it is behind a link".to_string()),
                Ok(kind) if kind.is_dir() && is_built(&whole) => {
                    return Err("a build makes it".to_string());
                }
                Ok(_) => {}
                Err(_) => return Err("it is not in the project".to_string()),
            }
        }
        if whole.is_file() {
            return Ok((place, There::File));
        }
        if !whole.is_dir() {
            return Err("it is no regular file".to_string());
        }
        let (mut files, mut is_cut) = (Vec::new(), false);
        let mut pending = vec![whole.clone()];
        while let Some(dir) = pending.pop() {
            let entries = std::fs::read_dir(&dir).map_err(|why| why.to_string())?;
            for entry in entries.flatten() {
                let path = entry.path();
                let kind = entry.file_type().map_err(|why| why.to_string())?;
                let name = entry.file_name();
                let is_name = name.to_str().is_some_and(Resource::is_name);
                if name.to_string_lossy().starts_with('.')
                    || !(kind.is_dir() || kind.is_file())
                    || !is_name
                    || kind.is_dir() && is_built(&path)
                {
                    is_cut = true;
                } else if kind.is_dir() {
                    pending.push(path);
                } else if let Ok(below) = path.strip_prefix(&whole) {
                    files.push(below.to_path_buf());
                }
            }
            if files.len() + pending.len() > MOST_FILES {
                return Err("it has too many files".to_string());
            }
        }
        files.sort();
        Ok((place, There::Folder(files, is_cut)))
    }

    /// Tells that `path`, which `by` names, is not in the package's folder.
    fn tell_outside(&mut self, setting: &str, path: &Path, (file, line): (PathBuf, usize)) {
        if !path.starts_with(&self.package.dir) {
            let text = outside(setting, path, 1);
            self.findings
                .push(Finding::new(Kind::Check, &file, line, text));
        }
    }

    /// Takes the one file `path` along, for a key of `[windows]`.
    fn file(&mut self, from: &Path, path: &str) -> Result<(String, PathBuf), String> {
        let (path, there) = self.find(from, path)?;
        if !matches!(there, There::File) {
            return Err("it is no file".to_string());
        }
        let own = paths::slashed(&self.own(&path));
        source(&own, false)?;
        Ok((own, path))
    }

    fn manifest(&mut self, asked: &Asked) {
        let package = self.package.dir.clone();
        let beside = self.script.parent().unwrap_or(Path::new("")).to_path_buf();
        let mut found = None;
        let mut without = None;
        let mut is_odd = false;
        for (line, setting) in &asked.settings {
            match (setting.name.as_str(), &setting.first) {
                ("new_without_app_manifest", _) => without = Some(*line),
                ("app_manifest", Some(What::Own) | None) => {}
                ("app_manifest", Some(what)) => {
                    is_odd = setting.is_odd;
                    found = Some((*line, what.clone()));
                }
                _ => {}
            }
        }
        // The linker's is there beside that of the crate.
        for (line, place, odd) in &asked.inputs {
            is_odd = *odd;
            let (from, path) = match place {
                Place::Package(path) => (&package, path),
                // The linker runs there.
                Place::Linker(path) => (&self.package.workspace.clone(), path),
            };
            self.manifest_file(*line, from, path);
        }
        if !asked.inputs.is_empty() {
            found = None;
            without = None;
        }
        let line = asked.inputs.last().map(|(line, ..)| *line);
        let line = line.or(found.as_ref().map(|(line, _)| *line));
        match found {
            Some((line, What::Included(path))) => self.manifest_file(line, &beside, &path),
            Some((line, What::Text(text)))
                if shiba_pkg::check_manifest(text.as_bytes()).is_err() =>
            {
                let text =
                    "the text of the manifest is none: a Windows program gets the default one";
                self.in_script(Kind::NotConverted, line, text.to_string());
            }
            Some((_, What::Text(text))) => {
                let name = "windows-app-manifest.xml";
                self.bundle.manifest = Some(name.to_string());
                self.bundle.shared.push(File {
                    content: Content::Text(text),
                    place: PathBuf::from(name),
                    by: (self.script.clone(), line.unwrap_or(0)),
                });
            }
            Some((line, _)) => self.in_script(
                Kind::NotConverted,
                line,
                "the manifest is made when the script runs, so a Windows program gets the \
                 default one: write it to a file and name that in `[windows]`"
                    .to_string(),
            ),
            None => {
                if let Some(line) = without {
                    self.in_script(
                        Kind::Check,
                        line,
                        "`new_without_app_manifest`: a Windows program gets the default manifest, \
                         as shiba builds none without one"
                            .to_string(),
                    );
                }
            }
        }
        if let Some(line) = line.filter(|_| is_odd && self.bundle.manifest.is_some()) {
            let text = "the manifest is under a condition here, and in `[windows]` it is not";
            self.in_script(Kind::Check, line, text.to_string());
        }
        if asked.is_tauri && !asked.is_read {
            let text = "what the build script says of the icon and the manifest of a Windows \
                        program is not read";
            self.in_script(Kind::NotConverted, 0, text.to_string());
        }
    }

    fn manifest_file(&mut self, line: usize, from: &Path, path: &str) {
        let found = self.file(from, path).and_then(|(own, path)| {
            let bytes = shiba_pkg::files::read(self.source.join(&path));
            let bytes = bytes.map_err(|why| why.to_string())?;
            let text = recoded(&bytes)?;
            let taken = text.as_ref().map_or(&*bytes, |text| text.as_bytes());
            shiba_pkg::check_manifest(taken).map_err(|why| format!("it {why}"))?;
            self.tell_outside("the build script", &path, (self.script.clone(), line));
            Ok((own, text.map_or(Content::Copy(path), Content::Text)))
        });
        match found {
            Ok((own, content)) => {
                self.bundle.shared.push(File {
                    content,
                    place: PathBuf::from(&own),
                    by: (self.script.clone(), line),
                });
                self.bundle.manifest = Some(own);
            }
            Err(why) => self.in_script(
                Kind::NotConverted,
                line,
                format!(
                    "the manifest `{}` is left out: {why}; a Windows program gets the default one",
                    shown(path)
                ),
            ),
        }
    }

    /// Reads the configuration, if there is one that can be read.
    fn open(&mut self, asked: &Asked) -> bool {
        let mut config = PathBuf::from("tauri.conf.json");
        for (line, setting) in &asked.settings {
            if setting.name != "config_path" {
                continue;
            }
            // Only the directory counts.
            if let Some(What::Text(path) | What::Home(path)) = &setting.first {
                config = Path::new(path).with_file_name("tauri.conf.json");
            } else {
                let text = "the path of the configuration is made when the script runs: \
                            `tauri.conf.json` is read";
                self.in_script(Kind::Check, *line, text.to_string());
            }
        }
        let place = paths::known(&self.package.dir.join(&config))
            .filter(|place| paths::inside(self.source, place))
            .unwrap_or_default();
        let text = shiba_pkg::files::read_to_string(self.source.join(&place));
        let json = text
            .as_ref()
            .ok()
            .and_then(|text| serde_json::from_str(text).ok());
        let (Ok(text), Some(json)) = (text, json) else {
            let text = format!(
                "there is no `{}` of plain JSON: `[windows]` has no icon and no names, and \
                 `[resources]` is not written",
                shown(&paths::slashed(&config))
            );
            self.in_script(Kind::NotConverted, 0, text);
            return false;
        };
        let dir = place.parent().unwrap_or(Path::new("")).to_path_buf();
        for system in ["windows", "macos", "linux"] {
            for name in [
                format!("tauri.{system}.conf.json"),
                format!("tauri.{system}.conf.json5"),
                format!("Tauri.{system}.toml"),
            ] {
                let file = dir.join(&name);
                if std::fs::symlink_metadata(self.source.join(&file)).is_ok() {
                    let text = format!(
                        "`{name}` is not read: what it changes in `bundle`, the names and the \
                         version is not in `[windows]` and `[resources]`"
                    );
                    self.findings
                        .push(Finding::new(Kind::NotConverted, &file, 0, text));
                }
            }
        }
        self.bundle.config.clone_from(&place);
        (self.config, self.text, self.json) = (place, text, json);
        true
    }

    fn get(&self, path: &str) -> Option<&Value> {
        self.json.pointer(path).filter(|value| !value.is_null())
    }

    fn string(&self, path: &str) -> Option<String> {
        self.get(path)?.as_str().map(str::to_string)
    }

    fn icon(&mut self, asked: &Asked) {
        let mut from = self.config.parent().unwrap_or(Path::new("")).to_path_buf();
        let list = self.get("/bundle/icon").and_then(Value::as_array);
        let icons = list.into_iter().flatten().filter_map(Value::as_str);
        let named = icons.filter(|icon| ends(icon, "ico")).map(str::to_string);
        let mut icon = named.into_iter().next();
        let mut line = None;
        for (at, setting) in &asked.settings {
            if setting.name != "window_icon_path" {
                continue;
            }
            if let Some(What::Text(path) | What::Home(path)) = &setting.first {
                icon = Some(path.clone());
                from.clone_from(&self.package.dir);
                line = Some(*at);
                if setting.is_odd {
                    let text = "the icon is under a condition here, and in `[windows]` it is not";
                    self.in_script(Kind::Check, *at, text.to_string());
                }
            } else {
                let text = "the path of the icon is made when the script runs: `[windows]` has \
                            that of the configuration";
                self.in_script(Kind::Check, *at, text.to_string());
            }
        }
        let icon = icon.unwrap_or_else(|| "icons/icon.ico".to_string());
        let found = self.file(&from, &icon).and_then(|(own, path)| {
            let bytes = shiba_pkg::files::read(self.source.join(&path));
            shiba_pkg::check_icon(&bytes.map_err(|why| why.to_string())?)
                .map_err(|why| format!("it {why}"))?;
            Ok((own, path))
        });
        match found {
            Ok((own, path)) => {
                let by = match line {
                    Some(line) => (self.script.clone(), line),
                    None => (self.config.clone(), self.line(&icon)),
                };
                let setting = line.map_or("`bundle.icon`", |_| "the build script");
                self.tell_outside(setting, &path, by.clone());
                self.bundle.files.push(File {
                    content: Content::Copy(path),
                    place: PathBuf::from(&own),
                    by,
                });
                self.bundle.names.push(("icon", own));
            }
            Err(why) => {
                let text = format!(
                    "a Windows program gets no icon, as `{}` is left out: {why}",
                    shown(&icon)
                );
                self.in_config(Kind::NotConverted, &icon, text);
            }
        }
    }

    /// The version block, as `tauri-build` fills it.
    fn names(&mut self) {
        let name = self.string("/productName");
        let name = name.unwrap_or_else(|| self.package.name.clone());
        let company = self.string("/bundle/publisher").or_else(|| {
            let identifier = self.string("/identifier")?;
            let second = identifier.split('.').nth(1).map(str::to_string);
            Some(second.unwrap_or(identifier))
        });
        let copyright = self.string("/bundle/copyright");
        for (key, text) in [
            ("product-name", Some(name.clone())),
            ("file-description", Some(name)),
            ("company-name", company),
            ("copyright", copyright),
        ] {
            let Some(text) = text else {
                continue;
            };
            self.bundle.texts.push((key, text.clone()));
            match shiba_pkg::check_text(&text) {
                Ok(()) => self.bundle.names.push((key, text)),
                Err(why) => {
                    let said = format!("`{key}` of `[windows]` is left out: its text {why}");
                    self.in_config(Kind::NotConverted, &text, said);
                }
            }
        }

        let numbers = self.package.version.split(['.', '-', '+']).take(3);
        if numbers
            .filter_map(|one| one.parse::<u64>().ok())
            .any(|one| one > 65535)
        {
            let manifest = self.package.dir.join("Cargo.toml");
            let text = format!(
                "a number in the version `{}` is above 65535: a Windows program has \
                 the whole version as text, and 65535 in its place as a number",
                shown(&self.package.version)
            );
            self.findings
                .push(Finding::new(Kind::Check, &manifest, 0, text));
        }
        let Some(said) = self.string("/version") else {
            return;
        };
        let version = if ends(&said, "json") {
            let from = self.config.parent().unwrap_or(Path::new(""));
            let place = paths::known(&from.join(&said));
            let place = place.filter(|place| paths::inside(self.source, place));
            place
                .and_then(|place| shiba_pkg::files::read_to_string(self.source.join(place)).ok())
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .and_then(|json| Some(json.get("version")?.as_str()?.to_string()))
        } else {
            Some(said.clone())
        };
        if version.as_ref() != Some(&self.package.version) {
            let text = format!(
                "the version of the file on Windows is `{}`, that of the package, not `{}`",
                shown(&self.package.version),
                shown(&version.unwrap_or(said.clone()))
            );
            self.in_config(Kind::Check, &said, text);
        }
    }

    /// `bundle.resources`: Tauri has a list, and a map with other places.
    fn resources(&mut self) {
        let all: Vec<(String, Option<String>)> = match self.get("/bundle/resources") {
            Some(Value::Array(list)) => (list.iter().filter_map(Value::as_str))
                .map(|from| (from.to_string(), None))
                .collect(),
            Some(Value::Object(map)) => (map.iter())
                .filter_map(|(from, to)| Some((from.clone(), Some(to.as_str()?.to_string()))))
                .collect(),
            _ => return,
        };
        for (from, to) in all {
            if let Err(why) = self.resource(&from, to.as_deref()) {
                let text = format!(
                    "`{}` of `bundle.resources` is not put beside the program: {why}",
                    shown(&from)
                );
                self.in_config(Kind::NotConverted, &from, text);
            }
        }
    }

    fn resource(&mut self, from: &str, to: Option<&str>) -> Result<(), String> {
        const SETTING: &str = "bundle.resources";
        let dir = self.package.dir.clone();
        if !from.contains('*') {
            let (path, there) = self.find(&dir, from)?;
            let own = self.own(&path);
            let place = relpath(to.unwrap_or(from));
            return match there {
                There::File => {
                    let place = if place.as_os_str().is_empty() {
                        path.file_name().unwrap_or_default().into()
                    } else {
                        place
                    };
                    let line = entry(&own, "", &place, false)?;
                    let places = vec![paths::slashed(&place)];
                    self.push(
                        SETTING,
                        from,
                        &path,
                        line,
                        vec![(path.clone(), own)],
                        places,
                    );
                    Ok(())
                }
                // Tauri skips one that is empty.
                There::Folder(files, is_cut) if files.is_empty() => {
                    self.cut(from, is_cut);
                    Ok(())
                }
                There::Folder(files, is_cut) => {
                    let line = entry(&own, "", &place, false)?;
                    let places = files.iter().map(|file| paths::slashed(&place.join(file)));
                    let places = places.collect();
                    let files = files.iter().map(|file| (path.join(file), own.join(file)));
                    self.push(SETTING, from, &path, line, files.collect(), places);
                    self.cut(from, is_cut);
                    Ok(())
                }
            };
        }
        if from.contains(['?', '[', ']']) {
            return Err("a pattern of `[resources]` has only `*`".to_string());
        }
        let parts: Vec<&str> = from.split('/').filter(|part| *part != ".").collect();
        let fixed = parts.iter().take_while(|part| !part.contains('*')).count();
        let (base, pattern) = parts.split_at(fixed);
        let base = base.join("/");
        // From the root of the file system, or `known` would take it as the package itself.
        if from.starts_with('/') {
            return Err("it is outside the project".to_string());
        }
        let (path, there) = self.find(&dir, &base)?;
        let There::Folder(files, is_cut) = there else {
            return Err("it matches no file".to_string());
        };
        let is_it = |file: &&PathBuf| {
            let names: Vec<_> = file.iter().map(|part| part.to_string_lossy()).collect();
            let names: Vec<&str> = names.iter().map(|name| &**name).collect();
            // Alone at the end it is folders only.
            pattern.last() != Some(&"**") && matches(&names, pattern)
        };
        let files: Vec<PathBuf> = files.iter().filter(is_it).cloned().collect();
        if files.is_empty() {
            return Err("it matches no file".to_string());
        }
        let own = self.own(&path);
        let whole: Vec<(PathBuf, PathBuf)> = (files.iter())
            .map(|file| (path.join(file), own.join(file)))
            .collect();
        // All of a map's go into one folder, whatever folder they are in.
        if let Some(to) = to.filter(|_| pattern.len() > 1) {
            let mut lines = Vec::new();
            for (_, own) in &whole {
                let place = relpath(to).join(own.file_name().unwrap_or_default());
                lines.push((entry(own, "", &place, false)?, paths::slashed(&place)));
            }
            for ((line, place), file) in lines.into_iter().zip(whole) {
                let path = file.0.clone();
                self.push(SETTING, from, &path, line, vec![file], vec![place]);
            }
            let text = format!(
                "`{}` of `bundle.resources` puts files of several folders into one: \
                 `[resources]` names each that is there now, so name a new one too",
                shown(from)
            );
            self.in_config(Kind::Check, from, text);
        } else {
            let place = relpath(to.unwrap_or(&base));
            let line = entry(&own, &pattern.join("/"), &place, true)?;
            let places = files.iter().map(|file| paths::slashed(&place.join(file)));
            self.push(SETTING, from, &path, line, whole, places.collect());
        }
        self.cut(from, is_cut);
        Ok(())
    }

    /// Adds a line to `[resources]` with its files, which are of the project and of the package.
    fn push(
        &mut self,
        setting: &'static str,
        said: &str,
        path: &Path,
        (from, to): (String, String),
        files: Vec<(PathBuf, PathBuf)>,
        places: Vec<String>,
    ) {
        let line = self.line(said);
        let files = files.into_iter().map(|(path, place)| File {
            content: Content::Copy(path),
            place,
            by: (self.config.clone(), line),
        });
        let files = files.collect();
        self.bundle.resources.push(Entry {
            from,
            to,
            setting,
            said: said.to_string(),
            line,
            outside: (!path.starts_with(&self.package.dir)).then(|| path.to_path_buf()),
            files,
            places,
        });
    }

    fn cut(&mut self, from: &str, is_cut: bool) {
        if is_cut {
            let text = format!(
                "not copied from `{}` of `bundle.resources`: what is hidden, a link, no regular \
                 file or made by a build, or has a name that not every system can have",
                shown(from)
            );
            self.in_config(Kind::NotConverted, from, text);
        }
    }

    /// `bundle.externalBin`: programs with the target in their name, which goes.
    fn programs(&mut self) {
        let list = self.get("/bundle/externalBin");
        let list = list.or_else(|| self.get("/bundle/external-bin"));
        let list: Vec<String> = (list.and_then(Value::as_array).into_iter().flatten())
            .filter_map(|one| one.as_str().map(str::to_string))
            .collect();
        for from in list {
            if let Err(why) = self.program(&from) {
                let text = format!(
                    "`{}` of `bundle.externalBin` is not put beside the program: {why}",
                    shown(&from)
                );
                self.in_config(Kind::NotConverted, &from, text);
            }
        }
    }

    fn program(&mut self, from: &str) -> Result<(), String> {
        let (dir, name) = from.rsplit_once('/').unwrap_or((".", from));
        if from.starts_with('/') {
            return Err("it is outside the project".to_string());
        }
        let (path, there) = self.find(&self.package.dir.clone(), dir)?;
        let There::Folder(files, _) = there else {
            return Err("it is not in the project".to_string());
        };
        let is_it = |file: &&PathBuf| {
            let file = file.to_str().unwrap_or_default();
            let triple = file
                .strip_prefix(name)
                .and_then(|rest| rest.strip_prefix('-'));
            let triple = triple.map(|rest| rest.strip_suffix(".exe").unwrap_or(rest));
            triple.is_some_and(|triple| {
                let plain = |ch: char| ch.is_ascii_alphanumeric() || "-_.".contains(ch);
                triple.matches('-').count() >= 2 && triple.chars().all(plain)
            })
        };
        let files: Vec<PathBuf> = files.iter().filter(is_it).cloned().collect();
        if files.is_empty() {
            return Err(format!(
                "the project has no `{}-<target>`",
                shown(&paths::slashed(&path.join(name)))
            ));
        }
        let own = self.own(&path);
        let base = paths::slashed(&own.join(name));
        source(&base, false)?;
        target(name)?;
        let (from_text, to) = (
            format!("{base}-{{target}}{{exe}}"),
            format!("{name}{{exe}}"),
        );
        source(&from_text, true)?;
        target(&to)?;
        let files: Vec<_> = (files.iter())
            .map(|file| (path.join(file), own.join(file)))
            .collect();
        // Both, as the target is not known.
        let places = vec![name.to_string(), format!("{name}.exe")];
        let path = path.join(name);
        let line = (from_text, to);
        self.push("bundle.externalBin", from, &path, line, files, places);
        Ok(())
    }

    /// What `tauri build` does and `shibac bundle` does not.
    fn left(&mut self) {
        // The part for an installer tells of its own.
        const TAKEN: [&str; 33] = [
            "active",
            "category",
            "copyright",
            "externalBin",
            "external-bin",
            "fileAssociations",
            "homepage",
            "icon",
            "iOS",
            "android",
            "linux",
            "macOS.entitlements",
            "macOS.hardenedRuntime",
            "macOS.infoPlist",
            "macOS.minimumSystemVersion",
            "macOS.signingIdentity",
            "publisher",
            "resources",
            "targets",
            "windows.allowDowngrades",
            "windows.minimumWebview2Version",
            "windows.webviewInstallMode",
            "windows.webviewInstallMode.silent",
            "windows.webviewInstallMode.type",
            "windows.wix",
            "windows.nsis.installMode",
            "windows.nsis.installerHooks",
            "windows.nsis.installerIcon",
            "windows.nsis.languages",
            "windows.nsis.minimumWebview2Version",
            "windows.nsis.startMenuFolder",
            "createUpdaterArtifacts",
            "useLocalToolsDir",
        ];
        if self.bundle.installer.is_none() {
            return;
        }
        let mut left = Vec::new();
        if let Some(Value::Object(bundle)) = self.get("/bundle") {
            for (key, value) in bundle.iter().filter(|(_, value)| !value.is_null()) {
                leaves(key, value, &mut left);
            }
        }
        left.retain(|one| {
            let rest = |taken: &str| one.strip_prefix(taken).map(str::to_string);
            let mut all = TAKEN.iter().filter_map(|taken| rest(taken));
            !all.any(|rest| rest.is_empty() || rest.starts_with('.'))
        });
        let names = |all: &[String]| {
            let all: Vec<String> = all.iter().map(|one| format!("`{}`", shown(one))).collect();
            all.join(", ")
        };
        let mut other = self.targets();
        other.retain(|name| shiba_pkg::bundle::Target::of(name).is_none());
        let mut text =
            "`shibac bundle` makes the installers of `[bundle]`; it does not".to_string();
        if !other.is_empty() {
            text.push_str(&format!(" make {},", names(&other)));
        }
        let is_updated = self.get("/plugins/updater").is_some()
            || (self.get("/bundle/createUpdaterArtifacts"))
                .is_some_and(|value| *value != Value::Bool(false));
        if is_updated {
            text.push_str(" make the files of the updater,");
        }
        text.push_str(" notarize or sign for Windows");
        if !left.is_empty() {
            text.push_str(&format!("; without a counterpart: {}", names(&left)));
        }
        self.in_config(Kind::NotConverted, "bundle", text);
    }
}

/// The settings in `value`, each with its path; not deeper than `windows.nsis.template`.
fn leaves(path: &str, value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(map) if path.matches('.').count() < 2 => {
            for (key, value) in map.iter().filter(|(_, value)| !value.is_null()) {
                leaves(&format!("{path}.{key}"), value, found);
            }
        }
        _ => found.push(path.to_string()),
    }
}

fn ends(path: &str, end: &str) -> bool {
    Path::new(path).extension().is_some_and(|is| is == end)
}

const BRACES: &str = "`[resources]` keeps no name with braces";

/// The key and the value of a line of `[resources]`, whose names have to be plain on every
/// system.
fn entry(
    own: &Path,
    pattern: &str,
    place: &Path,
    is_folder: bool,
) -> Result<(String, String), String> {
    let mut from = paths::slashed(own);
    source(&from, false)?;
    if !pattern.is_empty() {
        if !from.is_empty() {
            from.push('/');
        }
        from.push_str(pattern);
    }
    let mut to = paths::slashed(place);
    if to.contains(['{', '}']) {
        return Err(BRACES.to_string());
    }
    if is_folder && !to.is_empty() {
        to.push('/');
    }
    source(&from, !pattern.is_empty())?;
    target(&to)?;
    Ok((from, to))
}

/// Whether what is in the folder `whole` is made by a build of cargo.
fn is_built(whole: &Path) -> bool {
    whole.join(".rustc_info.json").exists()
        || whole.file_name().is_some_and(|name| name == "target")
            && whole.with_file_name("Cargo.toml").exists()
}

/// The text of a manifest file, if it is not UTF-8 as shiba takes it.
fn recoded(bytes: &[u8]) -> Result<Option<String>, String> {
    let of: fn([u8; 2]) -> u16 = match bytes {
        [0xff, 0xfe, 0, 0, ..] | [0, 0, 0xfe, 0xff, ..] => {
            return Err("it is UTF-32, which Windows does not read".to_string())
        }
        [0xff, 0xfe, ..] => u16::from_le_bytes,
        [0xfe, 0xff, ..] => u16::from_be_bytes,
        // UTF-16 without a mark has these, and so does no XML.
        _ if bytes.contains(&0) => {
            return Err("it has a zero byte, as UTF-16 without a byte order mark".to_string())
        }
        _ if std::str::from_utf8(bytes).is_ok() => return Ok(None),
        _ => return Err("it is neither UTF-8 nor UTF-16".to_string()),
    };
    if !bytes.len().is_multiple_of(2) {
        return Err("it is UTF-16 with half a character at the end".to_string());
    }
    let pairs = bytes[2..].chunks_exact(2);
    let units: Vec<u16> = pairs.map(|pair| of([pair[0], pair[1]])).collect();
    let text = String::from_utf16(&units);
    let text = text.map_err(|_| "it is not right UTF-16".to_string())?;
    if text.contains('\0') {
        return Err("it has a zero character".to_string());
    }
    // What it says of itself is no longer so.
    let Some(end) = text.find("?>").filter(|_| text.starts_with("<?xml")) else {
        return Ok(Some(text));
    };
    let Some(at) = text[..end].find("encoding") else {
        return Ok(Some(text));
    };
    // `encoding = "utf-16"`: from the first quote to the next of its kind.
    let from = at + "encoding".len();
    let value = text[from..end].find(['"', '\'']).and_then(|gap| {
        let value = from + gap;
        let long = text[value + 1..end].find(&text[value..=value])?;
        (text[from..value].trim() == "=").then_some((value, long))
    });
    let Some((value, long)) = value else {
        return Err("its first line does not say its encoding as XML does".to_string());
    };
    let (before, after) = (&text[..=value], &text[value + 1 + long..]);
    Ok(Some(format!("{before}UTF-8{after}")))
}

/// Whether `from` can be a key of `[resources]` for every target; it is a pattern or has
/// `{target}` only if `is_pattern`.
fn source(from: &str, is_pattern: bool) -> Result<(), String> {
    if !is_pattern && from.contains(['{', '}', '*']) {
        return Err("a name with braces or `*` stands for others in `[resources]`".to_string());
    }
    for exe in ["", ".exe"] {
        Resource::source(from, "t", exe)?;
    }
    Ok(())
}

fn target(to: &str) -> Result<(), String> {
    for exe in ["", ".exe"] {
        Resource::place(to, "t", exe)?;
    }
    Ok(())
}

/// The place that Tauri gives a path: no name in it leads up.
fn relpath(path: &str) -> PathBuf {
    let mut place = PathBuf::new();
    for part in Path::new(path).components() {
        match part {
            Component::Prefix(_) | Component::CurDir => {}
            Component::RootDir => place.push("_root_"),
            Component::ParentDir => place.push("_up_"),
            Component::Normal(name) => place.push(name),
        }
    }
    place
}

/// Whether the path `names` is `pattern`, where `**` is any folders.
fn matches(names: &[&str], pattern: &[&str]) -> bool {
    match (pattern.split_first(), names.split_first()) {
        (None, first) => first.is_none(),
        (Some((&"**", rest)), first) => {
            matches(names, rest) || first.is_some_and(|(_, names)| matches(names, pattern))
        }
        (Some(_), None) => false,
        (Some((part, rest)), Some((name, names))) => is_name(name, part) && matches(names, rest),
    }
}

/// Whether `name` is `pattern`, where `*` is any text.
fn is_name(name: &str, pattern: &str) -> bool {
    match pattern.split_once('*') {
        None => name == pattern,
        Some((start, rest)) => name.strip_prefix(start).is_some_and(|name| {
            (0..=name.len())
                .filter(|at| name.is_char_boundary(*at))
                .any(|at| is_name(&name[at..], rest))
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{matches, recoded, relpath};
    use std::path::PathBuf;

    #[test]
    fn a_place_never_leads_up() {
        for (path, place) in [
            ("a/b", "a/b"),
            ("./a/", "a"),
            ("../../a", "_up_/_up_/a"),
            ("a/../b", "a/_up_/b"),
            ("", ""),
        ] {
            assert_eq!(relpath(path), PathBuf::from(place), "{path}");
        }
        #[cfg(unix)]
        assert_eq!(relpath("/a"), PathBuf::from("_root_/a"));
    }

    #[test]
    fn a_pattern_is_that_of_tauri() {
        for (path, pattern, is_it) in [
            ("a/b.png", "**/*", true),
            ("b.png", "**/*.png", true),
            ("a/b.png", "*.png", false),
            ("a/b/c", "a/*/c", true),
            ("a/c", "a/**/c", true),
            ("abcab", "a*b*b", true),
            ("ab", "a*b*b", false),
        ] {
            let names: Vec<&str> = path.split('/').collect();
            let parts: Vec<&str> = pattern.split('/').collect();
            assert_eq!(matches(&names, &parts), is_it, "{path} {pattern}");
        }
    }

    #[test]
    fn a_manifest_is_right_or_refused() {
        let little = |text: &str| -> Vec<u8> {
            let units = std::iter::once(0xfeff).chain(text.encode_utf16());
            units.flat_map(u16::to_le_bytes).collect()
        };
        for (head, new) in [
            (
                "version=\"1.0\" encoding=\"utf-16le\"",
                "version=\"1.0\" encoding=\"UTF-8\"",
            ),
            (
                "encoding='ucs-2' standalone='yes'",
                "encoding='UTF-8' standalone='yes'",
            ),
            ("encoding = \"\"", "encoding = \"UTF-8\""),
            ("version='1.0'", "version='1.0'"),
        ] {
            let text = recoded(&little(&format!(
                "<?xml {head}?><a b='UTF-16'>\u{1f600}</a>"
            )));
            let new = format!("<?xml {new}?><a b='UTF-16'>\u{1f600}</a>");
            assert_eq!(text, Ok(Some(new)));
        }
        assert_eq!(recoded("<a>\u{e9}</a>".as_bytes()), Ok(None));

        let whole = little("<a/>");
        let cut = whole[..whole.len() - 1].to_vec();
        let half = [&whole[..], &[0x3d, 0xd8]].concat();
        let long: Vec<u8> = std::iter::once('\u{feff}')
            .chain("<a/>".chars())
            .flat_map(|ch| u32::from(ch).to_le_bytes())
            .collect();
        let long_big: Vec<u8> = long
            .chunks(4)
            .flat_map(|four| four.iter().rev().copied())
            .collect();
        let odd = little("<?xml encoding\u{e9}utf-16?><a/>");
        for (bytes, why) in [
            (whole[2..].to_vec(), "zero byte"),
            (b"<a>\0</a>".to_vec(), "zero byte"),
            (little("<a>\0</a>"), "zero character"),
            (cut, "half a character"),
            (half, "not right UTF-16"),
            (long, "UTF-32"),
            (long_big, "UTF-32"),
            (odd, "as XML does"),
        ] {
            let found = recoded(&bytes).expect_err(why);
            assert!(found.contains(why), "{found}");
        }
    }
}
