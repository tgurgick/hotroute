//! The learning loop end to end, against a stand-in for the gateway that
//! answers model calls and serves a request log the way agentgateway does.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use hotroute::capture::{Signal, Store};
use hotroute::config::Config;
use hotroute::judge::Judgment;
use hotroute::replay::{self, Run, Selection};
use hotroute::served::{self, Served};
use hotroute::server::{self, App};
use hotroute::table::Tables;
use hotroute::{apply, report, up};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

/// What each model says when called. Keyed by model name.
type Voices = Arc<Mutex<HashMap<String, Value>>>;

#[derive(Clone, Default)]
struct FakeGateway {
    logs: Arc<Mutex<Vec<Value>>>,
    voices: Voices,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
}

fn tool_call(command: &str) -> Value {
    json!([{"role": "assistant", "parts": [
        {"type": "toolCall", "id": "c9", "name": "bash", "arguments": {"command": command}}]}])
}

fn text(t: &str) -> Value {
    json!([{"role": "assistant", "parts": [{"type": "text", "text": t}]}])
}

impl FakeGateway {
    fn log(&self, trace_id: &str, model: &str, response: &Value, status: i64) {
        let id = format!("log-{}", self.logs.lock().unwrap().len());
        self.logs.lock().unwrap().push(json!({
            "id": id, "traceId": trace_id, "httpStatus": status, "error": null,
            "durationMs": 1200, "cost": null, "hasPayload": true,
            "genAi": {"requestModel": model, "providerName": "anthropic"},
            "usage": {"inputTokens": 1000, "outputTokens": 100, "totalTokens": 1100},
            "attributes": {"gen_ai.response.finish_reasons": ["stop"],
                           "gen_ai.usage.cache_read.input_tokens": 800,
                           "agw.ai.time_to_first_token": 0.25},
            "payload": {"responseCompletion": response},
        }));
    }

    fn say(&self, model: &str, response: Value) {
        self.voices.lock().unwrap().insert(model.into(), response);
    }

    async fn start(self) -> u16 {
        async fn model_call(State(gw): State<FakeGateway>, headers: HeaderMap, Json(body): Json<Value>) -> Json<Value> {
            let model = body["model"].as_str().unwrap_or("").to_string();
            gw.calls.lock().unwrap().push((model.clone(), body.clone()));
            // The judge: prefers whichever answer contains the word GOOD.
            if let Some(prompt) = body["messages"][0]["content"].as_str().filter(|p| p.contains("Response A:")) {
                let a = prompt.split("Response A:").nth(1).unwrap().split("Response B:").next().unwrap();
                let b = prompt.split("Response B:").nth(1).unwrap();
                let winner = match (a.contains("GOOD"), b.contains("GOOD")) {
                    (true, false) => "A",
                    (false, true) => "B",
                    _ => "tie",
                };
                let content = format!("Here you go: {{\"winner\": \"{winner}\", \"reason\": \"it is the GOOD one\"}}");
                return Json(json!({"choices": [{"message": {"role": "assistant", "content": content}}]}));
            }
            let trace = headers["traceparent"].to_str().unwrap().split('-').nth(1).unwrap().to_string();
            let voice = gw.voices.lock().unwrap().get(&model).cloned().unwrap_or_else(|| text("ok"));
            gw.log(&trace, &model, &voice, 200);
            Json(json!({}))
        }
        async fn search(State(gw): State<FakeGateway>, Json(q): Json<Value>) -> Json<Value> {
            let wanted = q["filters"]["traceId"].as_str().unwrap_or("");
            let logs: Vec<Value> = gw.logs.lock().unwrap().iter().filter(|l| l["traceId"] == wanted).cloned()
                .map(|mut l| { l.as_object_mut().unwrap().remove("payload"); l }).collect();
            Json(json!({"logs": logs, "nextCursor": null}))
        }
        async fn get(State(gw): State<FakeGateway>, Json(q): Json<Value>) -> Json<Value> {
            let log = gw.logs.lock().unwrap().iter().find(|l| l["id"] == q["id"]).cloned();
            Json(json!({"log": log}))
        }
        let router = Router::new()
            .route("/v1/messages", post(model_call))
            .route("/v1/chat/completions", post(model_call))
            .route("/api/logs/search", post(search))
            .route("/api/logs/get", post(get))
            .with_state(self);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        port
    }
}

