//! What can be learned from a request while it is in memory, without storing
//! it: how the last tool calls went, and what kind of work this is.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CLASSIFIER: &str = "rules-v1";
pub const TASK_TYPES: [&str; 7] =
    ["code_edit", "debugging", "review", "research", "tests", "docs", "other"];

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Features {
    pub n_messages: usize,
    pub n_tools: usize,
    /// `user` when a person spoke last, `tool_result` when tools did.
    pub last_input: String,
    /// Tool results that arrived since the previous turn, and how many failed.
    pub tool_results: usize,
    pub tool_errors: usize,
    pub task_type: String,
    pub classified_by: String,
}

static FAILURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?im)^\s*(error|fatal|traceback|panic)\b|exit(ed with)? code:? [1-9]|command not found|no such file or directory|permission denied",
    )
    .unwrap()
});
static REMINDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<system-reminder>.*?</system-reminder>").unwrap());

fn text_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(text_of).collect::<Vec<_>>().join("\n"),
        Value::Object(map) => ["text", "content", "output"]
            .iter()
            .filter_map(|k| map.get(*k))
            .map(text_of)
            .next()
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// One tool result: `Some(true)` failed, `Some(false)` succeeded.
fn failed(flag: Option<&Value>, body: &Value) -> bool {
    match flag.and_then(Value::as_bool) {
        Some(known) => known,
        // Formats with no error flag: go by what the output says.
        None => FAILURE.is_match(&text_of(body)),
    }
}

struct Scan {
    n_messages: usize,
    results: Vec<bool>,
    last_user_text: String,
}

fn scan_anthropic(body: &Value) -> Scan {
    let messages = body.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut results = Vec::new();
    // Harnesses may append system notes after the tool results; look past them.
    let last_spoken = messages.iter().rev().find(|m| m["role"] == "user" || m["role"] == "assistant");
    if let Some(last) = last_spoken.filter(|m| m["role"] == "user") {
        if let Some(blocks) = last["content"].as_array() {
            for block in blocks.iter().filter(|b| b["type"] == "tool_result") {
                results.push(failed(block.get("is_error"), &block["content"]));
            }
        }
    }
    let last_user_text = messages
        .iter()
        .rev()
        .filter(|m| m["role"] == "user")
        .map(|m| match &m["content"] {
            Value::String(s) => s.clone(),
            Value::Array(blocks) => blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        })
        .find(|t| !REMINDER.replace_all(t, "").trim().is_empty())
        .unwrap_or_default();
    Scan { n_messages: messages.len(), results, last_user_text }
}

fn scan_chat(body: &Value) -> Scan {
    let messages = body.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    let results = messages
        .iter()
        .rev()
        .take_while(|m| m["role"] == "tool")
        .map(|m| failed(None, &m["content"]))
        .collect();
    let last_user_text = messages
        .iter()
        .rev()
        .filter(|m| m["role"] == "user")
        .map(|m| text_of(&m["content"]))
        .find(|t| !t.trim().is_empty())
        .unwrap_or_default();
    Scan { n_messages: messages.len(), results, last_user_text }
}

fn scan_responses(body: &Value) -> Scan {
    let items = match body.get("input") {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::String(text)) => {
            return Scan { n_messages: 1, results: Vec::new(), last_user_text: text.clone() };
        }
        _ => Vec::new(),
    };
    let is_output = |item: &Value| item["type"].as_str().is_some_and(|t| t.ends_with("_output"));
    let results =
        items.iter().rev().take_while(|i| is_output(i)).map(|i| failed(None, &i["output"])).collect();
    let last_user_text = items
        .iter()
        .rev()
        .filter(|i| i["role"] == "user")
        .map(|i| text_of(&i["content"]))
        .find(|t| !t.trim().is_empty())
        .unwrap_or_default();
    Scan { n_messages: items.len(), results, last_user_text }
}

