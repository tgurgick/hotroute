//! Acceptance tests for the first slice. Each test drives the real router in
//! process; nothing is mocked except the gateway, which is the caller.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hotroute::capture::Store;
use hotroute::server::{self, App};
use hotroute::table::Tables;
use hotroute::{trace, up};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn config_text(dir: &Path, capture: &str, fast_model: &str) -> String {
    format!(
        r#"
[server]
data_dir = "{}"
capture = "{capture}"

[models.small]
provider = "anthropic"
model = "claude-haiku-5-5"
api_key_env = "ANTHROPIC_API_KEY"

[models.big]
provider = "anthropic"
model = "claude-sonnet-5-6"
api_key_env = "ANTHROPIC_API_KEY"

[routes.auto]
engine = "libsy"
efficient = ["small"]
capable = ["big"]

[routes.fast]
engine = "alias"
model = "{fast_model}"
"#,
        dir.join("data").display()
    )
}

struct Rig {
    _dir: tempfile::TempDir,
    config: PathBuf,
    tables: Arc<Tables>,
    app: App,
}

impl Rig {
    fn new(capture: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("hotroute.toml");
        std::fs::write(&config, config_text(dir.path(), capture, "small")).unwrap();
        let tables = Tables::open(&config).unwrap();
        let app = up::app(Arc::clone(&tables)).unwrap();
        Self { _dir: dir, config, tables, app }
    }

    fn data(&self) -> PathBuf {
        self.tables.current().config.server.data_dir.clone()
    }

    /// A second process over the same files: nothing carried in memory.
    fn restarted(&self) -> App {
        up::app(Tables::open(&self.config).unwrap()).unwrap()
    }

    fn store(&self) -> Store {
        Store::open(&self.data()).unwrap()
    }
}

async fn decide_on(app: &App, path: &str, session: Option<&str>, request: Value) -> (StatusCode, Value) {
    let mut builder = Request::post("/v1/decision")
        .header("content-type", "application/json")
        .header("traceparent", "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01")
        .header("x-hr-client", "claude-cli/2.1.269 (external, sdk-cli)");
    if let Some(id) = session {
        builder = builder.header("x-hr-session", id);
    }
    let body = json!({ "path": path, "request": request }).to_string();
    let response =
        server::router(app.clone()).oneshot(builder.body(Body::from(body)).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    app.recorder.flush().await;
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn anthropic(model: &str, messages: Value) -> Value {
    json!({
        "model": model,
        "max_tokens": 1024,
        "stream": true,
        "system": [{"type": "text", "text": "You are a coding agent."}],
        "tools": [{"name": "bash", "description": "Run a command",
                   "input_schema": {"type": "object", "properties": {"command": {"type": "string"}}}}],
        "messages": messages,
    })
}

fn plain() -> Value {
    json!([{"role": "user", "content": "Run the tests."}])
}

/// A history in which the same tool has failed three times running.
fn failing() -> Value {
    let mut messages = vec![json!({"role": "user", "content": "Run the tests."})];
    for i in 0..3 {
        messages.push(json!({"role": "assistant", "content": [
            {"type": "tool_use", "id": format!("c{i}"), "name": "bash", "input": {"command": "cargo test"}}]}));
        messages.push(json!({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": format!("c{i}"), "is_error": true,
             "content": "error[E0308]: mismatched types\nerror: could not compile"}]}));
    }
    Value::Array(messages)
}

fn blob_count(data: &Path) -> usize {
    fn walk(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| if e.path().is_dir() { walk(&e.path()) } else { 1 })
                    .sum()
            })
            .unwrap_or(0)
    }
    walk(&data.join("blobs"))
}

