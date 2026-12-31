//! `[bundle]`: what `shibac bundle` puts into an application and an installer (SPEC §12.5).

use std::collections::BTreeMap;

use serde::Deserialize;
use shiba_diag::{codes, Diagnostic, ErrorSink};
use shiba_span::{FileId, Span};
use toml::Spanned;

use crate::resources::Resource;

/// A value and its place in the manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    pub text: String,
    pub span: Span,
}

/// What `shibac bundle` can make.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    App,
    Dmg,
    Nsis,
}

impl Target {
    pub const ALL: [Target; 3] = [Target::App, Target::Dmg, Target::Nsis];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Target::App => "app",
            Target::Dmg => "dmg",
            Target::Nsis => "nsis",
        }
    }

    #[must_use]
    pub fn of(name: &str) -> Option<Target> {
        Target::ALL.into_iter().find(|one| one.name() == name)
    }
}

/// The table, checked as far as its text tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    pub identifier: Text,
    pub targets: Vec<Target>,
    pub product_name: Text,
    pub publisher: Text,
    pub homepage: Option<Text>,
    pub copyright: Option<Text>,
    /// The end of `public.app-category.<this>`.
    pub category: Option<String>,
    pub icon: Option<Text>,
    /// The names that programs have once installed, by those that they are built with.
    pub programs: BTreeMap<String, Text>,
    pub front_end: Option<FrontEnd>,
    pub macos: MacOs,
    pub nsis: Nsis,
    /// The program that a user starts; none for that of `src/main.shiba`, or the only one.
    pub main: Option<Text>,
}

/// The files of the user interface, which another tool makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontEnd {
    pub dir: Text,
    /// A shell command of the project, run only when it is asked for.
    pub command: Option<Text>,
    /// Where it runs; none for the package.
    pub command_dir: Option<Text>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MacOs {
    pub minimum_system_version: Option<Text>,
    pub signing_identity: Option<Text>,
    pub hardened_runtime: bool,
    pub entitlements: Option<Text>,
    pub info_plist: Option<Text>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Nsis {
    pub install_mode: InstallMode,
    pub installer_hooks: Option<Text>,
    pub installer_icon: Option<Text>,
    pub start_menu_folder: Option<Text>,
    /// None for English.
    pub languages: Vec<String>,
    pub webview2: WebView2,
    pub webview2_installer: Option<Text>,
    pub minimum_webview2_version: Option<Text>,
    pub allow_downgrades: bool,
}

/// Tauri's names, which the uninstaller of a program keeps in the registry too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InstallMode {
    #[default]
    CurrentUser,
    PerMachine,
    Both,
}

impl InstallMode {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            InstallMode::CurrentUser => "currentUser",
            InstallMode::PerMachine => "perMachine",
            InstallMode::Both => "both",
        }
    }
}

/// What an installer does where Windows has no `WebView2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebView2 {
    /// Gets Microsoft's small installer from the network and runs it.
    #[default]
    Download,
    /// Has the file `webview2-installer` in it.
    Embed,
    Skip,
}

/// The table as the manifest writes it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Raw {
    identifier: Spanned<String>,
    targets: Option<Vec<Spanned<String>>>,
    product_name: Option<Spanned<String>>,
    publisher: Option<Spanned<String>>,
    homepage: Option<Spanned<String>>,
    copyright: Option<Spanned<String>>,
    category: Option<Spanned<String>>,
    icon: Option<Spanned<String>>,
    #[serde(default)]
    programs: BTreeMap<Spanned<String>, Spanned<String>>,
    main: Option<Spanned<String>>,
    front_end: Option<RawFrontEnd>,
    #[serde(default)]
    macos: RawMacOs,
    #[serde(default)]
    nsis: RawNsis,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawFrontEnd {
    dir: Spanned<String>,
    command: Option<Spanned<String>>,
    command_dir: Option<Spanned<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawMacOs {
    minimum_system_version: Option<Spanned<String>>,
    signing_identity: Option<Spanned<String>>,
    hardened_runtime: Option<bool>,
    entitlements: Option<Spanned<String>>,
    info_plist: Option<Spanned<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawNsis {
    #[serde(default)]
    install_mode: InstallMode,
    installer_hooks: Option<Spanned<String>>,
    installer_icon: Option<Spanned<String>>,
    start_menu_folder: Option<Spanned<String>>,
    languages: Option<Vec<Spanned<String>>>,
    #[serde(default)]
    webview2: WebView2,
    webview2_installer: Option<Spanned<String>>,
    minimum_webview2_version: Option<Spanned<String>>,
    allow_downgrades: Option<bool>,
}

/// What `[bundle]` leaves to the rest of the manifest.
pub(crate) struct Rest<'a> {
    pub package: &'a str,
    pub programs: Vec<&'a str>,
    /// Of `[windows]`.
    pub product_name: Option<Text>,
    pub company_name: Option<Text>,
    pub copyright: Option<Text>,
}

struct Check<'a> {
    id: FileId,
    sink: &'a mut ErrorSink,
}