fn config_text(dir: &Path, port: u16, capture: &str, judge: bool) -> String {
    format!(
        r#"# my routes
[server]
data_dir = "{}"
capture = "{capture}"

[gateway]
port = {port}
admin_port = {port}

[models.small]
provider = "anthropic"
model = "claude-haiku-5-5"
input_price = 1.0
output_price = 5.0

[models.big]
provider = "anthropic"
model = "claude-sonnet-5-6"
input_price = 3.0
output_price = 15.0

[models.other]
provider = "openAI"
model = "gpt-5.4-mini"

# the strong route, for when it matters
[routes.strong]
engine = "alias"
model = "big"
{}"#,
        dir.join("data").display(),
        if judge { "\n[judge]\nmodel = \"big\"\n" } else { "" }
    )
}

struct Rig {
    dir: tempfile::TempDir,
    config_path: PathBuf,
    tables: Arc<Tables>,
    app: App,
    gateway: FakeGateway,
}

impl Rig {
    async fn new(capture: &str, judge: bool) -> Self {
        let gateway = FakeGateway::default();
        let port = gateway.clone().start().await;
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("hotroute.toml");
        std::fs::write(&config_path, config_text(dir.path(), port, capture, judge)).unwrap();
        let tables = Tables::open(&config_path).unwrap();
        let app = up::build_app(Arc::clone(&tables), true).unwrap();
        Self { dir, config_path, tables, app, gateway }
    }

    fn config(&self) -> Config {
        self.tables.current().config.clone()
    }

    fn store(&self) -> Store {
        Store::open(&self.config().server.data_dir).unwrap()
    }

    /// One live turn: the decision call, then the gateway's record of the answer.
    async fn turn(&self, n: usize, session: &str, messages: Value, answer: &Value) -> Value {
        let trace = format!("{:032x}", 0xabc000 + n);
        let request = json!({"model": "strong", "max_tokens": 512, "stream": true,
            "system": "You are a coding agent.", "tools": [{"name": "bash", "input_schema": {"type": "object"}}],
            "messages": messages});
        let body = json!({"path": "/v1/messages", "request": request}).to_string();
        let call = Request::post("/v1/decision")
            .header("content-type", "application/json")
            .header("traceparent", format!("00-{trace}-00f067aa0ba902b7-01"))
            .header("x-hr-session", session)
            .header("x-hr-client", "claude-cli/2.1.269")
            .body(Body::from(body))
            .unwrap();
        let response = server::router(self.app.clone()).oneshot(call).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let reply: Value = serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
        self.app.recorder.flush().await;
        self.gateway.log(&trace, reply["selected"]["model"].as_str().unwrap(), answer, 200);
        reply
    }

