//! Plain-language questions about your own routing data.
//!
//! The question goes to one of your models together with a trimmed copy of
//! what the page shows: counts, timings, costs and names, never the content
//! of a request or an answer. The model answers in a sentence or two and may
//! propose commands the search bar understands; nothing it proposes runs
//! until you choose it.

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::config::Config;

/// Longest question taken.
pub const MAX_QUESTION: usize = 500;

/// The model that answers: the one under `[ask]`, else the first hotroute can call by itself.
pub fn model(config: &Config) -> Option<String> {
    config.ask.model.clone().or_else(|| {
        config
            .models
            .iter()
            .find(|(_, m)| m.callable(crate::connect::has_key))
            .map(|(name, _)| name.clone())
    })
}

fn pick(row: &Value, keys: &[&str]) -> Value {
    let mut out = serde_json::Map::new();
    for key in keys {
        if let Some(v) = row.get(*key).filter(|v| !v.is_null()) {
            out.insert((*key).to_string(), v.clone());
        }
    }
    Value::Object(out)
}

fn rows(state: &Value, key: &str, last: usize, keys: &[&str]) -> Vec<Value> {
    let all = state[key].as_array().cloned().unwrap_or_default();
    all[all.len().saturating_sub(last)..].iter().map(|r| pick(r, keys)).collect()
}

/// What the model is shown: numbers and names from the page's state.
pub fn brief(state: &Value) -> Value {
    json!({
        "now": state["now"],
        "totals": state["totals"],
        "settings": pick(&state["config"], &["capture", "judge", "cache_ttl_seconds"]),
        "kinds_of_work": state["rules"]["task_types"],
        "work_seen": state["tasks"],
        "routes": rows(state, "routes", 40, &["name", "engine", "model", "efficient", "capable", "pin", "turns", "branches"]),
        "models": rows(state, "models", 40, &["name", "provider", "provider_model", "priced", "input_price", "output_price", "turns", "median_ms", "avg_cost", "tool_errors"]),
        "work_by_model": state["cells"],
        "lessons_from_replays": rows(state, "lessons", 20, &["route", "task", "candidate", "standing", "held", "judged", "failed", "live_turns"]),
        "advice_already_shown": state["advice"],
        "heat": pick(&state["heat"], &["state", "gap_pct", "pins"]),
        "session_totals": state["session_totals"],
        "latest_sessions": rows(state, "sessions", 10, &["session_id", "harness", "turns", "ok", "errors", "models", "switches", "held", "cost", "cache_rate", "cold", "cold_tokens", "peak_context_tokens", "outcome", "seconds_ago"]),
        "latest_turns": rows(state, "recent", 25, &["id", "ts", "harness", "route", "task", "model", "reason", "held", "status", "ms", "cost"]),
    })
}

const RULES: &str = "You are the assistant inside hotroute, a tool that routes one person's AI coding \
work between models and records what happened. Answer their question from the DATA only. If the data \
does not say, say so plainly; never guess a number. At most three short sentences, plain words, no \
markdown.\n\nThen, only if it would help, propose up to three commands. A command must use one of these \
forms exactly, with names taken from the data:\n\
<route> <model>  (send all of a route to a model)\n\
<kind of work> on <route> to <model>  (fix one kind of work to a model)\n\
clear <kind of work> on <route>\n\
replay <count> <kind of work> on <model>  (costs money: resends stored turns)\n\
pin <route> session | pin <route> warm | pin <route> off\n\
cache <seconds>s\n\
judge <model>\n\
failed  (list failed turns)\n\
<model or tool name>  (find its turns)\n\n\
Reply with only a JSON object: {\"answer\": \"...\", \"commands\": [\"...\"]}";

/// Asks `model`, through the gateway, and returns `{answer, commands, model}`.
pub async fn ask(http: &reqwest::Client, config: &Config, model: &str, question: &str, state: &Value) -> Result<Value> {
    let data = serde_json::to_string(&brief(state))?;
    let reply: Value = http
        .post(format!("{}/v1/chat/completions", config.gateway_url()))
        .header("authorization", "Bearer hotroute-ask")
        .timeout(std::time::Duration::from_secs(45))
        .json(&json!({
            "model": model,
            "max_tokens": 500,
            "messages": [
                { "role": "system", "content": RULES },
                { "role": "user", "content": format!("DATA:\n{data}\n\nQUESTION: {question}") },
            ],
        }))
        .send()
        .await
        .with_context(|| format!("could not reach the gateway at {}", config.gateway_url()))?
        .error_for_status()
        .with_context(|| format!("{model} refused the question"))?
        .json()
        .await?;
    let text = reply["choices"][0]["message"]["content"].as_str().unwrap_or("").trim();
    // A model that ignores the format still gets its words shown.
    let parsed = match (text.find('{'), text.rfind('}')) {
        (Some(a), Some(b)) if a < b => serde_json::from_str::<Value>(&text[a..=b]).ok(),
        _ => None,
    };
    let answer = parsed.as_ref().and_then(|p| p["answer"].as_str()).unwrap_or(text).trim().to_string();
    anyhow::ensure!(!answer.is_empty(), "{model} gave no answer");
    let commands: Vec<String> = parsed
        .as_ref()
        .and_then(|p| p["commands"].as_array())
        .map(|list| list.iter().filter_map(|c| c.as_str()).map(|c| c.trim().chars().take(80).collect::<String>()).filter(|c| !c.is_empty()).take(3).collect())
        .unwrap_or_default();
    Ok(json!({ "answer": answer, "commands": commands, "model": model }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_brief_carries_numbers_and_names_only() {
        let state = json!({
            "recent": [{ "id": "t1", "model": "small", "status": "ok", "answer": "secret text", "ms": 5.0 }],
            "config": { "capture": "content", "listen": "127.0.0.1:1", "judge": null },
        });
        let brief = brief(&state);
        assert_eq!(brief["latest_turns"][0]["model"], "small");
        assert!(brief["latest_turns"][0].get("answer").is_none());
        assert!(brief["settings"].get("listen").is_none());
    }
}
