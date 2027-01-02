//! Compares a replay answer with the original.
//!
//! Two judges. The structural one needs no model: it checks whether both
//! answers took the same action. The model judge is optional and reads both
//! answers, shown in a random order so position cannot favour either.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::capture::{SCHEMA, now_rfc3339};
use crate::config::Config;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Judgment {
    pub schema: u32,
    pub ts: String,
    pub run_id: String,
    pub turn_id: String,
    /// `structural-v1` or `model:<name>`.
    pub judge: String,
    /// Structural: `same_action`, `same_tool`, `different_tool`,
    /// `different_kind`, `both_text`. Model: `candidate_better`,
    /// `original_better`, `tie`.
    pub verdict: String,
    pub reason: String,
}

impl Judgment {
    /// Whether the candidate did at least as well. `None` when this judgment
    /// cannot say (two free-text answers compared by structure alone).
    pub fn held_up(&self) -> Option<bool> {
        match self.verdict.as_str() {
            "same_action" | "same_tool" | "candidate_better" | "tie" => Some(true),
            "different_tool" | "different_kind" | "original_better" => Some(false),
            _ => None,
        }
    }
}

/// Tool calls (name, arguments) and the joined text of a stored response.
fn actions(response: &Value) -> (Vec<(String, Value)>, String) {
    let mut calls = Vec::new();
    let mut text = String::new();
    for message in response.as_array().into_iter().flatten() {
        for part in message["parts"].as_array().into_iter().flatten() {
            match part["type"].as_str() {
                Some("toolCall") => calls.push((
                    part["name"].as_str().unwrap_or("").to_string(),
                    part.get("arguments").cloned().unwrap_or(Value::Null),
                )),
                Some("text") => {
                    if let Some(t) = part["text"].as_str() {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(t);
                    }
                }
                _ => {}
            }
        }
    }
    (calls, text)
}

/// A stored response as plain text, for a person or a judge to read.
pub fn render(response: &Value) -> String {
    let (calls, text) = actions(response);
    let mut out = text;
    for (name, arguments) in calls {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("[calls tool `{name}` with {arguments}]"));
    }
    if out.is_empty() { "[empty response]".into() } else { out }
}