impl Check<'_> {
    fn text(&self, raw: Spanned<String>) -> Text {
        let span = raw.span();
        Text {
            span: Span::new(self.id, span.start as u32, span.end as u32),
            text: raw.into_inner(),
        }
    }

    fn error(&mut self, span: Span, why: String) {
        self.sink.emit(Diagnostic::error(codes::E1024, span, why));
    }

    fn all(&mut self, value: &Text, fault: fn(&str) -> Option<String>) {
        if let Some(why) = fault(&value.text) {
            self.error(value.span, why);
        }
    }

    fn one(
        &mut self,
        raw: Option<Spanned<String>>,
        fault: fn(&str) -> Option<String>,
    ) -> Option<Text> {
        let value = self.text(raw?);
        self.all(&value, fault);
        Some(value)
    }

    /// A value of this table, or of `[windows]`.
    fn or(
        &mut self,
        raw: Option<Spanned<String>>,
        other: Option<Text>,
        fault: fn(&str) -> Option<String>,
    ) -> Option<Text> {
        let value = raw.map(|raw| self.text(raw)).or(other)?;
        self.all(&value, fault);
        Some(value)
    }
}

pub(crate) fn read(raw: Raw, rest: Rest, id: FileId, sink: &mut ErrorSink) -> Bundle {
    let mut check = Check { id, sink };
    let identifier = check.text(raw.identifier);
    check.all(&identifier, identifier_fault);
    let of_package = |text: &str| Text {
        text: text.to_string(),
        span: identifier.span,
    };
    let product_name = check
        .or(raw.product_name, rest.product_name, name_fault)
        .unwrap_or_else(|| of_package(rest.package));
    let publisher = check
        .or(raw.publisher, rest.company_name, name_fault)
        .unwrap_or_else(|| of_package(publisher_of(&identifier.text)));
    let mut targets = Vec::new();
    for one in raw.targets.into_iter().flatten() {
        let one = check.text(one);
        match Target::of(&one.text) {
            Some(target) if !targets.contains(&target) => targets.push(target),
            Some(_) => {}
            None => {
                let why = format!(
                    "`{}` is nothing that `shibac bundle` makes: `app`, `dmg` and `nsis` are",
                    one.text
                );
                check.error(one.span, why);
            }
        }
    }
    let category = raw.category.and_then(|raw| {
        let one = check.text(raw);
        let found = category(&one.text);
        if found.is_none() {
            let why = format!(
                "`{}` is no category of the App Store, as `Utility` or `Developer Tool` is",
                one.text
            );
            check.error(one.span, why);
        }
        found
    });
    let mut programs: BTreeMap<String, Text> = BTreeMap::new();
    for (built, name) in raw.programs {
        let (built, name) = (check.text(built), check.text(name));
        if !rest.programs.contains(&built.text.as_str()) {
            let why = format!("the package has no program `{}`", built.text);
            check.error(built.span, why);
        }
        check.all(&name, program_fault);
        programs.insert(built.text, name);
    }
    let main = raw.main.map(|raw| check.text(raw));
    if let Some(main) = &main {
        if !rest.programs.contains(&main.text.as_str()) {
            let why = format!("the package has no program `{}`", main.text);
            check.error(main.span, why);
        }
    }
    let front_end = raw.front_end.map(|raw| {
        let dir = check.text(raw.dir);
        check.all(&dir, above_fault);
        FrontEnd {
            dir,
            command: raw.command.map(|raw| check.text(raw)),
            command_dir: check.one(raw.command_dir, above_fault),
        }
    });
    let macos = MacOs {
        minimum_system_version: check.one(raw.macos.minimum_system_version, |text| {
            version_fault(text, 1..=3)
        }),
        signing_identity: check.one(raw.macos.signing_identity, line_fault),
        hardened_runtime: raw.macos.hardened_runtime.unwrap_or(true),
        entitlements: check.one(raw.macos.entitlements, path_fault),
        info_plist: check.one(raw.macos.info_plist, path_fault),
    };
    let mut languages = Vec::new();
    for one in raw.nsis.languages.into_iter().flatten() {
        let one = check.text(one);
        if !LANGUAGES.contains(&one.text.as_str()) {
            let why = format!("`{}` is no language of NSIS, as `English` is", one.text);
            check.error(one.span, why);
        } else if !languages.contains(&one.text) {
            languages.push(one.text);
        }
    }
    let nsis = Nsis {
        install_mode: raw.nsis.install_mode,
        installer_hooks: check.one(raw.nsis.installer_hooks, path_fault),
        installer_icon: check.one(raw.nsis.installer_icon, path_fault),
        start_menu_folder: check.one(raw.nsis.start_menu_folder, name_fault),
        languages,
        webview2: raw.nsis.webview2,
        webview2_installer: check.one(raw.nsis.webview2_installer, path_fault),
        minimum_webview2_version: check.one(raw.nsis.minimum_webview2_version, |text| {
            version_fault(text, 1..=4)
        }),
        allow_downgrades: raw.nsis.allow_downgrades.unwrap_or(true),
    };
    match (&nsis.webview2, &nsis.webview2_installer) {
        (WebView2::Embed, None) => check.error(
            identifier.span,
            "`webview2 = \"embed\"` needs `webview2-installer`: Microsoft's installer, as a file \
             of the package"
                .to_string(),
        ),
        (WebView2::Download | WebView2::Skip, Some(file)) => check.error(
            file.span,
            "`webview2-installer` is only for `webview2 = \"embed\"`".to_string(),
        ),
        _ => {}
    }
    let homepage = check.one(raw.homepage, homepage_fault);
    let copyright = check.or(raw.copyright, rest.copyright, line_fault);
    let icon = check.one(raw.icon, path_fault);
    Bundle {
        identifier,
        targets,
        product_name,
        publisher,
        homepage,
        copyright,
        category,
        icon,
        programs,
        front_end,
        macos,
        nsis,
        main,
    }
}