    async fn served_count(&self, want: usize) -> HashMap<String, Served> {
        for _ in 0..80 {
            let map = served::by_id(&self.store()).unwrap();
            if map.len() >= want {
                return map;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the gateway's records never arrived");
    }
}

fn ask(text: &str) -> Value {
    json!([{"role": "user", "content": text}])
}

fn session(n: usize) -> String {
    format!("7b0c1f0e-6a52-4d0b-9a55-{n:012x}")
}

#[tokio::test]
async fn learns_from_use_replays_reports_applies_and_undoes() {
    let rig = Rig::new("content", false).await;
    let store = rig.store();
    let ls = tool_call("ls docs");

    // Six turns of docs work answered by the big model, in six sessions.
    for n in 0..6 {
        let reply = rig.turn(n, &session(n), ask("Update the README docs for install."), &ls).await;
        assert_eq!(reply["selected"]["model"], "big");
        assert_eq!(reply["task_type"], "docs");
    }
    // A seventh, in the first session, reports that the tool call failed.
    let follow_up = json!([
        {"role": "user", "content": "Update the README docs for install."},
        {"role": "assistant", "content": [{"type": "tool_use", "id": "c9", "name": "bash", "input": {"command": "ls docs"}}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "c9", "is_error": true, "content": "ls: docs: No such file or directory"}]}]);
    rig.turn(6, &session(0), follow_up, &ls).await;

    // What each model did arrives from the gateway's log, joined by trace id.
    let served = rig.served_count(7).await;
    let turns = store.read_turns().unwrap();
    assert_eq!(turns.len(), 7);
    let first = &served[&turns[0].turn_id];
    assert_eq!((first.subject.as_str(), first.status.as_str(), first.model.as_deref()), ("turn", "ok", Some("big")));
    assert_eq!((first.input_tokens, first.output_tokens, first.cache_read_tokens), (Some(1000), Some(100), Some(800)));
    assert_eq!(first.ttft_ms, Some(250.0));
    // Priced from the config: 1000 in at $3 per million, 100 out at $15.
    assert_eq!(first.cost_source.as_deref(), Some("config"));
    assert!((first.cost_usd.unwrap() - 0.0045).abs() < 1e-9);
    assert_eq!(store.get_blob("local", first.response_ref.as_deref().unwrap()).unwrap(), ls);

    // The failed tool call is a signal against the turn that made it.
    let signals: Vec<Signal> = store.read_all("signals").unwrap();
    let errors: Vec<&Signal> = signals.iter().filter(|s| s.kind == "tool_error").collect();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].turn_id, turns[0].turn_id);

    // Replay all seven docs turns to the small model, which takes the same action.
    rig.gateway.say("small", ls.clone());
    let selection = Selection { route: Some("strong".into()), task: Some("docs".into()), turn: None, last: 20 };
    let outcomes = replay::run(&rig.config(), &store, &selection, "small").await.unwrap();
    assert_eq!(outcomes.len(), 7);
    for o in &outcomes {
        assert_eq!(o.served.status, "ok");
        assert_eq!(o.judgments.len(), 1);
        assert_eq!(o.judgments[0].verdict, "same_action", "{}", o.judgments[0].reason);
        assert!(o.run.transform.contains(&"stream: off".to_string()));
    }
    // Replays went straight to the model: no new turns, and the request the
    // model received is the stored one with only the model and stream changed.
    assert_eq!(store.read_turns().unwrap().len(), 7);
    let (model, sent) = rig.gateway.calls.lock().unwrap().last().cloned().unwrap();
    assert_eq!(model, "small");
    assert_eq!(sent["stream"], false);
    assert_eq!(sent["system"], "You are a coding agent.");
    assert_eq!(store.read_all::<Run>("runs").unwrap().len(), 7);
    assert_eq!(store.read_all::<Judgment>("judgments").unwrap().len(), 7);

    // Replaying the same turns again does not count them twice.
    replay::run(&rig.config(), &store, &selection, "small").await.unwrap();
    assert_eq!(store.read_all::<Run>("runs").unwrap().len(), 14);

    // The report names the change, the evidence and how sure it is.
    let built = report::build(&store).unwrap();
    println!("{}", built.text);
    assert_eq!(built.suggestions.len(), 1);
    let s = &built.suggestions[0];
    assert_eq!(s.id, "strong/docs/small");
    assert_eq!((s.held, s.judged, s.confidence), (7, 7, "low"));
    assert!((s.cost_ratio.unwrap() - 1.0 / 3.0).abs() < 0.01);
    assert!(built.text.contains("1 of 1 (100%)"), "tool failure rate missing");
    assert!(built.text.contains("did as well on 7 of 7 replayed turns, at 33% of the cost"));
    assert!(built.text.contains("hotroute apply strong/docs/small"));
    assert!(built.text.contains("Replay more turns before relying on this"));

    // Apply it: docs work now goes to the small model; other work does not.
    let message = apply::apply(&rig.config_path, "strong/docs/small").unwrap();
    assert!(message.contains("hotroute undo"));
    assert!(rig.tables.reload());
    let file = std::fs::read_to_string(&rig.config_path).unwrap();
    assert!(file.contains("# the strong route, for when it matters") && file.contains("# my routes"));
    let docs = rig.turn(7, &session(7), ask("Update the README docs again."), &ls).await;
    assert_eq!((docs["selected"]["model"].as_str(), docs["reason"].as_str()), (Some("small"), Some("task_rule")));
    let debugging = rig.turn(8, &session(8), ask("Why is the build failing?"), &ls).await;
    assert_eq!(debugging["selected"]["model"], "big");
    let pinned = store.read_turns().unwrap().into_iter().find(|t| t.decision.reason == "task_rule").unwrap();
    assert!(pinned.decision.pinned);
    assert_eq!(pinned.decision.engine, "rule");

    // A change that would not load is refused and leaves the file alone.
    assert!(apply::apply(&rig.config_path, "strong/docs/nonexistent").is_err());
    assert!(apply::apply(&rig.config_path, "strong/gardening/small").is_err());
    assert_eq!(std::fs::read_to_string(&rig.config_path).unwrap(), file);

    // Undo: back to the file as it was, byte for byte.
    apply::undo(&rig.config_path).unwrap();
    assert_eq!(
        std::fs::read_to_string(&rig.config_path).unwrap(),
        config_text(rig.dir.path(), rig.config().gateway.port, "content", false)
    );
    assert!(rig.tables.reload());
    let docs = rig.turn(9, &session(9), ask("Update the README docs once more."), &ls).await;
    assert_eq!(docs["selected"]["model"], "big");
    assert!(apply::undo(&rig.config_path).is_err(), "nothing left to undo");
}

