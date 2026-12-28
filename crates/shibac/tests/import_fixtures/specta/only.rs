//! `Type` comes only by the prelude of another package.
use types::prelude::*;

#[derive(Type)]
struct Card {
    size: types::Size,
    named: other::Named,
}

mod other {
    use types::prelude::Type as Ty;

    #[derive(Ty)]
    pub struct Named(pub String);
}

fn main() {
    let ts = specta_typescript::Typescript::default();
    println!("{}", specta_typescript::export::<Card>(&ts).unwrap());
    println!(
        "{}",
        specta_typescript::export::<other::Named>(&ts).unwrap()
    );
}