#[tokio::test]
async fn decides_for_all_three_request_formats() {
    let rig = Rig::new("metadata");
    let chat = json!({"model": "fast", "messages": [{"role": "user", "content": "hi"}]});
    let messages = anthropic("fast", plain());
    let responses = json!({"model": "fast", "instructions": "Be brief.",
        "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]});
    for (path, body) in [
        ("/v1/chat/completions", chat.clone()),
        ("/v1/messages", messages.clone()),
        ("/v1/responses", responses.clone()),
    ] {
        let (status, reply) = decide_on(&rig.app, path, None, body).await;
        assert_eq!(status, StatusCode::OK, "{path}: {reply}");
        assert_eq!(reply["selected"]["model"], "small", "{path}");
    }
    // The same three through the Switchyard engine.
    for (path, mut body) in
        [("/v1/chat/completions", chat), ("/v1/messages", messages), ("/v1/responses", responses)]
    {
        body["model"] = json!("auto");
        let (status, reply) = decide_on(&rig.app, path, None, body).await;
        assert_eq!(status, StatusCode::OK, "{path}: {reply}");
        assert_eq!(reply["selected"]["model"], "small", "{path}");
    }
}

#[tokio::test]
async fn unknown_route_is_refused() {
    let rig = Rig::new("metadata");
    let (status, reply) = decide_on(&rig.app, "/v1/messages", None, anthropic("nope", plain())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(reply["error"]["message"].as_str().unwrap().contains("nope"));
}

#[tokio::test]
async fn switchyard_engine_moves_up_after_repeated_tool_failure() {
    let rig = Rig::new("metadata");
    let (_, calm) = decide_on(&rig.app, "/v1/messages", Some("s-calm"), anthropic("auto", plain())).await;
    assert_eq!(calm["selected"]["model"], "small");
    let (_, trouble) =
        decide_on(&rig.app, "/v1/messages", Some("s-trouble"), anthropic("auto", failing())).await;
    assert_eq!(trouble["selected"]["model"], "big", "{trouble}");
    assert_ne!(trouble["reason"], calm["reason"]);
}

#[tokio::test]
async fn routing_state_is_held_by_hotroute_and_survives_a_restart() {
    let rig = Rig::new("metadata");
    let (_, first) = decide_on(&rig.app, "/v1/messages", Some("s1"), anthropic("auto", failing())).await;
    assert_eq!(first["selected"]["model"], "big");

    // The state the engine returned is on disk under hotroute's own key.
    let state_files: Vec<_> = std::fs::read_dir(rig.data().join("state")).unwrap().flatten().collect();
    assert_eq!(state_files.len(), 1);
    let saved: Value = serde_json::from_slice(&std::fs::read(state_files[0].path()).unwrap()).unwrap();
    assert_eq!(saved["session_id"], "s1");
    assert_eq!(saved["seq"], 1);
    assert!(saved["engine_state"].is_object(), "{saved}");

    // A new process with nothing in memory: the same session, now with a calm
    // request, is still held on the capable model because the saved state says
    // so. A different session with the same request starts on the small one.
    let fresh = rig.restarted();
    let (_, held) = decide_on(&fresh, "/v1/messages", Some("s1"), anthropic("auto", plain())).await;
    let (_, other) = decide_on(&fresh, "/v1/messages", Some("s2"), anthropic("auto", plain())).await;
    assert_eq!(other["selected"]["model"], "small");
    assert_eq!(held["selected"]["model"], "big", "state was not carried across the restart: {held}");

    let turns = rig.store().read_turns().unwrap();
    let s1: Vec<u64> = turns.iter().filter(|t| t.session_id.as_deref() == Some("s1")).map(|t| t.seq).collect();
    assert_eq!(s1, vec![1, 2]);
}

#[tokio::test]
async fn route_table_reloads_and_rejects_a_bad_file() {
    let rig = Rig::new("metadata");
    let ask = || decide_on(&rig.app, "/v1/messages", None, anthropic("fast", plain()));
    assert_eq!(ask().await.1["selected"]["model"], "small");
    let v1 = rig.tables.current().config.version.clone();

    std::fs::write(&rig.config, config_text(rig._dir.path(), "metadata", "big")).unwrap();
    assert!(rig.tables.reload());
    assert_eq!(ask().await.1["selected"]["model"], "big");
    let v2 = rig.tables.current().config.version.clone();
    assert_ne!(v1, v2);

    // A route naming a model that does not exist.
    std::fs::write(&rig.config, config_text(rig._dir.path(), "metadata", "missing")).unwrap();
    assert!(!rig.tables.reload());
    assert!(rig.tables.last_error().unwrap().contains("missing"));
    assert_eq!(ask().await.1["selected"]["model"], "big");
    assert_eq!(rig.tables.current().config.version, v2);

    // Not TOML at all.
    std::fs::write(&rig.config, "routes = [[[").unwrap();
    assert!(!rig.tables.reload());
    assert_eq!(ask().await.1["selected"]["model"], "big");

    let turns = rig.store().read_turns().unwrap();
    assert_eq!(turns.first().unwrap().decision.route_table_version, v1);
    assert_eq!(turns.last().unwrap().decision.route_table_version, v2);
}

#[tokio::test]
async fn file_watcher_picks_up_a_saved_change() {
    let rig = Rig::new("metadata");
    rig.tables.watch(Duration::from_millis(20));
    tokio::time::sleep(Duration::from_millis(50)).await;
    std::fs::write(&rig.config, config_text(rig._dir.path(), "metadata", "big")).unwrap();
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (_, reply) = decide_on(&rig.app, "/v1/messages", None, anthropic("fast", plain())).await;
        if reply["selected"]["model"] == "big" {
            return;
        }
    }
    panic!("the saved change never took effect");
}

#[tokio::test]
async fn content_capture_stores_once_and_rebuilds_the_request_exactly() {
    let rig = Rig::new("content");
    let store = rig.store();

    let first = anthropic("auto", failing());
    decide_on(&rig.app, "/v1/messages", Some("cap"), first.clone()).await;
    let turns = store.read_turns().unwrap();
    assert_eq!(turns.len(), 1);
    let turn = &turns[0];
    assert!(turn.replayable);
    assert_eq!(turn.message_refs.len(), 7);
    assert_eq!(turn.trace_id.as_deref(), Some("4bf92f3577b34da6a3ce929d0e0e4736"));
    assert_eq!(turn.envelope.as_ref().unwrap(), &json!({"model": "auto", "max_tokens": 1024, "stream": true}));
    assert_eq!(store.rebuild_request(turn).unwrap(), first);
    // Seven messages, one tool set and one system prompt.
    let after_first = blob_count(&rig.data());
    assert_eq!(after_first, 9);

    // The next turn repeats the history and adds two messages: two new blobs.
    let mut second = first.clone();
    let messages = second["messages"].as_array_mut().unwrap();
    messages.push(json!({"role": "assistant", "content": "Trying another way."}));
    messages.push(json!({"role": "user", "content": "ok"}));
    decide_on(&rig.app, "/v1/messages", Some("cap"), second.clone()).await;
    assert_eq!(blob_count(&rig.data()), after_first + 2);
    let turns = store.read_turns().unwrap();
    assert_eq!(turns[1].seq, 2);
    assert_eq!(store.rebuild_request(&turns[1]).unwrap(), second);
    assert_ne!(turns[0].prefix_hash, turns[1].prefix_hash);

    // The other two formats rebuild too.
    let chat = json!({"model": "fast", "temperature": 0.2, "tools": [{"type": "function", "function": {"name": "f"}}],
        "messages": [{"role": "system", "content": "s"}, {"role": "user", "content": "hi"}]});
    let responses = json!({"model": "fast", "instructions": "Be brief.", "store": false,
        "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]});
    let stateful = json!({"model": "fast", "previous_response_id": "resp_1", "input": "and then?"});
    decide_on(&rig.app, "/v1/chat/completions", None, chat.clone()).await;
    decide_on(&rig.app, "/v1/responses", None, responses.clone()).await;
    decide_on(&rig.app, "/v1/responses", None, stateful.clone()).await;
    let turns = store.read_turns().unwrap();
    assert_eq!(store.rebuild_request(&turns[2]).unwrap(), chat);
    assert_eq!(store.rebuild_request(&turns[3]).unwrap(), responses);
    assert_eq!(turns[3].system_ref.is_some(), true);
    // A request that leans on state kept by the provider cannot be replayed.
    assert!(!turns[4].replayable);
    assert_eq!(turns[4].not_replayable_reason.as_deref(), Some("server_side_state"));
    assert_eq!(store.rebuild_request(&turns[4]).unwrap(), stateful);
}

#[tokio::test]
async fn secrets_are_masked_before_anything_is_stored() {
    let rig = Rig::new("content");
    let key = format!("sk-ant-{}", "Zz9".repeat(12));
    let body = anthropic("fast", json!([{"role": "user", "content": format!("use {key} to log in")}]));
    decide_on(&rig.app, "/v1/messages", Some("sec"), body).await;

    let store = rig.store();
    let turn = store.read_turns().unwrap().pop().unwrap();
    assert_eq!(turn.checks.masked, 1);
    let rebuilt = store.rebuild_request(&turn).unwrap().to_string();
    assert!(rebuilt.contains("[masked:anthropic_key]"));

    // Nothing under the data directory holds the key, compressed or not.
    fn files(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() { files(&e.path(), out) } else { out.push(e.path()) }
        }
    }
    let mut all = Vec::new();
    files(&rig.data(), &mut all);
    assert!(all.len() >= 4);
    for path in all {
        let raw = std::fs::read(&path).unwrap();
        let text = if path.to_string_lossy().contains("/blobs/") {
            use std::io::Read;
            let mut s = String::new();
            flate2::read::GzDecoder::new(&raw[..]).read_to_string(&mut s).unwrap();
            s
        } else {
            String::from_utf8_lossy(&raw).into_owned()
        };
        assert!(!text.contains(&key), "{} holds the key", path.display());
    }
}

#[tokio::test]
async fn metadata_capture_stores_no_content() {
    let rig = Rig::new("metadata");
    decide_on(&rig.app, "/v1/messages", Some("m"), anthropic("auto", failing())).await;
    assert_eq!(blob_count(&rig.data()), 0);
    let store = rig.store();
    let turn = store.read_turns().unwrap().pop().unwrap();
    assert!(!turn.replayable);
    assert_eq!(turn.not_replayable_reason.as_deref(), Some("capture_off"));
    assert!(turn.message_refs.is_empty() && turn.system_ref.is_none() && turn.tools_ref.is_none());
    assert!(turn.request_bytes > 500);
    assert!(store.rebuild_request(&turn).is_err());
    let line = std::fs::read_to_string(rig.data().join("turns").join(format!("{}.jsonl", &turn.ts[..10]))).unwrap();
    assert!(!line.contains("could not compile"), "request content leaked into the turn record");
}

#[tokio::test]
async fn trace_explains_a_turn() {
    let rig = Rig::new("metadata");
    let (_, reply) = decide_on(&rig.app, "/v1/messages", Some("t1"), anthropic("auto", failing())).await;
    decide_on(&rig.app, "/v1/messages", Some("t2"), anthropic("fast", plain())).await;
    let store = rig.store();

    let latest = trace::render(&store, None).unwrap();
    assert!(latest.contains("Asked for  fast"), "{latest}");
    assert!(latest.contains("Sent to    small"));
    assert!(latest.contains("fixed name"));

    let id = reply["turn_id"].as_str().unwrap();
    let by_id = trace::render(&store, Some(&id[..14])).unwrap();
    assert!(by_id.contains("Asked for  auto"), "{by_id}");
    assert!(by_id.contains("Sent to    big"));
    assert!(by_id.contains("claude-code 2.1.269"));
    assert!(by_id.contains("libsy / auto"));
    assert!(by_id.contains("4bf92f3577b34da6a3ce929d0e0e4736"));

    assert!(trace::render(&store, Some("zzzz")).is_err());
    assert_eq!(trace::list(&store, 20).unwrap().lines().count(), 2);
}

#[test]
fn gateway_config_names_keys_by_variable_and_has_a_route_per_virtual_model() {
    let dir = tempfile::tempdir().unwrap();
    let config = hotroute::config::Config::parse(&config_text(dir.path(), "metadata", "small")).unwrap();
    let gateway = config.gateway_config();
    let text = gateway.to_string();
    assert!(text.contains("$ANTHROPIC_API_KEY"));
    let names: Vec<&str> =
        gateway["llm"]["virtualModels"].as_array().unwrap().iter().map(|v| v["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["auto", "fast"]);
    assert_eq!(gateway["llm"]["models"][0]["name"], "big");
    assert_eq!(gateway["llm"]["models"][0]["params"]["model"], "claude-sonnet-5-6");
    assert_eq!(
        gateway["llm"]["virtualModels"][0]["routing"]["callout"]["host"],
        "http://127.0.0.1:4710/v1/decision"
    );
}

fn ask(text: &str) -> Value {
    json!([{"role": "user", "content": text}])
}

fn add_to_config(rig: &Rig, text: &str) {
    let mut config = std::fs::read_to_string(&rig.config).unwrap();
    config.push_str(text);
    std::fs::write(&rig.config, config).unwrap();
    assert!(rig.tables.reload());
}

#[tokio::test]
async fn a_session_stays_on_its_model_and_a_new_session_follows_the_rule() {
    let rig = Rig::new("metadata");
    add_to_config(&rig, "\n[routes.work]\nengine = \"alias\"\nmodel = \"big\"\nby_task = { docs = \"small\" }\n");

    // Docs work starts the session on the small model.
    let (_, first) =
        decide_on(&rig.app, "/v1/messages", Some("p1"), anthropic("work", ask("Update the README docs."))).await;
    assert_eq!((first["selected"]["model"].as_str(), first["reason"].as_str()), (Some("small"), Some("task_rule")));

    // The next turn is debugging, which the route sends to the big model. The
    // session is seconds old, so its cache is warm and it stays where it is.
    let (_, second) =
        decide_on(&rig.app, "/v1/messages", Some("p1"), anthropic("work", ask("Why is the build failing?"))).await;
    assert_eq!((second["selected"]["model"].as_str(), second["reason"].as_str()), (Some("small"), Some("session_pin")));

    // A new session with the same request goes where the route says.
    let (_, other) =
        decide_on(&rig.app, "/v1/messages", Some("p2"), anthropic("work", ask("Why is the build failing?"))).await;
    assert_eq!(other["selected"]["model"], "big");

    let turns = rig.store().read_turns().unwrap();
    let held = turns.iter().find(|t| t.decision.reason == "session_pin").unwrap();
    let note = held.decision.pin.as_ref().unwrap();
    assert_eq!((note["state"].as_str(), note["wanted"].as_str()), (Some("held"), Some("big")));
    assert!(!held.decision.pinned, "a held turn was not decided by the rule");
    let text = trace::render(&rig.store(), Some(&held.turn_id)).unwrap();
    assert!(text.contains("cache warm"), "{text}");

    // With pinning off for the route, the same session moves at once.
    add_to_config(&rig, "pin = \"off\"\n");
    let (_, third) =
        decide_on(&rig.app, "/v1/messages", Some("p1"), anthropic("work", ask("Why is the build failing?"))).await;
    assert_eq!(third["selected"]["model"], "big");
}

#[tokio::test]
async fn a_pin_does_not_stop_the_engine_moving_up_after_trouble() {
    let rig = Rig::new("metadata");
    let (_, calm) = decide_on(&rig.app, "/v1/messages", Some("u1"), anthropic("auto", plain())).await;
    assert_eq!(calm["selected"]["model"], "small");
    let (_, trouble) = decide_on(&rig.app, "/v1/messages", Some("u1"), anthropic("auto", failing())).await;
    assert_eq!(trouble["selected"]["model"], "big", "{trouble}");

    let turns = rig.store().read_turns().unwrap();
    let note = turns.last().unwrap().decision.pin.clone().unwrap();
    assert_eq!((note["state"].as_str(), note["why"].as_str()), (Some("switched"), Some("moved_up")));
}