#[tokio::test]
async fn the_report_says_keep_when_the_candidate_does_worse_and_wait_when_data_is_thin() {
    let rig = Rig::new("content", false).await;
    let store = rig.store();
    for n in 0..6 {
        rig.turn(n, &session(n), ask("Fix the crash in the parser."), &tool_call("cargo test")).await;
    }
    for n in 6..9 {
        rig.turn(n, &session(n), ask("Add tests for the parser."), &tool_call("cargo test")).await;
    }
    rig.served_count(9).await;

    // On debugging the small model wanders off; on tests it agrees, 3 times only.
    rig.gateway.say("small", text("I think it is probably fine."));
    let debugging = Selection { task: Some("debugging".into()), last: 6, ..Default::default() };
    replay::run(&rig.config(), &store, &debugging, "small").await.unwrap();
    rig.gateway.say("small", tool_call("cargo test"));
    let tests = Selection { task: Some("tests".into()), last: 3, ..Default::default() };
    replay::run(&rig.config(), &store, &tests, "small").await.unwrap();

    let built = report::build(&store).unwrap();
    println!("{}", built.text);
    assert!(built.suggestions.is_empty());
    assert!(built.text.contains("strong / debugging: keep big. small did worse on 6 of 6"));
    assert!(built.text.contains("where it did worse: the original called `bash`; the candidate answered in text"));
    assert!(built.text.contains("strong / tests: only 3 judged turns for small, too few to say"));
}

