mod asyncs;
mod basic;
mod control;
mod macros;
mod more;
mod prelude;
mod respond;
mod splices;

/// Print one template's text.
pub fn t(name: &str, text: impl Into<String>) {
    let text: String = text.into();
    println!("## {name} {}", text.len());
    println!("{text}");
}

#[tokio::main]
async fn main() {
    basic::run();
    control::run();
    splices::run();
    macros::run();
    more::run();
    asyncs::run().await;
    respond::run().await;
}
