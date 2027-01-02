//! `hotroute trace`: why a turn was routed the way it was.

use std::path::Path;

use anyhow::{Result, bail};

use crate::capture::{SessionRecord, Store, Turn};

/// Plain words for the reason codes engines return.
fn explain(reason: &str) -> &'static str {
    match reason {
        "alias" => "this route is a fixed name for one model",
        "session_pin" => "this session was already on this model, and staying on it keeps the provider cache warm",
        "task_rule" => "the route table fixes a model for this kind of work",
        "repeated_failure" => "the same tool kept failing, so the work moved to the capable model",
        "critical_failure" => "a tool failed badly, so the work moved to the capable model",
        "default_tier" | "default" => "nothing in the tool history called for a change, so the default model was used",
        "hold" => "a recent move to another model is being held for a few turns",
        "override" => "the tool history showed trouble (for example repeated failures), so the work moved off the default model",
        "fall_open" => "no strong signal either way, so the default model was used",
        _ => "",
    }
}

fn find<'a>(turns: &'a [Turn], wanted: Option<&str>) -> Result<&'a Turn> {
    match wanted {
        None | Some("last") => turns.last().ok_or_else(|| anyhow::anyhow!("no turns recorded yet")),
        Some(prefix) => {
            let matches: Vec<&Turn> =
                turns.iter().filter(|t| t.turn_id.starts_with(prefix)).collect();
            match matches.len() {
                0 => bail!("no turn id starts with `{prefix}`"),
                1 => Ok(matches[0]),
                n => bail!("{n} turn ids start with `{prefix}`; give more of the id"),
            }
        }
    }
}

fn session_for(root: &Path, id: &str) -> Option<SessionRecord> {
    let text = std::fs::read_to_string(root.join("sessions.jsonl")).ok()?;
    text.lines()
        .filter_map(|line| serde_json::from_str::<SessionRecord>(line).ok())
        .find(|s| s.session_id == id)
}

pub fn render(store: &Store, wanted: Option<&str>) -> Result<String> {
    let turns = store.read_turns()?;
    let turn = find(&turns, wanted)?;
    let d = &turn.decision;
    let mut out = String::new();
    let mut line = |label: &str, text: String| out.push_str(&format!("{label:<10} {text}\n"));

    line("Turn", format!("{}  at {}", turn.turn_id, turn.ts));
    match &turn.session_id {
        Some(id) => {
            let harness = session_for(store.root(), id)
                .map(|s| match s.harness_version {
                    Some(v) => format!(" ({} {v})", s.harness),
                    None => format!(" ({})", s.harness),
                })
                .unwrap_or_default();
            line("Session", format!("{id}{harness}, turn {}", turn.seq));
        }
        None => line("Session", "none (the harness sent no session id)".into()),
    }
    line("Asked for", format!("{}  (route table {})", d.route, d.route_table_version));
    line("Sent to", d.selected_model.clone());
    let why = explain(&d.reason);
    line("Why", if why.is_empty() { d.reason.clone() } else { format!("{}: {why}", d.reason) });
    let engine = match &d.algorithm {
        Some(a) => format!("{} / {a}", d.engine),
        None => d.engine.clone(),
    };
    line("Engine", format!("{engine}, decided in {} ms", d.decision_ms));
    if !d.fallbacks.is_empty() {
        line("Fallbacks", d.fallbacks.join(", "));
    }
    if d.evidence.as_object().is_some_and(|m| !m.is_empty()) {
        line("Evidence", d.evidence.to_string());
    }
    let stored = if turn.replayable {
        format!("{} messages stored, can be replayed", turn.message_refs.len())
    } else {
        match turn.not_replayable_reason.as_deref() {
            Some("capture_off") => "content not stored (capture is set to metadata)".into(),
            Some(other) => format!("cannot be replayed ({other})"),
            None => "cannot be replayed".into(),
        }
    };
    line("Request", format!("{}, {} bytes, {stored}", turn.wire_format, turn.request_bytes));
    if turn.checks.masked > 0 {
        line("Masked", format!("{} secrets", turn.checks.masked));
    }
    if let Some(id) = &turn.trace_id {
        line("Trace id", id.clone());
    }
    if let Some(f) = &turn.features {
        let tools = if f.tool_results > 0 {
            format!("; {} tool results came back, {} failed", f.tool_results, f.tool_errors)
        } else {
            String::new()
        };
        line("Work", format!("{}{tools}", f.task_type));
    }
    match crate::served::by_id(store)?.get(&turn.turn_id) {
        Some(s) if s.status == "missing" => line("Served", "the gateway had no record of this turn".into()),
        Some(s) => {
            let mut parts = vec![format!("{} by {}", s.status, s.model.as_deref().unwrap_or("?"))];
            if let (Some(i), Some(o)) = (s.input_tokens, s.output_tokens) {
                parts.push(format!("{i} tokens in, {o} out"));
            }
            if let Some(c) = s.cache_read_tokens.filter(|c| *c > 0) {
                parts.push(format!("{c} read from cache"));
            }
            if let Some(c) = s.cost_usd {
                parts.push(crate::report::money(c));
            }
            if let Some(d) = s.duration_ms {
                parts.push(format!("{d:.0} ms"));
            }
            if let Some(e) = &s.error {
                parts.push(e.clone());
            }
            line("Served", parts.join(", "));
        }
        None => line("Served", "not recorded yet".into()),
    }
    Ok(out)
}

/// One line per recent turn, newest last.
pub fn list(store: &Store, count: usize) -> Result<String> {
    let turns = store.read_turns()?;
    let mut out = String::new();
    for t in turns.iter().rev().take(count).rev() {
        out.push_str(&format!(
            "{}  {}  {} -> {}  ({})\n",
            &t.turn_id[..12.min(t.turn_id.len())],
            t.ts.get(11..19).unwrap_or(""),
            t.decision.route,
            t.decision.selected_model,
            t.decision.reason
        ));
    }
    if out.is_empty() {
        out.push_str("no turns recorded yet\n");
    }
    Ok(out)
}