/// A coarse kind of work, from the latest thing the person asked for.
pub fn classify(user_text: &str) -> &'static str {
    let text = REMINDER.replace_all(user_text, "").to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    if text.trim().is_empty() {
        "other"
    } else if has(&["bug", "fix", "broken", "crash", "debug", "failing", "fails", "error", "not working", "why does", "why is"]) {
        "debugging"
    } else if has(&["test", "pytest", "coverage", "spec for"]) {
        "tests"
    } else if has(&["review", "audit", "critique", "look over"]) {
        "review"
    } else if has(&["readme", "document", "docs", "docstring", "comment", "changelog", "write up"]) {
        "docs"
    } else if has(&["research", "compare", "investigate", "find out", "look up", "what is", "how does", "explain", "summar"]) {
        "research"
    } else if has(&["implement", "add ", "refactor", "write", "create", "change", "update", "rename", "build", "remove", "migrate", "edit"]) {
        "code_edit"
    } else {
        "other"
    }
}

/// The latest thing a person said in a request. Content: use it, never store it.
pub fn last_user_text(wire_format: &str, request: &Value) -> String {
    match wire_format {
        "anthropic_messages" => scan_anthropic(request),
        "openai_responses" => scan_responses(request),
        _ => scan_chat(request),
    }
    .last_user_text
}

pub fn extract(wire_format: &str, request: &Value) -> Features {
    let scan = match wire_format {
        "anthropic_messages" => scan_anthropic(request),
        "openai_responses" => scan_responses(request),
        _ => scan_chat(request),
    };
    let tool_errors = scan.results.iter().filter(|failed| **failed).count();
    Features {
        n_messages: scan.n_messages,
        n_tools: request.get("tools").and_then(Value::as_array).map_or(0, Vec::len),
        last_input: if scan.results.is_empty() { "user" } else { "tool_result" }.into(),
        tool_results: scan.results.len(),
        tool_errors,
        task_type: classify(&scan.last_user_text).into(),
        classified_by: CLASSIFIER.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn anthropic_counts_new_tool_results_and_reads_the_error_flag() {
        let body = json!({"tools": [{}, {}], "messages": [
            {"role": "user", "content": "<system-reminder>ignore me, fix nothing</system-reminder>"},
            {"role": "user", "content": "Add a README section about install."},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "a", "name": "bash", "input": {}}]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "a", "is_error": true, "content": "boom"},
                {"type": "tool_result", "tool_use_id": "b", "content": "fine"}]},
            {"role": "system", "content": [{"type": "text", "text": "a note the harness appended"}]}]});
        let f = extract("anthropic_messages", &body);
        assert_eq!((f.tool_results, f.tool_errors, f.n_tools, f.n_messages), (2, 1, 2, 5));
        assert_eq!(f.last_input, "tool_result");
        assert_eq!(f.task_type, "docs");
    }

    #[test]
    fn chat_and_responses_fall_back_to_reading_the_output() {
        let chat = json!({"messages": [
            {"role": "user", "content": "why is the build failing?"},
            {"role": "assistant", "tool_calls": [{}]},
            {"role": "tool", "content": "bash: foo: command not found"},
            {"role": "tool", "content": "ok"}]});
        let f = extract("openai_chat", &chat);
        assert_eq!((f.tool_results, f.tool_errors), (2, 1));
        assert_eq!(f.task_type, "debugging");

        let responses = json!({"input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Review this diff"}]},
            {"type": "function_call", "name": "shell"},
            {"type": "function_call_output", "output": "Process exited with code 2\nerror: nope"}]});
        let f = extract("openai_responses", &responses);
        assert_eq!((f.tool_results, f.tool_errors), (1, 1));
        assert_eq!(f.task_type, "review");

        let fresh = extract("openai_responses", &json!({"input": "what is a monad"}));
        assert_eq!((fresh.last_input.as_str(), fresh.task_type.as_str()), ("user", "research"));
    }
}