#[tokio::test]
async fn a_judge_model_ranks_text_answers_whichever_order_it_sees_them() {
    let rig = Rig::new("content", true).await;
    let store = rig.store();
    // Structure cannot rank two text answers; the judge model can.
    for n in 0..4 {
        rig.turn(n, &session(n), ask("What is a route table?"), &text("An original answer.")).await;
    }
    for n in 4..8 {
        rig.turn(n, &session(n), ask("What is a route table?"), &text("The GOOD original answer.")).await;
    }
    rig.served_count(8).await;

    rig.gateway.say("small", text("The GOOD candidate answer."));
    let first_four = Selection { last: 8, ..Default::default() };
    let outcomes = replay::run(&rig.config(), &store, &first_four, "small").await.unwrap();
    let verdicts: Vec<(String, String)> = outcomes
        .iter()
        .map(|o| (o.judgments[0].verdict.clone(), o.judgments[1].verdict.clone()))
        .collect();
    // Only the candidate is GOOD in the first four; both are in the last four.
    for v in &verdicts[..4] {
        assert_eq!(v, &("both_text".to_string(), "candidate_better".to_string()));
    }
    for v in &verdicts[4..] {
        assert_eq!(v.1, "tie");
    }
    assert!(outcomes.iter().all(|o| o.judgments[1].judge == "model:big"));

    rig.gateway.say("small", text("A plain candidate answer."));
    let last_four = Selection { last: 4, ..Default::default() };
    let outcomes = replay::run(&rig.config(), &store, &last_four, "small").await.unwrap();
    assert!(outcomes.iter().all(|o| o.judgments[1].verdict == "original_better"));
}

#[tokio::test]
async fn metadata_capture_keeps_usage_and_signals_but_cannot_be_replayed() {
    let rig = Rig::new("metadata", false).await;
    let store = rig.store();
    rig.turn(0, &session(0), ask("Update the docs."), &tool_call("ls")).await;
    let served = rig.served_count(1).await;
    let turn = store.read_turns().unwrap().pop().unwrap();
    let s = &served[&turn.turn_id];
    assert_eq!((s.status.as_str(), s.input_tokens), ("ok", Some(1000)));
    assert!(s.response_ref.is_none(), "a response was stored with capture off");
    assert!(!rig.config().server.data_dir.join("blobs").join("local").exists());
    assert_eq!(turn.features.as_ref().unwrap().task_type, "docs");

    let one = Selection { turn: Some(turn.turn_id[..12].to_string()), last: 1, ..Default::default() };
    let refused = replay::run(&rig.config(), &store, &one, "small").await.err().unwrap().to_string();
    assert!(refused.contains("content was not stored"), "{refused}");
    let any = Selection { last: 5, ..Default::default() };
    assert!(replay::run(&rig.config(), &store, &any, "small").await.is_err());
    assert!(replay::run(&rig.config(), &store, &any, "nope").await.err().unwrap().to_string().contains("not under [models]"));
}

#[tokio::test]
async fn reasoning_is_dropped_only_when_a_replay_crosses_providers() {
    let rig = Rig::new("content", false).await;
    let store = rig.store();
    let with_thinking = json!([
        {"role": "user", "content": "Refactor the parser."},
        {"role": "assistant", "content": [
            {"type": "thinking", "thinking": "plan", "signature": "sig"},
            {"type": "tool_use", "id": "c1", "name": "bash", "input": {"command": "ls"}}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "c1", "content": "src"}]}]);
    rig.turn(0, &session(0), with_thinking, &tool_call("cat src/parser.rs")).await;
    let turn = store.read_turns().unwrap().pop().unwrap();
    let config = rig.config();

    let (same, transform) = replay::prepare(&config, &store, &turn, "small", Some("big")).unwrap();
    assert_eq!(same["messages"][1]["content"].as_array().unwrap().len(), 2);
    assert!(!transform.iter().any(|t| t.contains("reasoning")));

    let (crossed, transform) = replay::prepare(&config, &store, &turn, "other", Some("big")).unwrap();
    assert_eq!(crossed["messages"][1]["content"].as_array().unwrap().len(), 1);
    assert_eq!(crossed["messages"][1]["content"][0]["type"], "tool_use");
    assert!(transform.iter().any(|t| t.contains("reasoning: 1 blocks removed")));
    assert_eq!(crossed["model"], "other");
}