/// The publisher that Tauri takes when none is named: the second part of the identifier.
#[must_use]
pub fn publisher_of(identifier: &str) -> &str {
    identifier.split('.').nth(1).unwrap_or(identifier)
}

/// The identifier is a folder in the user's data too, which the uninstaller may delete.
#[must_use]
pub fn identifier_fault(text: &str) -> Option<String> {
    let is_part = |part: &str| {
        !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    let is_it = text.len() <= 155 && text.contains('.') && text.split('.').all(is_part);
    (!is_it).then(|| {
        format!(
            "`{text}` is no identifier as `org.example.app` is: letters, digits and `-` in parts \
             with `.` between them"
        )
    })
}

/// Longer text does not fit in the strings of an installer.
const LONGEST_NAME: usize = 100;
const LONGEST_LINE: usize = 500;

/// Why `text` cannot be one line of text in an installer.
#[must_use]
pub fn line_fault(text: &str) -> Option<String> {
    let is_hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    if text.trim().is_empty() {
        return Some("this has no text".to_string());
    }
    if text.chars().any(is_hidden) {
        return Some("a line end or another hidden character cannot be in this".to_string());
    }
    if text.chars().count() > LONGEST_LINE {
        return Some(format!("this is longer than {LONGEST_LINE} characters"));
    }
    // NSIS replaces these wherever they are, and has no way to write them otherwise.
    let is_nsis = text.ends_with('$') || ["${", "$%", "$\\"].iter().any(|bad| text.contains(bad));
    is_nsis.then(|| {
        "NSIS gives a `$` before `{`, `%` or `\\`, or at the end, a meaning of its own".to_string()
    })
}

/// Why `text` cannot be the name of a file, a folder and a registry key.
#[must_use]
pub fn name_fault(text: &str) -> Option<String> {
    if let Some(why) = line_fault(text) {
        return Some(why);
    }
    if text.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) {
        return Some(format!(
            "`{text}` is the name of a file and a folder too, so it cannot have any of `/ \\ : * ? \" < > |`"
        ));
    }
    if text.starts_with(['.', ' ', '-']) || text.ends_with(['.', ' ']) {
        return Some(format!(
            "`{text}` is the name of a file too: it cannot start with `.`, `-` or a space, nor end \
             with `.` or a space"
        ));
    }
    if text.chars().count() > LONGEST_NAME {
        return Some(format!("this is longer than {LONGEST_NAME} characters"));
    }
    is_device(text).then(|| format!("`{text}` is a device on Windows, not a name"))
}

/// Whether Windows takes `name` as a device, with any ending.
#[must_use]
pub fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let stem = stem.to_ascii_uppercase();
    let numbered = |start: &str| {
        stem.strip_prefix(start)
            .is_some_and(|rest| rest.chars().count() == 1 && "123456789¹²³".contains(rest))
    };
    matches!(&*stem, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || numbered("COM")
        || numbered("LPT")
}

/// Why `text` cannot be the name of an installed program, without `.exe`.
#[must_use]
pub fn program_fault(text: &str) -> Option<String> {
    let is_it = text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_. ".contains(c));
    if is_it && !text.to_ascii_lowercase().ends_with(".exe") {
        return name_fault(text);
    }
    Some(format!(
        "`{text}` is no name for a program: use letters, digits, `-`, `_`, `.` and spaces, without \
         `.exe` at the end"
    ))
}

