use crate::t;
use maud::{html, Markup};

async fn load(n: u32) -> String {
    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    format!("<{n}>")
}

async fn view(n: u32) -> Markup {
    html! {
        p { (load(n).await) }
        @for i in 0..2 { (load(i).await) ";" }
        @if load(n).await.len() > 2 { "long" }
        @match load(3).await.as_str() { "<3>" => "three", _ => "?" }
        p title=(load(4).await) data-x=[Some(load(5).await)] { }
    }
}

async fn fallible(n: u32) -> Result<String, String> {
    if n > 1 { Err(format!("bad {n}")) } else { Ok(load(n).await) }
}

async fn both(n: u32) -> Result<Markup, String> {
    Ok(html! { (fallible(0).await?) (fallible(n).await?) (view(1).await) })
}

pub async fn run() {
    t("a1", view(1).await);
    t("a2", both(1).await.unwrap());
    t("a3", both(2).await.unwrap_err());
    let task = tokio::spawn(async move { html! { (load(9).await) } });
    t("a4", task.await.unwrap());
}
