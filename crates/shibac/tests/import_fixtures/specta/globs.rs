//! Derives, attributes and macros whose names come by a glob or another module.
use specta::Type;
use tauri_specta::*;

mod commands;
mod prelude;

#[derive(Type)]
struct Size {
    wide: u8,
}

mod inner {
    use super::*;

    #[derive(Clone, serde::Serialize, Type, Event)]
    pub struct Moved(pub u32);

    /// By a path.
    #[derive(crate::prelude::Type)]
    pub struct Named {
        pub size: Size,
    }

    pub fn events() -> Events {
        collect_events![Moved]
    }
}

fn builder() -> Builder<tauri::Wry> {
    Builder::new()
        .commands(collect_commands![commands::plain, commands::kept])
        .events(inner::events())
        .typ::<inner::Named>()
}

fn main() {
    let ts = specta_typescript::Typescript::default();
    println!("{}", builder().export_str(ts).unwrap());
}