/// Why `text` is not a file of the package.
fn path_fault(text: &str) -> Option<String> {
    match Resource::source(text, "t", "") {
        Err(why) => Some(why),
        Ok(names) if names.is_empty() => Some("this names no file of the package".to_string()),
        Ok(_) if text.contains(['*', '{', '}']) => {
            Some("this is one file: it cannot have `*`, `{` or `}`".to_string())
        }
        Ok(_) => None,
    }
}

/// Why `text` is not a folder in the package or beside it.
fn above_fault(text: &str) -> Option<String> {
    let is_it = !text.is_empty()
        && !text.starts_with('/')
        && !text.contains(['\\', ':'])
        && !text.contains(char::is_control);
    (!is_it).then(|| {
        "write a path from the package's directory with `/`, without `\\` and `:`".to_string()
    })
}

fn homepage_fault(text: &str) -> Option<String> {
    let is_it = text.starts_with("https://") || text.starts_with("http://");
    let is_it = is_it && !text.contains([' ', '"', '\'', '`', '<', '>']);
    if !is_it {
        return Some(format!("`{text}` is no `https://` address"));
    }
    line_fault(text)
}

#[must_use]
pub fn version_fault(text: &str, parts: std::ops::RangeInclusive<usize>) -> Option<String> {
    let is_number = |part: &str| {
        (1..=5).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
    };
    let is_it = parts.contains(&text.split('.').count()) && text.split('.').all(is_number);
    (!is_it).then(|| {
        format!(
            "`{text}` is no version of at most {} numbers with `.` between them",
            parts.end()
        )
    })
}

/// The end of the name that macOS has for a category. Tauri's names go too: `Developer Tool`
/// is `developer-tools`.
#[must_use]
pub fn category(text: &str) -> Option<String> {
    const GAMES: [&str; 19] = [
        "action",
        "adventure",
        "arcade",
        "board",
        "card",
        "casino",
        "dice",
        "educational",
        "family",
        "kids",
        "music",
        "puzzle",
        "racing",
        "role-playing",
        "simulation",
        "sports",
        "strategy",
        "trivia",
        "word",
    ];
    const OTHERS: [&str; 21] = [
        "business",
        "developer-tools",
        "education",
        "entertainment",
        "finance",
        "games",
        "graphics-design",
        "healthcare-fitness",
        "lifestyle",
        "medical",
        "music",
        "news",
        "photography",
        "productivity",
        "reference",
        "social-networking",
        "sports",
        "travel",
        "utilities",
        "video",
        "weather",
    ];
    let plain = |text: &str| -> String {
        let text = text.to_ascii_lowercase();
        let text = text.strip_prefix("public.app-category.").unwrap_or(&text);
        text.replace([' ', '-'], "")
    };
    let asked = plain(text);
    let asked = match &*asked {
        "utility" => "utilities",
        "graphicsanddesign" => "graphicsdesign",
        "healthcareandfitness" => "healthcarefitness",
        other => other,
    };
    let games = GAMES.iter().map(|game| format!("{game}-games"));
    let mut all = OTHERS.iter().map(ToString::to_string).chain(games);
    all.find(|one| plain(one) == asked || plain(one) == format!("{asked}s"))
}

/// The languages that NSIS has its own texts in.
pub const LANGUAGES: [&str; 67] = [
    "Afrikaans",
    "Albanian",
    "Arabic",
    "Armenian",
    "Asturian",
    "Basque",
    "Belarusian",
    "Bosnian",
    "Breton",
    "Bulgarian",
    "Catalan",
    "Corsican",
    "Croatian",
    "Czech",
    "Danish",
    "Dutch",
    "English",
    "Esperanto",
    "Estonian",
    "Farsi",
    "Finnish",
    "French",
    "Galician",
    "Georgian",
    "German",
    "Greek",
    "Hebrew",
    "Hindi",
    "Hungarian",
    "Icelandic",
    "Indonesian",
    "Irish",
    "Italian",
    "Japanese",
    "Korean",
    "Kurdish",
    "Latvian",
    "Lithuanian",
    "Luxembourgish",
    "Macedonian",
    "Malay",
    "Mongolian",
    "Norwegian",
    "NorwegianNynorsk",
    "Pashto",
    "Polish",
    "Portuguese",
    "PortugueseBR",
    "Romanian",
    "Russian",
    "ScotsGaelic",
    "Serbian",
    "SerbianLatin",
    "SimpChinese",
    "Slovak",
    "Slovenian",
    "Spanish",
    "SpanishInternational",
    "Swedish",
    "Tatar",
    "Thai",
    "TradChinese",
    "Turkish",
    "Ukrainian",
    "Uzbek",
    "Vietnamese",
    "Welsh",
];
