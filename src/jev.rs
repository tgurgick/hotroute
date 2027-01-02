//! Typesafe's Jev: a model that answers typed questions about a piece of
//! text with a choice, a score or a probability, in well under a second.
//!
//! hotroute can use it for two things, each turned on under `[jev]`:
//! judging whether a replayed answer held up, and naming the kind of work a
//! turn is. Both send conversation text to Typesafe, so both are off unless
//! you ask for them.
//!
//! The call goes through the gateway, which adds the key. hotroute never
//! reads it.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::config::Config;
use crate::features::TASK_TYPES;

/// Where the gateway takes Jev calls, so it can add the key.
pub const GATEWAY_PATH: &str = "/hotroute/jev";
/// A turn waits this long for its kind of work before the built-in rules are used.
const CLASSIFY_WITHIN: Duration = Duration::from_millis(900);
/// Text sent for classifying, from the end of the message.
const CLASSIFY_CHARS: usize = 4000;

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(reqwest::Client::new);
/// The kind of work already named for a message, so a tool loop asks once.
static NAMED: LazyLock<Mutex<HashMap<u64, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Sends one state and its questions; returns the answers by question id.
pub async fn decide(config: &Config, state: &str, questions: Value, within: Duration) -> Result<Value> {
    let jev = config.jev.as_ref().context("[jev] is not in the config")?;
    let (state, _) = crate::mask::mask_text(state);
    let reply: Value = HTTP
        .post(format!("{}{GATEWAY_PATH}/systemone", config.gateway_url()))
        .timeout(within)
        .json(&json!({ "model": jev.model, "state": state, "questions": questions }))
        .send()
        .await
        .with_context(|| format!("could not reach the gateway at {}", config.gateway_url()))?
        .error_for_status()
        .context("Jev refused the call")?
        .json()
        .await?;
    reply.get("answers").cloned().context("Jev sent no answers")
}

fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(max)).collect()
}

const KINDS: [(&str, &str); 7] = [
    ("code_edit", "Write, change, refactor or add code or files"),
    ("debugging", "Find out why something fails or behaves wrongly, and fix it"),
    ("review", "Review, critique or audit existing code or a change"),
    ("research", "Explain, explore, compare or look something up without changing code"),
    ("tests", "Write, run or fix tests"),
    ("docs", "Write or edit documentation, comments or other prose"),
    ("other", "None of the above, or too little to tell"),
];

/// The kind of work a user message asks for, or `None` to fall back on the
/// built-in rules: Jev is off, slow, unsure, or failed.
pub async fn classify(config: &Config, user_text: &str) -> Option<String> {
    if !config.jev.as_ref().is_some_and(|j| j.classify) || user_text.trim().is_empty() {
        return None;
    }
    let text = tail(user_text, CLASSIFY_CHARS);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    let key = hasher.finish();
    if let Some(known) = NAMED.lock().unwrap().get(&key) {
        return Some(known.clone());
    }
    let criteria: serde_json::Map<String, Value> = KINDS.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
    let questions = json!({ "kind": {
        "type": "choice",
        "instructions": "What kind of work is this message to a coding assistant asking for?",
        "criteria": criteria,
    }});
    let answers = decide(config, &text, questions, CLASSIFY_WITHIN).await.ok()?;
    let kind = answers["kind"]["choice"].as_str().filter(|k| TASK_TYPES.contains(k))?.to_string();
    // An unsure answer is no better than the rules.
    if answers["kind"]["confidence"].as_f64().is_some_and(|c| c < 0.5) {
        return None;
    }
    let mut named = NAMED.lock().unwrap();
    if named.len() > 2000 {
        named.clear();
    }
    named.insert(key, kind.clone());
    Some(kind)
}

/// Which of two answers is the better next step: `a`, `b` or `tie`, with the
/// probabilities Jev gave, as text.
pub async fn better_of(config: &Config, conversation: &str, a: &str, b: &str) -> Result<(String, String)> {
    let state = format!("The conversation so far (most recent last):\n{conversation}\n\nResponse A:\n{a}\n\nResponse B:\n{b}");
    let questions = json!({ "winner": {
        "type": "choice",
        "instructions": "Two possible next steps by an AI assistant in the same conversation. Which is the better next step toward what the user asked for? Judge correctness and usefulness, not style or length.",
        "criteria": {
            "a": "Response A is the better next step",
            "b": "Response B is the better next step",
            "tie": "They are about equally good, or equally bad",
        },
    }});
    let answers = decide(config, &state, questions, Duration::from_secs(20)).await?;
    let winner = answers["winner"]["choice"].as_str().context("Jev named no winner")?.to_string();
    let p = |k: &str| answers["winner"]["probabilities"][k].as_f64().map_or("?".to_string(), |v| format!("{v:.2}"));
    Ok((winner, format!("Jev's probabilities: A {}, B {}, tie {}", p("a"), p("b"), p("tie"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_of_work_has_a_description_for_jev() {
        for task in TASK_TYPES {
            assert!(KINDS.iter().any(|(k, _)| *k == task), "{task} is missing");
        }
        assert_eq!(tail("abcdef", 3), "def");
    }
}
