use crate::prelude::{html, Markup};
use crate::t;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};

async fn page() -> Markup {
    html! { p { "page" (1) } }
}

async fn show(name: &str, res: Response) {
    let kind = res.headers()["content-type"].to_str().unwrap().to_string();
    let status = res.status().as_u16();
    let body = axum::body::to_bytes(res.into_body(), 1000).await.unwrap();
    t(name, format!("{status} {kind} {}", String::from_utf8_lossy(&body)));
}

fn guard(ok: bool) -> Result<Markup, StatusCode> {
    if !ok {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(html! { "ok" })
}

pub async fn run() {
    show("r1", page().await.into_response()).await;
    show("r2", (StatusCode::NOT_FOUND, html! { "<" (2) }).into_response()).await;
    show("r3", Html(html! { "h" (3) }.into_string()).into_response()).await;
    show("r4", guard(true).into_response()).await;
    t("r5", guard(false).unwrap_err().as_u16().to_string());
    let _app: axum::Router = axum::Router::new().route("/", axum::routing::get(page));
}
