//! Importing past chats, from made-up transcripts in the two tools' formats.

use hotroute::capture::{Store, Turn};
use hotroute::config::Config;
use hotroute::import::{self, Options};
use hotroute::served;
use serde_json::{Value, json};

fn now() -> String {
    time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).unwrap()
}

fn lines(rows: &[Value]) -> String {
    rows.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n")
}

struct Rig {
    dir: tempfile::TempDir,
    config: Config,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hotroute.toml");
        std::fs::write(&path, format!(
            "[server]\ndata_dir = \"{}\"\n[models.big]\nprovider = \"anthropic\"\nmodel = \"claude-big-1\"\ninput_price = 1.0\noutput_price = 2.0\n[routes.code]\nengine = \"alias\"\nmodel = \"big\"\n",
            dir.path().join("data").display()
        )).unwrap();

        let ts = now();
        let user = |uuid: &str, content: Value| json!({ "type": "user", "uuid": uuid, "sessionId": "s1", "version": "9.9", "timestamp": ts, "message": { "role": "user", "content": content } });
        let said = |id: &str, block: Value| json!({ "type": "assistant", "sessionId": "s1", "timestamp": ts, "message": { "id": id, "model": "claude-big-1-20270101", "role": "assistant", "content": [block], "usage": { "input_tokens": 10, "cache_read_input_tokens": 90, "cache_creation_input_tokens": 0, "output_tokens": 5 } } });
        let claude = dir.path().join("claude/project");
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::write(claude.join("s1.jsonl"), lines(&[
            user("u1", json!("Fix the failing test in parser.rs, my key is sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")),
            said("m1", json!({ "type": "thinking", "thinking": "hmm", "signature": "x" })),
            said("m1", json!({ "type": "text", "text": "Looking." })),
            said("m1", json!({ "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "cargo test" }, "caller": {} })),
            user("r1", json!([{ "type": "tool_result", "tool_use_id": "t1", "content": "1 failed" }])),
            said("m2", json!({ "type": "text", "text": "Fixed it." })),
            // Interrupted: a call that never got its result.
            said("m3", json!({ "type": "tool_use", "id": "t2", "name": "Read", "input": {} })),
            user("u2", json!("Now explain why it failed")),
            said("m4", json!({ "type": "text", "text": "Off by one." })),
            json!({ "type": "user", "isSidechain": true, "uuid": "x", "sessionId": "s1", "timestamp": ts, "message": { "role": "user", "content": "a helper's prompt" } }),
        ])).unwrap();

        let codex = dir.path().join("codex/2027/01/01");
        std::fs::create_dir_all(&codex).unwrap();
        let item = |payload: Value| json!({ "timestamp": ts, "type": "response_item", "payload": payload });
        std::fs::write(codex.join("rollout.jsonl"), lines(&[
            json!({ "timestamp": ts, "type": "session_meta", "payload": { "id": "c1", "cli_version": "1.2", "base_instructions": { "text": "You are Codex." } } }),
            json!({ "timestamp": ts, "type": "turn_context", "payload": { "model": "gpt-x" } }),
            json!({ "timestamp": ts, "type": "event_msg", "payload": { "type": "task_started", "turn_id": "k1" } }),
            item(json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Write docs for the readme" }] })),
            item(json!({ "type": "reasoning", "encrypted_content": "zzz" })),
            item(json!({ "type": "custom_tool_call", "call_id": "c-1", "name": "shell", "input": "ls" })),
            json!({ "timestamp": ts, "type": "token_usage_record", "payload": { "usage": { "input_tokens": 50, "cached_input_tokens": 20, "output_tokens": 7 } } }),
            item(json!({ "type": "custom_tool_call_output", "call_id": "c-1", "output": [{ "type": "input_text", "text": "README.md" }] })),
            item(json!({ "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "Done." }] })),
            json!({ "timestamp": ts, "type": "event_msg", "payload": { "type": "task_started", "turn_id": "k2" } }),
            item(json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Thanks, now review it" }] })),
            item(json!({ "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "Looks fine." }] })),
        ])).unwrap();
        Self { config: Config::load(&path).unwrap(), dir }
    }

    fn options(&self, dry_run: bool) -> Options {
        Options {
            source: "all".into(), days: 30, max: 100, max_chars: 400_000, route: None, dry_run,
            claude_dir: self.dir.path().join("claude"), codex_dir: self.dir.path().join("codex"),
        }
    }
}

#[test]
fn past_chats_become_turns_that_can_be_replayed() {
    let rig = Rig::new();
    let store = Store::open(&rig.config.server.data_dir).unwrap();

    let dry = import::run(&rig.config, &store, &rig.options(true)).unwrap();
    assert_eq!((dry.found, dry.imported), (4, 4));
    assert!(store.read_turns().unwrap().is_empty(), "a dry run stores nothing");

    let done = import::run(&rig.config, &store, &rig.options(false)).unwrap();
    assert_eq!(done.imported, 4);
    assert_eq!(done.by_source["claude-code"], 2);
    assert_eq!(done.by_model["big"], 2, "a dated model id maps to its name under [models]");
    assert_eq!(done.unknown_models.iter().collect::<Vec<_>>(), vec!["gpt-x"]);

    let turns: Vec<Turn> = store.read_turns().unwrap();
    let answers = served::by_id(&store).unwrap();
    assert!(turns.iter().all(|t| t.replayable && t.decision.engine == "import" && t.decision.route == "code"));

    // The first Claude Code turn: just the prompt, with the key masked.
    let first = turns.iter().find(|t| t.wire_format == "anthropic_messages" && t.message_refs.len() == 1).unwrap();
    let request = store.rebuild_request(first).unwrap();
    assert!(!request.to_string().contains("sk-ant-api03-AAAA"));
    assert_eq!(first.features.as_ref().unwrap().task_type, "debugging");
    let answer = &answers[&first.turn_id];
    assert_eq!((answer.input_tokens, answer.cache_read_tokens, answer.output_tokens), (Some(100), Some(90), Some(5)));
    assert!((answer.cost_usd.unwrap() - 0.00011).abs() < 1e-9);
    let parts = store.get_blob("local", answer.response_ref.as_deref().unwrap()).unwrap();
    assert_eq!(parts[0]["parts"].as_array().unwrap().iter().map(|p| p["type"].as_str().unwrap()).collect::<Vec<_>>(), vec!["text", "toolCall"]);

    // The second: history without reasoning or the call that got no result, tools rebuilt by name.
    let second = turns.iter().find(|t| t.wire_format == "anthropic_messages" && t.message_refs.len() > 1).unwrap();
    let request = store.rebuild_request(second).unwrap();
    let text = request.to_string();
    assert!(!text.contains("thinking") && !text.contains("\"t2\"") && !text.contains("caller"));
    assert_eq!(request["tools"][0]["name"], "Bash");
    let roles: Vec<&str> = request["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, vec!["user", "assistant", "user", "assistant", "user"]);

    // Codex: instructions kept, reasoning dropped, the call and its result both present in the later turn.
    let codex: Vec<&Turn> = turns.iter().filter(|t| t.wire_format == "openai_responses").collect();
    assert_eq!(codex.len(), 2);
    let later = store.rebuild_request(codex.iter().max_by_key(|t| t.message_refs.len()).unwrap()).unwrap();
    assert_eq!(later["instructions"], "You are Codex.");
    let kinds: Vec<&str> = later["input"].as_array().unwrap().iter().map(|i| i["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, vec!["message", "custom_tool_call", "custom_tool_call_output", "message", "message"]);
    let earlier = codex.iter().min_by_key(|t| t.message_refs.len()).unwrap();
    assert_eq!(answers[&earlier.turn_id].input_tokens, Some(50));

    // Again: nothing new.
    let again = import::run(&rig.config, &store, &rig.options(false)).unwrap();
    assert_eq!((again.imported, again.already_imported), (0, 4));
    assert_eq!(store.read_turns().unwrap().len(), 4);
}
