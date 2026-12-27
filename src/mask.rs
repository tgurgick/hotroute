//! Masks keys and tokens in request content before anything is hashed or stored.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

static PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [
        ("private_key", r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----"),
        ("anthropic_key", r"sk-ant-[A-Za-z0-9_\-]{20,}"),
        ("api_key", r"sk-[A-Za-z0-9_\-]{20,}"),
        ("aws_key", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
        ("github_token", r"\bgh[pousr]_[A-Za-z0-9]{30,}"),
        ("slack_token", r"\bxox[baprs]-[A-Za-z0-9\-]{10,}"),
        ("jwt", r"\beyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}"),
        ("bearer", r"(?i)\bbearer\s+[A-Za-z0-9._\-]{20,}"),
    ]
    .into_iter()
    .map(|(kind, pattern)| (kind, Regex::new(pattern).expect("mask pattern")))
    .collect()
});

/// Masks every string in `value` in place; returns how many secrets were masked.
pub fn mask_value(value: &mut Value) -> usize {
    match value {
        Value::String(text) => {
            let (masked, count) = mask_text(text);
            if count > 0 {
                *text = masked;
            }
            count
        }
        Value::Array(items) => items.iter_mut().map(mask_value).sum(),
        Value::Object(map) => map.values_mut().map(mask_value).sum(),
        _ => 0,
    }
}

pub fn mask_text(text: &str) -> (String, usize) {
    let mut out = std::borrow::Cow::Borrowed(text);
    let mut count = 0;
    for (kind, pattern) in PATTERNS.iter() {
        let found = pattern.find_iter(&out).count();
        if found > 0 {
            count += found;
            out = pattern.replace_all(&out, format!("[masked:{kind}]")).into_owned().into();
        }
    }
    (out.into_owned(), count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn masks_common_secrets_and_counts_them() {
        let fake_key = format!("sk-ant-{}", "a1B2".repeat(8));
        let mut v = json!({
            "messages": [{"role": "user", "content": format!("my key is {fake_key} ok")}],
            "nested": {"aws": "AKIAABCDEFGHIJKLMNOP", "plain": "nothing here"},
        });
        assert_eq!(mask_value(&mut v), 2);
        let text = v.to_string();
        assert!(!text.contains(&fake_key));
        assert!(text.contains("[masked:anthropic_key]"));
        assert!(text.contains("[masked:aws_key]"));
        assert!(text.contains("nothing here"));
    }

    #[test]
    fn leaves_ordinary_text_alone() {
        let mut v = json!({"content": "task-list sk-1 skip-this bearer of news"});
        let before = v.clone();
        assert_eq!(mask_value(&mut v), 0);
        assert_eq!(v, before);
    }
}
