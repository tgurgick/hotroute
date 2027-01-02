//! The page and its API, driven through the real router.

use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hotroute::table::Tables;
use hotroute::{server, up};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn config_text(dir: &Path) -> String {
    format!(
        r#"
[server]
data_dir = "{}"

[models.small]
provider = "anthropic"
api_key_env = "ANTHROPIC_API_KEY"

[models.big]
provider = "anthropic"
api_key_env = "ANTHROPIC_API_KEY"

[routes.strong]
engine = "alias"
model = "big"
"#,
        dir.join("data").display()
    )
}

struct Rig {
    dir: tempfile::TempDir,
    router: axum::Router,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("hotroute.toml");
    std::fs::write(&config, config_text(dir.path())).unwrap();
    let tables = Tables::open(&config).unwrap();
    Rig { router: server::router(up::app(tables).unwrap()), dir }
}

async fn send(rig: &Rig, request: Request<Body>) -> (StatusCode, Vec<u8>) {
    let response = rig.router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    (status, response.into_body().collect().await.unwrap().to_bytes().to_vec())
}

fn post(path: &str, origin: Option<&str>, host: &str, body: Value) -> Request<Body> {
    let mut request = Request::post(path).header("host", host).header("content-type", "application/json");
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    request.body(Body::from(body.to_string())).unwrap()
}

#[tokio::test]
async fn serves_the_page_and_an_empty_state() {
    let rig = rig();
    let (status, page) = send(&rig, Request::get("/").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8(page).unwrap().contains("<title>hotroute</title>"));

    let (status, body) = send(&rig, Request::get("/api/state").header("host", "127.0.0.1:4710").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    let state: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(state["totals"]["turns"], 0);
    assert_eq!(state["heat"]["state"], "steady");
    assert_eq!(state["can_undo"], false);
    assert_eq!(state["models"].as_array().unwrap().len(), 2);
    assert_eq!(state["routes"][0]["name"], "strong");
}

#[tokio::test]
async fn a_route_change_from_the_page_shows_up_and_can_be_undone() {
    let rig = rig();
    let host = "127.0.0.1:4710";
    let origin = Some("http://127.0.0.1:4710");
    let (status, _) = send(&rig, post("/api/apply", origin, host, json!({ "change": "strong/docs/small" }))).await;
    assert_eq!(status, StatusCode::OK);
    let text = std::fs::read_to_string(rig.dir.path().join("hotroute.toml")).unwrap();
    assert!(text.contains("docs = \"small\""));

    let (_, body) = send(&rig, Request::get("/api/state").header("host", "127.0.0.1:4710").body(Body::empty()).unwrap()).await;
    let state: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(state["can_undo"], true);
    assert_eq!(state["heat"]["pins"][0]["model"], "small");
    assert_eq!(state["routes"][0]["branches"][0]["pinned"], true);

    let (status, _) = send(&rig, post("/api/undo", origin, host, json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    let text = std::fs::read_to_string(rig.dir.path().join("hotroute.toml")).unwrap();
    assert!(!text.contains("by_task"));
}

#[tokio::test]
async fn another_site_or_address_cannot_change_anything() {
    let rig = rig();
    let change = json!({ "change": "strong/docs/small" });
    // A page on another site, posting to the local address.
    let (status, _) = send(&rig, post("/api/apply", Some("https://example.com"), "127.0.0.1:4710", change.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A name that only resolves to this machine.
    let (status, _) = send(&rig, post("/api/apply", None, "evil.example:4710", change.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(&rig, post("/api/replay", Some("https://example.com"), "localhost:4710", json!({ "to": "small" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let text = std::fs::read_to_string(rig.dir.path().join("hotroute.toml")).unwrap();
    assert!(!text.contains("by_task"));

    // A change that names no real route is refused, not written.
    let (status, _) = send(&rig, post("/api/apply", None, "localhost:4710", json!({ "change": "nope/docs/small" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_turn_that_does_not_exist_is_reported_not_invented() {
    let rig = rig();
    let (status, body) = send(&rig, Request::get("/api/turn?id=nope").header("host", "127.0.0.1:4710").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert!(body["error"].as_str().unwrap().contains("nope") || body["error"].as_str().unwrap().contains("no turns"));
}

#[tokio::test]
async fn an_empty_question_is_refused_before_any_model_is_called() {
    let rig = rig();
    let (status, _) = send(&rig, post("/api/ask", Some("http://127.0.0.1:4710"), "127.0.0.1:4710", json!({ "question": "  " }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(&rig, post("/api/ask", Some("http://evil.example"), "127.0.0.1:4710", json!({ "question": "why" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn your_records_are_not_read_from_another_address() {
    let rig = rig();
    let (status, _) = send(&rig, Request::get("/api/state").header("host", "evil.example").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(&rig, Request::get("/api/turn?id=x").header("host", "evil.example:4710").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
