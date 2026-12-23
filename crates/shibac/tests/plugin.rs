//! The Claude plugin parses, and names commands `shibac` has.
//!
//! `editors/claude-plugin/shiba/` was referenced by no test and no crate, so a
//! subcommand rename or a version bump left it silently wrong: its
//! `skills/shiba/SKILL.md` already claimed "about 25 kB" for a primer that was
//! ~37 kB.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

fn plugin() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../editors/claude-plugin/shiba")
}

/// The subcommands `shibac --help` lists.
fn subcommands() -> Vec<String> {
    let output = crate::shibac_cmd()
        .arg("--help")
        .output()
        .expect("run shibac --help");
    let text = String::from_utf8_lossy(&output.stdout);
    let mut out = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if line.trim() == "Commands:" {
            inside = true;
            continue;
        }
        if !inside {
            continue;
        }
        if line.trim().is_empty() {
            break;
        }
        if let Some(name) = line.split_whitespace().next() {
            out.push(name.to_string());
        }
    }
    assert!(!out.is_empty(), "`shibac --help` lists no commands");
    out
}

#[test]
fn the_plugin_names_commands_shibac_has() {
    let dir = plugin();
    let commands = subcommands();

    let lsp: Value =
        serde_json::from_str(&fs::read_to_string(dir.join(".lsp.json")).expect("read .lsp.json"))
            .expect(".lsp.json is JSON");
    assert_eq!(lsp["shiba"]["command"], "shibac");
    let first = lsp["shiba"]["args"]
        .as_array()
        .and_then(|args| args.first())
        .and_then(Value::as_str)
        .expect("a subcommand");
    assert!(
        commands.iter().any(|name| name == first),
        "`.lsp.json` runs `shibac {first}`, which is not a subcommand: {commands:?}"
    );

    let manifest: Value = serde_json::from_str(
        &fs::read_to_string(dir.join(".claude-plugin/plugin.json")).expect("read plugin.json"),
    )
    .expect("plugin.json is JSON");
    let version = manifest["version"].as_str().expect("a version");
    let output = crate::shibac_cmd()
        .arg("version")
        .output()
        .expect("run shibac version");
    let reported = String::from_utf8_lossy(&output.stdout);
    assert!(
        reported.contains(version),
        "plugin.json says {version}, shibac says {}",
        reported.trim()
    );

    // Every `shibac <word>` the skill names is a subcommand.
    let skill = fs::read_to_string(dir.join("skills/shiba/SKILL.md")).expect("read SKILL.md");
    for rest in skill.split("`shibac ").skip(1) {
        let name: String = rest
            .chars()
            .take_while(|ch| ch.is_ascii_lowercase() || *ch == '-')
            .collect();
        if name.is_empty() {
            continue;
        }
        assert!(
            commands.contains(&name),
            "SKILL.md names `shibac {name}`, which is not a subcommand: {commands:?}"
        );
    }
}
