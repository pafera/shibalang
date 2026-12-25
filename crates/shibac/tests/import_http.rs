//! A program with `reqwest`, tested with `mockito` and `axum-test`, on the bundled packages.

use std::path::Path;

use crate::import::tree;

const MANIFEST: &str = r#"[package]
name = "app"
version = "0.1.0"
edition = "2021"

[dependencies]
axum = "0.8"
reqwest = { version = "0.12", features = ["json"] }
serde = { version = "1", features = ["derive"] }
tokio = { version = "1", features = ["full"] }

[dev-dependencies]
axum-test = "20"
mockito = "1"
"#;

const PROGRAM: &str = r##"use axum::extract::{Json, State};
use axum::routing::{get, post};
use axum::Router;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct User {
    name: String,
}

#[derive(Clone)]
struct Api {
    client: Client,
    base: String,
}

async fn user(api: &Api, id: &str) -> Result<User, reqwest::Error> {
    let url = format!("{}/users", api.base);
    let response = api.client.get(url).query(&[("id", id)]).bearer_auth("t").send().await?;
    response.error_for_status()?.json::<User>().await
}

async fn first(State(api): State<Api>) -> Result<Json<User>, StatusCode> {
    match user(&api, "1").await {
        Ok(user) => Ok(Json(user)),
        Err(e) if e.is_status() => Err(e.status().unwrap()),
        Err(_) => Err(StatusCode::BAD_GATEWAY),
    }
}

fn app(base: String) -> Router {
    let api = Api { client: Client::new(), base };
    Router::new()
        .route("/first", get(first))
        .route("/echo", post(|Json(user): Json<User>| async move { Json(user) }))
        .with_state(api)
}

#[tokio::main]
async fn main() {
    let _ = app(String::new());
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum_test::TestServer;
    use mockito::Matcher;

    #[tokio::test]
    async fn it_asks_the_other_server() {
        let mut other = mockito::Server::new_async().await;
        let found = other
            .mock("GET", "/users")
            .match_query(Matcher::UrlEncoded("id".into(), "1".into()))
            .match_header("authorization", "Bearer t")
            .with_body(r#"{"name":"Ann"}"#)
            .expect(1)
            .create_async()
            .await;
        let server = TestServer::new(app(other.url()));
        let response = server.get("/first").await;
        response.assert_status_ok();
        response.assert_json(&User { name: "Ann".to_string() });
        found.assert_async().await;
    }

    #[tokio::test]
    async fn it_passes_a_status_on() {
        let mut other = mockito::Server::new_async().await;
        let _gone = other
            .mock("GET", Matcher::Regex("^/users".to_string()))
            .with_status(410)
            .create_async()
            .await;
        let server = TestServer::new(app(other.url()));
        server.get("/first").await.assert_status(StatusCode::GONE);
    }

    #[tokio::test]
    async fn it_gives_back_what_it_gets() {
        let user = User { name: "Bo".to_string() };
        let server = TestServer::new(app(String::new()));
        let request = server.post("/echo").json(&user);
        let response = request.await;
        assert_eq!(response.json::<User>(), user);
    }
}
"##;

#[test]
fn a_web_client_and_its_tests_run_after_an_import() {
    let dir = tree(&[("rs/Cargo.toml", MANIFEST), ("rs/src/main.rs", PROGRAM)]);
    let run = |at: &Path, args: &[&str]| {
        let output = crate::shibac_cmd()
            .current_dir(at)
            .args(args)
            .output()
            .expect("run shibac");
        let text = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}");
        text
    };
    run(dir.path(), &["import", "rs", "out"]);
    let text = run(&dir.path().join("out"), &["test"]);
    assert!(text.contains("3 passed; 0 failed"), "{text}");
}
