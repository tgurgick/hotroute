//! Resends stored turns to another model and records how it answered.
//!
//! A replay goes through the gateway straight to the named model, so it is
//! never routed and creates no turn record. Tools are never run: the stored
//! request already holds the results the original session saw, and the
//! question is only what the other model would have done next.

use std::time::Duration;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capture::{SCHEMA, Store, Turn, now_rfc3339};
use crate::config::Config;
use crate::judge::{self, Judgment};
use crate::served::{self, Served};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
    pub schema: u32,
    pub run_id: String,
    /// `replay` for now; `shadow` and `canary` later.
    pub kind: String,
    pub ts: String,
    /// The turn that was replayed.
    pub turn_id: String,
    /// The model it was sent to.
    pub model: String,
    /// The model that answered the original turn, when known.
    pub original_model: Option<String>,
    /// Every change made to the stored request before sending it.
    pub transform: Vec<String>,
    pub budget_account: String,
    pub trace_id: String,
}

#[derive(Default)]
pub struct Selection {
    pub route: Option<String>,
    pub task: Option<String>,
    pub turn: Option<String>,
    /// Most recent N matching turns.
    pub last: usize,
}

pub struct Outcome {
    pub run: Run,
    pub served: Served,
    pub judgments: Vec<Judgment>,
    pub note: Option<String>,
}

/// Turns that match the selection and can be replayed, newest last.
pub fn select<'a>(turns: &'a [Turn], selection: &Selection) -> Result<Vec<&'a Turn>> {
    if let Some(prefix) = &selection.turn {
        let found: Vec<&Turn> = turns.iter().filter(|t| t.turn_id.starts_with(prefix.as_str())).collect();
        return match found.as_slice() {
            [] => bail!("no turn id starts with `{prefix}`"),
            [turn] if !turn.replayable => bail!(
                "turn {} cannot be replayed: {}",
                turn.turn_id,
                match turn.not_replayable_reason.as_deref() {
                    Some("capture_off") => "its content was not stored (capture was set to metadata)",
                    Some("server_side_state") => "it relied on conversation state kept by the provider",
                    Some(other) => other,
                    None => "no reason recorded",
                }
            ),
            [turn] => Ok(vec![turn]),
            many => bail!("{} turn ids start with `{prefix}`; give more of the id", many.len()),
        };
    }
    let mut matching: Vec<&Turn> = turns
        .iter()
        .filter(|t| t.replayable)
        .filter(|t| selection.route.as_ref().is_none_or(|r| &t.decision.route == r))
        .filter(|t| {
            selection
                .task
                .as_ref()
                .is_none_or(|k| t.features.as_ref().is_some_and(|f| &f.task_type == k))
        })
        .collect();
    let keep = selection.last.max(1);
    if matching.len() > keep {
        matching.drain(..matching.len() - keep);
    }
    Ok(matching)
}

