//! Session rollups: cost, cache and the cause of each cold turn.

use std::collections::HashMap;

use hotroute::capture::{self, DecisionRecord, SessionRecord, Turn};
use hotroute::served::Served;
use hotroute::sessions::{self, Cold};
use serde_json::json;

fn turn(id: &str, session: &str, seq: u64, ts: &str, model: &str, messages: &[&str]) -> Turn {
    let mut t = capture::new_turn(
        id.into(),
        "anthropic_messages",
        "/v1/messages",
        DecisionRecord {
            route: "code".into(),
            route_table_version: "v".into(),
            engine: "alias".into(),
            algorithm: None,
            selected_model: model.into(),
            fallbacks: Vec::new(),
            reason: "alias".into(),
            evidence: json!({}),
            pinned: false,
            pin: None,
            decision_ms: 0.1,
            decision_calls: Vec::new(),
        },
    );
    t.session_id = Some(session.into());
    t.seq = seq;
    t.ts = ts.into();
    t.system_ref = Some("sys".into());
    t.tools_ref = Some("tools".into());
    t.message_refs = messages.iter().map(|m| m.to_string()).collect();
    t
}

fn served(id: &str, model: &str, input: u64, read: u64, cost: Option<f64>) -> (String, Served) {
    let s = Served {
        id: id.into(),
        subject: "turn".into(),
        model: Some(model.into()),
        status: "ok".into(),
        input_tokens: Some(input),
        output_tokens: Some(100),
        cache_read_tokens: Some(read),
        cache_write_tokens: Some(input - read),
        cost_usd: cost,
        ..Default::default()
    };
    (id.to_string(), s)
}

#[test]
fn a_session_adds_up_and_each_cold_turn_gets_its_cause() {
    let turns = vec![
        // First turn: nothing to read yet, so not cold.
        turn("t1", "s", 1, "2026-01-01T10:00:00Z", "sonnet", &["a"]),
        // Warm: most of the input is read from cache.
        turn("t2", "s", 2, "2026-01-01T10:00:30Z", "sonnet", &["a", "b"]),
        // The model changed.
        turn("t3", "s", 3, "2026-01-01T10:01:00Z", "haiku", &["a", "b", "c"]),
        // Ten minutes idle, past a five minute cache.
        turn("t4", "s", 4, "2026-01-01T10:11:00Z", "haiku", &["a", "b", "c", "d"]),
        // The earlier messages were rewritten (for example compacted).
        turn("t5", "s", 5, "2026-01-01T10:11:30Z", "haiku", &["summary", "e"]),
        // Nothing explains this one.
        turn("t6", "s", 6, "2026-01-01T10:12:00Z", "haiku", &["summary", "e", "f"]),
        // Too small for a provider to cache: not counted.
        turn("t7", "s", 7, "2026-01-01T10:12:10Z", "haiku", &["summary", "e", "f", "g"]),
    ];
    let mut held = turns[1].clone();
    held.decision.pin = Some(json!({ "state": "held", "wanted": "opus" }));
    let turns: Vec<Turn> = turns.into_iter().map(|t| if t.turn_id == "t2" { held.clone() } else { t }).collect();
    let answered: HashMap<String, Served> = [
        served("t1", "sonnet", 10_000, 0, Some(0.03)),
        served("t2", "sonnet", 12_000, 10_000, Some(0.01)),
        served("t3", "haiku", 14_000, 0, Some(0.02)),
        served("t4", "haiku", 16_000, 0, Some(0.02)),
        served("t5", "haiku", 4_000, 0, Some(0.01)),
        served("t6", "haiku", 5_000, 0, Some(0.01)),
        served("t7", "haiku", 500, 0, Some(0.001)),
    ]
    .into_iter()
    .collect();
    let known = HashMap::from([(
        "s".to_string(),
        SessionRecord {
            session_id: "s".into(),
            harness: "claude-code".into(),
            harness_version: None,
            user: None,
            started_at: "2026-01-01T10:00:00Z".into(),
            capture: "content".into(),
        },
    )]);

    let rollups = sessions::rollups(&turns, &answered, &[], &known, 300);
    let r = &rollups[0];
    assert_eq!((r.turns, r.ok, r.errors, r.switches, r.held), (7, 7, 0, 1, 1));
    assert_eq!(r.cold, Cold { switch: 1, idle: 1, prefix: 1, other: 1 });
    assert_eq!(r.cold_tokens, 14_000 + 16_000 + 4_000 + 5_000);
    assert_eq!(r.peak_context_tokens, 16_000);
    assert_eq!(r.models, vec!["haiku", "sonnet"]);
    assert_eq!((r.harness.as_str(), r.outcome.as_str(), r.seconds), ("claude-code", "ok", 730));
    assert!((r.cost - 0.101).abs() < 1e-9);
    assert!((r.cache_rate.unwrap() - 10_000.0 / 61_500.0).abs() < 1e-9);

    let totals = sessions::totals(&rollups, &turns);
    assert_eq!((totals.sessions, totals.ok_sessions, totals.priced_ok_sessions), (1, 1, 1));
    assert!((totals.cost_per_ok_session.unwrap() - 0.101).abs() < 1e-9);
    let text = sessions::render(&rollups, &totals, 10);
    assert!(text.contains("1 after a model change, 1 after an idle gap, 1 after the request start changed, 1 other"), "{text}");
}

#[test]
fn an_unpriced_or_failed_session_stays_out_of_cost_per_session() {
    let turns = vec![
        turn("a1", "priced", 1, "2026-01-01T10:00:00Z", "sonnet", &["a"]),
        turn("b1", "unpriced", 1, "2026-01-01T10:01:00Z", "sonnet", &["a"]),
        turn("c1", "open", 1, "2026-01-01T10:02:00Z", "sonnet", &["a"]),
    ];
    let answered: HashMap<String, Served> =
        [served("a1", "sonnet", 2_000, 0, Some(0.05)), served("b1", "sonnet", 2_000, 0, None)].into_iter().collect();
    let rollups = sessions::rollups(&turns, &answered, &[], &HashMap::new(), 300);
    let totals = sessions::totals(&rollups, &turns);
    assert_eq!((totals.sessions, totals.ok_sessions, totals.priced_ok_sessions), (3, 2, 1));
    assert_eq!(totals.cost_per_ok_session, Some(0.05));
    let open = rollups.iter().find(|r| r.session_id == "open").unwrap();
    assert_eq!((open.outcome.as_str(), open.pending), ("open", 1));
}