pub fn structural(run_id: &str, turn_id: &str, original: &Value, candidate: &Value) -> Judgment {
    let (a, _) = actions(original);
    let (b, _) = actions(candidate);
    let names = |calls: &[(String, Value)]| calls.iter().map(|c| c.0.clone()).collect::<Vec<_>>();
    let (verdict, reason) = match (a.is_empty(), b.is_empty()) {
        (true, true) => ("both_text", "both answered in text; structure cannot rank them".to_string()),
        (false, true) => ("different_kind", format!("the original called `{}`; the candidate answered in text", names(&a).join(", "))),
        (true, false) => ("different_kind", format!("the original answered in text; the candidate called `{}`", names(&b).join(", "))),
        (false, false) if a == b => ("same_action", format!("both called `{}` with the same arguments", names(&a).join(", "))),
        (false, false) if names(&a) == names(&b) => ("same_tool", format!("both called `{}`, with different arguments", names(&a).join(", "))),
        (false, false) => ("different_tool", format!("the original called `{}`; the candidate called `{}`", names(&a).join(", "), names(&b).join(", "))),
    };
    Judgment {
        schema: SCHEMA,
        ts: now_rfc3339(),
        run_id: run_id.into(),
        turn_id: turn_id.into(),
        judge: "structural-v1".into(),
        verdict: verdict.into(),
        reason,
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let tail: String = text.chars().rev().take(max).collect::<Vec<_>>().into_iter().rev().collect();
    format!("[...]{tail}")
}

/// The last few messages of a request as plain text.
pub fn render_context(request: &Value) -> String {
    let items = request
        .get("messages")
        .or_else(|| request.get("input"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut lines = Vec::new();
    for item in items.iter().rev().take(6).rev() {
        let role = item["role"].as_str().or(item["type"].as_str()).unwrap_or("message");
        let body = match item.get("content").or_else(|| item.get("output")) {
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => item.to_string(),
        };
        lines.push(format!("{role}: {}", clip(&body, 1500)));
    }
    lines.join("\n\n")
}

/// Asks the judge model which answer is the better next step.
pub async fn by_model(
    http: &reqwest::Client,
    config: &Config,
    judge_model: &str,
    run_id: &str,
    turn_id: &str,
    request: &Value,
    original: &Value,
    candidate: &Value,
) -> Result<Judgment> {
    // A fixed coin per run: half the time the candidate is shown first.
    let candidate_first = run_id.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32)) % 2 == 0;
    let (first, second) = if candidate_first { (candidate, original) } else { (original, candidate) };
    let prompt = format!(
        "You are comparing two possible next steps by an AI assistant in the same conversation.\n\n\
         The conversation so far (most recent last):\n{}\n\n\
         Response A:\n{}\n\nResponse B:\n{}\n\n\
         Which response is the better next step toward what the user asked for? Judge correctness \
         and usefulness, not style or length. Reply with only a JSON object: \
         {{\"winner\": \"A\" or \"B\" or \"tie\", \"reason\": \"one sentence\"}}",
        clip(&render_context(request), 6000),
        clip(&render(first), 3000),
        clip(&render(second), 3000),
    );
    let reply: Value = http
        .post(format!("{}/v1/chat/completions", config.gateway_url()))
        .header("authorization", "Bearer hotroute-judge")
        .json(&json!({
            "model": judge_model,
            "max_tokens": 300,
            "messages": [{ "role": "user", "content": prompt }],
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let text = reply["choices"][0]["message"]["content"].as_str().unwrap_or("");
    let start = text.find('{').context("the judge did not answer with JSON")?;
    let end = text.rfind('}').context("the judge did not answer with JSON")?;
    let parsed: Value = serde_json::from_str(&text[start..=end]).context("the judge's JSON did not parse")?;
    let winner = parsed["winner"].as_str().unwrap_or("").to_ascii_lowercase();
    let verdict = match (winner.as_str(), candidate_first) {
        ("tie", _) => "tie",
        ("a", true) | ("b", false) => "candidate_better",
        ("a", false) | ("b", true) => "original_better",
        _ => anyhow::bail!("the judge named no winner"),
    };
    Ok(Judgment {
        schema: SCHEMA,
        ts: now_rfc3339(),
        run_id: run_id.into(),
        turn_id: turn_id.into(),
        judge: format!("model:{judge_model}"),
        verdict: verdict.into(),
        reason: parsed["reason"].as_str().unwrap_or("").to_string(),
    })
}

/// Asks Jev which answer is the better next step.
pub async fn by_jev(config: &Config, run_id: &str, turn_id: &str, request: &Value, original: &Value, candidate: &Value) -> Result<Judgment> {
    let candidate_first = run_id.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32)) % 2 == 0;
    let (first, second) = if candidate_first { (candidate, original) } else { (original, candidate) };
    let (winner, reason) =
        crate::jev::better_of(config, &clip(&render_context(request), 6000), &clip(&render(first), 3000), &clip(&render(second), 3000)).await?;
    let verdict = match (winner.as_str(), candidate_first) {
        ("tie", _) => "tie",
        ("a", true) | ("b", false) => "candidate_better",
        ("a", false) | ("b", true) => "original_better",
        _ => anyhow::bail!("Jev named no winner"),
    };
    Ok(Judgment {
        schema: SCHEMA,
        ts: now_rfc3339(),
        run_id: run_id.into(),
        turn_id: turn_id.into(),
        judge: format!("jev:{}", config.jev.as_ref().map_or("", |j| j.model.as_str())),
        verdict: verdict.into(),
        reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, args: Value) -> Value {
        json!([{"role": "assistant", "parts": [{"type": "toolCall", "id": "x", "name": name, "arguments": args}]}])
    }
    fn text(t: &str) -> Value {
        json!([{"role": "assistant", "parts": [{"type": "text", "text": t}]}])
    }

    #[test]
    fn structural_verdicts() {
        let v = |a: &Value, b: &Value| structural("r", "t", a, b);
        let ls = call("bash", json!({"command": "ls"}));
        assert_eq!(v(&ls, &ls).verdict, "same_action");
        assert_eq!(v(&ls, &call("bash", json!({"command": "pwd"}))).verdict, "same_tool");
        assert_eq!(v(&ls, &call("read", json!({}))).verdict, "different_tool");
        assert_eq!(v(&ls, &text("done")).verdict, "different_kind");
        let both = v(&text("a"), &text("b"));
        assert_eq!(both.verdict, "both_text");
        assert_eq!(both.held_up(), None);
        assert_eq!(v(&ls, &ls).held_up(), Some(true));
        assert_eq!(v(&ls, &text("done")).held_up(), Some(false));
    }
}
