//! What the program has of `specta`.
pub mod prelude {
    pub use specta::Type;
}
use prelude::Type;

#[derive(Type)]
pub struct Size<T = u8> {
    pub wide: T,
}
