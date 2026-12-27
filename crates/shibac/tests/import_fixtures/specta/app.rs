//! The commands, events and constants of a program as TypeScript.
use serde::{Deserialize, Serialize};
use specta::Type;
use specta_typescript::{BigIntExportBehavior, Typescript};
use tauri_specta::{collect_commands, collect_events, Builder, ErrorHandlingMode, Event};

mod notes;

/// The result of most commands.
type Answer<T, E = Failure> = std::result::Result<T, E>;

#[derive(Debug, Serialize, Type)]
#[serde(tag = "type", content = "data")]
pub enum Failure {
    /// Not there.
    NotFound(String),
    Busy,
}

#[derive(Default)]
struct Shared(std::sync::Mutex<i32>);

#[derive(Debug, Clone, Serialize, Deserialize, Type, Event)]
pub struct SomethingHappened {
    at: u32,
    what: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct HTTPDone(String);

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct Unnamed {
    only: Listed,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct Listed(Vec<i32>);

#[derive(Serialize, Type)]
struct Defaults {
    width: u32,
    height: u32,
    deep: Vec<Deep>,
}

#[derive(Serialize, Type)]
struct Deep {
    z: f32,
    a: f64,
}

#[derive(Clone, Serialize, Type, Event)]
struct Replaced(i32);

/// Says hello.
///
/// To `user_name`.
#[tauri::command]
#[specta::specta]
fn say_hello(user_name: String, r#type: &str) -> String {
    format!("{type} {user_name}")
}

#[tauri::command]
#[specta::specta]
async fn read_all(
    state: tauri::State<'_, Shared>,
    app: tauri::AppHandle,
    maybe_id: Option<u64>,
) -> Result<Vec<SomethingHappened>, Failure> {
    let _ = (state.0.lock().map(|count| *count), app, maybe_id);
    Ok(Vec::new())
}

/// Old.
#[deprecated = "use the other"]
#[tauri::command]
#[specta::specta]
fn nothing(window: tauri::WebviewWindow) {
    let _ = window;
}

#[tauri::command(async)]
#[specta::specta]
fn aliased(many: std::collections::HashMap<String, (i32, bool)>) -> Answer<()> {
    if many.is_empty() {
        return Err(Failure::NotFound("x".into()));
    }
    Err(Failure::Busy)
}

#[tauri::command]
#[specta::specta]
fn unit_text() -> Answer<serde_json::Value, String> {
    Ok(serde_json::json!({ "a": 1 }))
}

fn builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new()
        .commands(collect_commands![
            say_hello,
            crate::read_all,
            nothing,
            aliased,
            unit_text,
            // Of another file.
            notes::add_note,
            notes::remove_note_2,
        ])
        .events(collect_events![Replaced])
        .events(collect_events![SomethingHappened, HTTPDone, notes::NoteEvent])
        .typ::<Unnamed>()
        .typ::<notes::Page<i32>>()
        .constant("aConstant", 5)
}

fn main() {
    let ts = Typescript::default()
        .header("// Made by a test.\n")
        .bigint(BigIntExportBehavior::Number);
    match builder().export_str(&ts) {
        Ok(text) => println!("{text}"),
        Err(error) => println!("error: {error}"),
    }
    let thrown = builder()
        .error_handling(ErrorHandlingMode::Throw)
        .plugin_name("my-plugin")
        .constant("aConstant", Option::<i32>::None);
    match thrown.export_str(ts) {
        Ok(text) => println!("{text}"),
        Err(error) => println!("error: {error}"),
    }
    match builder().export_str(Typescript::default()) {
        Ok(text) => println!("{text}"),
        Err(error) => println!("error: {error}"),
    }
    let none = Builder::<tauri::Wry>::new();
    println!("{}", none.export_str(Typescript::default()).unwrap());
    let deep = vec![Deep { z: 1.1, a: f64::NAN }];
    let some = Builder::<tauri::Wry>::new()
        .constant("defaults", Defaults { width: 800, height: 600, deep });
    println!("{}", some.export_str(Typescript::default()).unwrap());
    let none_left = Builder::<tauri::Wry>::new().constant("gone", f32::INFINITY);
    println!("{}", none_left.export_str(Typescript::default()).unwrap());
    let dir = std::env::temp_dir().join(format!("specta-test-{}", std::process::id()));
    let path = dir.join("deep/bindings.ts");
    none.export(Typescript::default(), &path).unwrap();
    println!("{}", std::fs::read_to_string(&path).unwrap().len());
    std::fs::remove_dir_all(&dir).unwrap();
}
