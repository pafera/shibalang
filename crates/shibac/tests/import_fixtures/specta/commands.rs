use super::prelude::*;

/// Plain.
#[tauri::command]
#[specta]
pub fn plain(name: String) -> String {
    name
}

#[tauri::command]
#[cfg_attr(all(), specta::specta)]
pub fn kept(how_many: Option<u8>) -> Listed {
    Listed(how_many.into_iter().collect())
}

#[derive(serde::Serialize, Type)]
pub struct Listed(Vec<u8>);
