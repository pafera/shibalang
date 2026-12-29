//! A package that gives on what is of other crates.
pub use chrono::prelude::*;
pub use uuid::Uuid;

pub mod ids {
    use std::collections::BTreeMap;

    use uuid::Uuid as Id;

    pub type Ids = Vec<Id>;
    pub type Named<V> = BTreeMap<String, (V, Option<Id>, Own)>;
    pub type Both = (Ids, Named<bool>);

    #[derive(specta::Type)]
    pub struct Own(pub i32);
}