/// Removes reasoning blocks, which only the provider that wrote them accepts.
fn strip_reasoning(request: &mut Value) -> usize {
    let mut removed = 0;
    for key in ["messages", "input"] {
        let Some(items) = request.get_mut(key).and_then(Value::as_array_mut) else { continue };
        items.retain(|item| {
            let reasoning = item["type"] == "reasoning";
            removed += usize::from(reasoning);
            !reasoning
        });
        for item in items {
            if let Some(blocks) = item.get_mut("content").and_then(Value::as_array_mut) {
                let before = blocks.len();
                blocks.retain(|b| !matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking")));
                removed += before - blocks.len();
            }
        }
    }
    removed
}

/// The stored request, changed only as far as a replay needs.
pub fn prepare(config: &Config, store: &Store, turn: &Turn, model: &str, original_model: Option<&str>) -> Result<(Value, Vec<String>)> {
    let mut request = store.rebuild_request(turn)?;
    let mut transform = vec![format!("model: {} -> {model}", turn.decision.route)];
    request["model"] = Value::String(model.to_string());
    if request.get("stream").and_then(Value::as_bool) == Some(true) {
        request["stream"] = Value::Bool(false);
        transform.push("stream: off".into());
    }
    if let Some(map) = request.as_object_mut() {
        if map.remove("stream_options").is_some() {
            transform.push("stream_options: removed".into());
        }
    }
    let provider = |name: &str| config.models.get(name).map(|m| m.provider.clone());
    let crossing = match original_model {
        Some(original) => provider(original) != provider(model),
        // Unknown origin: be safe.
        None => true,
    };
    if crossing {
        let removed = strip_reasoning(&mut request);
        if removed > 0 {
            transform.push(format!("reasoning: {removed} blocks removed (different provider)"));
        }
    }
    Ok((request, transform))
}

pub async fn run_one(
    http: &reqwest::Client,
    config: &Config,
    store: &Store,
    turn: &Turn,
    model: &str,
    original: Option<&Served>,
) -> Result<Outcome> {
    let original_model = original.and_then(|s| s.model.clone()).or_else(|| Some(turn.decision.selected_model.clone()));
    let (request, transform) = prepare(config, store, turn, model, original_model.as_deref())?;

    let run_id = uuid::Uuid::now_v7().simple().to_string();
    // A trace id of our own, so the gateway's record of this call can be found.
    let trace_id = uuid::Uuid::new_v4().simple().to_string();
    let run = Run {
        schema: SCHEMA,
        run_id: run_id.clone(),
        kind: "replay".into(),
        ts: now_rfc3339(),
        turn_id: turn.turn_id.clone(),
        model: model.to_string(),
        original_model,
        transform,
        budget_account: "replay".into(),
        trace_id: trace_id.clone(),
    };
    store.append_dated("runs", &run.ts, &run)?;

    let mut call = http
        .post(format!("{}{}", config.gateway_url(), turn.path))
        .header("traceparent", format!("00-{trace_id}-{}-01", &run_id[..16]))
        .header("x-api-key", "hotroute-replay")
        .header("authorization", "Bearer hotroute-replay")
        .header("x-hr-replay", &run_id);
    if !turn.protocol.contains_key("anthropic-version") {
        call = call.header("anthropic-version", "2023-06-01");
    }
    for (name, value) in &turn.protocol {
        call = call.header(name, value);
    }
    let sent = call
        .json(&request)
        .timeout(Duration::from_secs(300))
        .send()
        .await;
    // The gateway's record has the answer; from the reply itself only a
    // failure is worth keeping.
    let seen_error = match sent {
        Ok(response) if response.status().is_success() => {
            let _ = response.bytes().await;
            None
        }
        Ok(response) => {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            Some(format!("{status}: {}", body.chars().take(400).collect::<String>()))
        }
        Err(e) => Some(format!("could not reach the gateway: {e}")),
    };
    let served = served::wait_and_store(
        http, config, store, "run", &run_id, &turn.owner, model, &trace_id,
        Duration::from_secs(30), seen_error,
    )
    .await;

    let mut judgments = Vec::new();
    let mut note = None;
    let original_response = match original.and_then(|s| s.response_ref.as_deref()) {
        Some(hash) => store.get_blob(&turn.owner, hash).ok(),
        None => None,
    };
    let candidate_response = match served.response_ref.as_deref() {
        Some(hash) => store.get_blob(&turn.owner, hash).ok(),
        None => None,
    };
    match (&original_response, &candidate_response) {
        (Some(a), Some(b)) => {
            judgments.push(judge::structural(&run_id, &turn.turn_id, a, b));
            if config.jev.as_ref().is_some_and(|j| j.judge) {
                let full = store.rebuild_request(turn)?;
                match judge::by_jev(config, &run_id, &turn.turn_id, &full, a, b).await {
                    Ok(j) => judgments.push(j),
                    Err(e) => note = Some(format!("Jev could not judge: {e:#}")),
                }
            } else if let Some(judge_model) = &config.judge.model {
                let full = store.rebuild_request(turn)?;
                match judge::by_model(http, config, judge_model, &run_id, &turn.turn_id, &full, a, b).await {
                    Ok(j) => judgments.push(j),
                    Err(e) => note = Some(format!("the judge model failed: {e:#}")),
                }
            }
        }
        (None, _) => note = Some("not judged: the original answer was not stored".into()),
        (_, None) => note = Some(format!(
            "not judged: the replay did not return an answer ({})",
            served.error.as_deref().unwrap_or(&served.status)
        )),
    }
    for judgment in &judgments {
        store.append_dated("judgments", &judgment.ts, judgment)?;
    }
    Ok(Outcome { run, served, judgments, note })
}

/// Replays every selected turn to `model`, one at a time.
pub async fn run(config: &Config, store: &Store, selection: &Selection, model: &str) -> Result<Vec<Outcome>> {
    if !config.models.contains_key(model) {
        bail!(
            "`{model}` is not under [models]; choose one of: {}",
            config.models.keys().cloned().collect::<Vec<_>>().join(", ")
        );
    }
    let turns = store.read_turns()?;
    let chosen = select(&turns, selection)?;
    if chosen.is_empty() {
        bail!("no stored turns match. Replays need turns recorded with capture = \"content\".");
    }
    let originals = served::by_id(store)?;
    let http = reqwest::Client::new();
    let mut outcomes = Vec::new();
    for turn in chosen {
        outcomes.push(run_one(&http, config, store, turn, model, originals.get(&turn.turn_id)).await?);
    }
    Ok(outcomes)
}
