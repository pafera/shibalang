//! `Type`, `specta` and the macros, by the `use` lines of the project's own modules.
use prelude::Type;

mod prelude {
    pub use specta::{specta, Type};
    pub use tauri_specta::{collect_commands, collect_events, Event};
}

#[derive(Type)]
struct Root(u8);

mod near {
    use super::Type;

    #[derive(Type)]
    pub struct Near {
        pub root: super::Root,
    }

    fn inside() {
        use crate::prelude::Type;

        #[derive(Type)]
        #[allow(dead_code)]
        struct Local(bool);
    }
}

mod renamed {
    pub use super::prelude::Type as Ty;

    #[derive(Ty)]
    pub enum Renamed {
        One,
        Two(super::near::Near),
    }
}

mod again {
    use super::renamed::{Renamed, Ty as Again};

    #[derive(Again)]
    pub struct Twice(pub Renamed);
}

mod bound {
    use crate::prelude::Type;

    #[derive(Type)]
    pub struct Bound<T>(pub T);

    /// The trait itself.
    pub fn text<T: Type + specta::NamedType>() -> String {
        specta_typescript::export::<T>(&Default::default()).unwrap()
    }
}

mod commands {
    use crate::prelude::{specta, Event, Type};

    /// A command.
    #[tauri::command]
    #[specta]
    pub fn first(how_many: u8) -> Option<Listed> {
        Some(Listed(vec![how_many]))
    }

    /// Its lifetime is left out.
    pub type Note<'a, T = chrono::DateTime<chrono::Utc>> = (std::borrow::Cow<'a, str>, T);

    #[tauri::command]
    #[specta]
    pub fn noted(note: Note) -> u32 {
        note.0.len() as u32
    }

    #[derive(serde::Serialize, Type)]
    pub struct Listed(pub Vec<u8>);

    #[derive(Clone, serde::Serialize, Type, Event)]
    pub struct Moved(pub u32);
}

mod marked {
    use crate::prelude::specta as described;

    #[tauri::command]
    #[described]
    pub fn second() {}

    #[tauri::command]
    #[crate::prelude::specta]
    pub fn third(name: String) -> String {
        name
    }
}

mod lists {
    use crate::prelude::{collect_commands, collect_events};
    use crate::{commands, marked};

    pub fn builder() -> tauri_specta::Builder<tauri::Wry> {
        tauri_specta::Builder::new()
            .commands(collect_commands![
                commands::first,
                commands::noted,
                marked::second,
                marked::third
            ])
            .events(collect_events![commands::Moved])
            .typ::<super::again::Twice>()
    }
}

fn main() {
    println!("{}", bound::text::<bound::Bound<String>>());
    let ts = specta_typescript::Typescript::default();
    println!("{}", lists::builder().export_str(ts).unwrap());
}
