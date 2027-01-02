//! Typesafe's Jev as judge and as namer of kinds of work, against a stand-in
//! for the gateway route that carries the call. No real model is called.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use hotroute::config::Config;
use hotroute::table::Tables;
use hotroute::{judge, server, up};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

type Seen = Arc<Mutex<Vec<Value>>>;

/// Answers every choice question with its `pick`-named option, or the first.
async fn stand_in(seen: Seen, pick: &'static str) -> u16 {
    let app = Router::new().route(
        "/hotroute/jev/systemone",
        post(move |Json(body): Json<Value>| {
            let seen = Arc::clone(&seen);
            async move {
                seen.lock().unwrap().push(body.clone());
                let mut answers = serde_json::Map::new();
                for (id, q) in body["questions"].as_object().unwrap() {
                    let names: Vec<&String> = q["criteria"].as_object().unwrap().keys().collect();
                    let choice = names.iter().find(|n| n.as_str() == pick).unwrap_or(&names[0]).to_string();
                    answers.insert(id.clone(), json!({ "type": "choice", "choice": choice, "confidence": 0.9, "probabilities": { choice.clone(): 0.9 } }));
                }
                Json(json!({ "model": "jev-test", "answers": answers }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    port
}

fn config_text(dir: &std::path::Path, port: u16, jev: &str) -> String {
    format!(
        "[server]\ndata_dir = \"{}\"\n\n[gateway]\nport = {port}\n\n[models.small]\nprovider = \"anthropic\"\n\n[models.big]\nprovider = \"anthropic\"\n\n[routes.code]\nengine = \"alias\"\nmodel = \"small\"\n\n[routes.code.by_task]\ndocs = \"big\"\n\n{jev}\n",
        dir.join("data").display()
    )
}

#[tokio::test]
async fn jev_names_the_kind_of_work_once_per_message_and_a_rule_follows_it() {
    let seen: Seen = Default::default();
    let port = stand_in(Arc::clone(&seen), "docs").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hotroute.toml");
    std::fs::write(&path, config_text(dir.path(), port, "[jev]\nclassify = true")).unwrap();
    let app = up::app(Tables::open(&path).unwrap()).unwrap();

    // The built-in rules would call this `tests`; Jev says `docs`, and the docs rule sends it to `big`.
    let request = json!({ "model": "code", "max_tokens": 10, "messages": [{ "role": "user", "content": "Run the tests for the unusual jev case, key sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA." }] });
    for _ in 0..2 {
        let body = json!({ "path": "/v1/messages", "request": request }).to_string();
        let response = server::router(app.clone())
            .oneshot(Request::post("/v1/decision").header("content-type", "application/json").body(Body::from(body)).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let decided: Value = serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(decided["selected"]["model"], "big");
    }
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "the same message is asked about once");
    assert_eq!(seen[0]["model"], "jev-latest");
    // What looks like a key is masked before it leaves.
    assert!(!seen[0]["state"].as_str().unwrap().contains("sk-ant-api03-AAAA"));
}

#[tokio::test]
async fn without_classify_nothing_is_sent_and_the_rules_decide() {
    let seen: Seen = Default::default();
    let port = stand_in(Arc::clone(&seen), "docs").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hotroute.toml");
    std::fs::write(&path, config_text(dir.path(), port, "[jev]\njudge = true")).unwrap();
    let app = up::app(Tables::open(&path).unwrap()).unwrap();
    let body = json!({ "path": "/v1/messages", "request": { "model": "code", "max_tokens": 10, "messages": [{ "role": "user", "content": "Run the tests." }] } }).to_string();
    let response = server::router(app.clone())
        .oneshot(Request::post("/v1/decision").header("content-type", "application/json").body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let decided: Value = serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(decided["selected"]["model"], "small");
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn jev_judges_a_replay_and_the_verdict_follows_which_answer_it_was_shown_first() {
    let seen: Seen = Default::default();
    let port = stand_in(Arc::clone(&seen), "a").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hotroute.toml");
    std::fs::write(&path, config_text(dir.path(), port, "[jev]\njudge = true")).unwrap();
    let config = Config::load(&path).unwrap();

    let request = json!({ "messages": [{ "role": "user", "content": "What is 2 + 2?" }] });
    let original = json!({ "content": [{ "type": "text", "text": "4" }] });
    let candidate = json!({ "content": [{ "type": "text", "text": "5" }] });
    let mut verdicts = std::collections::BTreeSet::new();
    for run in ["run-a", "run-b", "run-c", "run-d", "run-e", "run-f"] {
        let j = judge::by_jev(&config, run, "turn-1", &request, &original, &candidate).await.unwrap();
        assert_eq!(j.judge, "jev:jev-latest");
        assert!(j.reason.contains("A 0.90"));
        verdicts.insert(j.verdict);
    }
    // The stand-in always picks A; the coin decides which answer A was.
    assert_eq!(verdicts.into_iter().collect::<Vec<_>>(), vec!["candidate_better", "original_better"]);
    assert!(seen.lock().unwrap()[0]["state"].as_str().unwrap().contains("Response A:"));
}

#[test]
fn the_gateway_carries_the_key_and_only_when_it_is_set() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hotroute.toml");
    std::fs::write(&path, config_text(dir.path(), 4700, "[jev]\njudge = true")).unwrap();
    let config = Config::load(&path).unwrap();
    let with = config.gateway_config_with(|_| true);
    assert_eq!(with["routes"][0]["backends"][0]["host"], "api.typesafe.ai:443");
    assert_eq!(with["routes"][0]["backends"][0]["policies"]["backendAuth"]["key"], "$TYPESAFE_API_KEY");
    assert_eq!(with["routes"][0]["policies"]["urlRewrite"]["authority"]["full"], "api.typesafe.ai");
    assert!(config.gateway_config_with(|_| false)["routes"].as_array().unwrap().is_empty());
}
