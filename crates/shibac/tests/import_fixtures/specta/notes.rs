use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    page_no: i32,
    items: Vec<T>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NoteEvent {
    NoteAdded { id: i32 },
    AllGone,
}

#[tauri::command]
#[specta::specta]
pub fn add_note(text: String, page: Page<String>) -> Page<NoteEvent> {
    let _ = (text, page);
    Page { page_no: 1, items: vec![NoteEvent::AllGone, NoteEvent::NoteAdded { id: 1 }] }
}

/// Of one.
#[tauri::command]
#[specta::specta]
pub(crate) fn remove_note_2(note_id: u32) -> Result<(), String> {
    Err(note_id.to_string())
}
