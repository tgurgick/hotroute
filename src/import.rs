//! Seeds hotroute with chats you already had.
//!
//! Claude Code and Codex keep a transcript of every session on this machine.
//! `hotroute import` reads the last month of them and stores each turn where
//! a person spoke as a turn hotroute can replay: the conversation up to that
//! point, and the answer the original model gave. Nothing leaves the
//! machine; the turns land in the same local store as live ones, with
//! anything that looks like a key masked.
//!
//! Transcripts do not hold everything a live request does. The system prompt
//! (Claude Code) and the tool definitions are missing, so tools are rebuilt
//! by name from the calls seen, and reasoning is dropped. A replay of an
//! imported turn is therefore a fair comparison between models, not a copy
//! of the original request.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::capture::{self, DecisionRecord, SCHEMA, SessionRecord, Store};
use crate::config::{CaptureMode, Config};
use crate::features;
use crate::served::Served;

/// The engine name on an imported turn; live views leave these turns out.
pub const ENGINE: &str = "import";

pub struct Options {
    /// `claude`, `codex` or `all`.
    pub source: String,
    pub days: i64,
    /// At most this many turns, newest first.
    pub max: usize,
    /// Turns whose conversation is longer than this are left out.
    pub max_chars: usize,
    pub route: Option<String>,
    pub dry_run: bool,
    pub claude_dir: PathBuf,
    pub codex_dir: PathBuf,
}

#[derive(Default, Serialize)]
pub struct Summary {
    pub dry_run: bool,
    pub route: String,
    pub files: usize,
    pub sessions: usize,
    /// Turns where a person spoke, in the period.
    pub found: usize,
    pub imported: usize,
    pub already_imported: usize,
    pub too_long: usize,
    /// Turns that went through hotroute when they happened, so are already here.
    pub through_hotroute: usize,
    pub over_the_limit: usize,
    pub first: Option<String>,
    pub last: Option<String>,
    pub by_source: BTreeMap<String, usize>,
    pub by_task: BTreeMap<String, usize>,
    /// By the name under [models], or the provider's id when none matches.
    pub by_model: BTreeMap<String, usize>,
    /// Model ids in the transcripts that no entry under [models] matches.
    pub unknown_models: BTreeSet<String>,
    pub unreadable_files: usize,
}

#[derive(Default, Clone)]
struct Usage {
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
}

/// One past turn. `built` holds the request and the answer when asked for.
struct Found {
    key: String,
    session: String,
    harness: &'static str,
    version: Option<String>,
    ts: String,
    model: String,
    task: &'static str,
    chars: usize,
    usage: Usage,
    wire: &'static str,
    path: &'static str,
    built: Option<(Value, Value)>,
}

type Want<'a> = &'a dyn Fn(&str) -> bool;
type Sink<'a> = &'a mut dyn FnMut(Found) -> Result<()>;

fn turn_id(harness: &str, session: &str, key: &str) -> String {
    hex::encode(Sha256::digest(format!("import:{harness}:{session}:{key}")))[..32].to_string()
}

fn text_block(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn size(value: &Value) -> usize {
    serde_json::to_string(value).map_or(0, |s| s.len())
}

// ---- Claude Code ----------------------------------------------------------

/// Keeps what a request can carry again: text, tool calls and their results.
fn claude_blocks(content: &Value) -> Vec<Value> {
    let blocks = match content {
        Value::String(text) => return if text.trim().is_empty() { Vec::new() } else { vec![text_block(text)] },
        Value::Array(blocks) => blocks,
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for block in blocks {
        match block["type"].as_str() {
            Some("text") => {
                if let Some(text) = block["text"].as_str().filter(|t| !t.trim().is_empty()) {
                    out.push(text_block(text));
                }
            }
            Some("image") | Some("document") => out.push(text_block("[attachment left out]")),
            Some("tool_use") => out.push(json!({ "type": "tool_use", "id": block["id"], "name": block["name"], "input": block["input"] })),
            Some("tool_result") => {
                let content = match &block["content"] {
                    Value::Array(parts) => Value::Array(
                        parts.iter().map(|p| match p["text"].as_str() {
                            Some(text) => text_block(text),
                            None => text_block("[attachment left out]"),
                        }).collect(),
                    ),
                    Value::String(text) => json!(text),
                    _ => json!(""),
                };
                let mut result = json!({ "type": "tool_result", "tool_use_id": block["tool_use_id"], "content": content });
                if block["is_error"] == true {
                    result["is_error"] = json!(true);
                }
                out.push(result);
            }
            // Reasoning belongs to the model that wrote it.
            _ => {}
        }
    }
    out
}

fn has(blocks: &[Value], kind: &str) -> bool {
    blocks.iter().any(|b| b["type"] == kind)
}

fn ids(message: &Value, kind: &str, field: &str) -> HashSet<String> {
    message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["type"] == kind)
        .filter_map(|b| b[field].as_str().map(str::to_owned))
        .collect()
}

/// A provider refuses a tool call without its result, or a result without
/// its call. Interrupted turns and summarised sessions leave both behind.
fn paired(messages: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for (i, message) in messages.iter().enumerate() {
        let role = message["role"].as_str().unwrap_or("user");
        let keep: HashSet<String> = if role == "assistant" {
            messages.get(i + 1).filter(|next| next["role"] == "user").map(|next| ids(next, "tool_result", "tool_use_id")).unwrap_or_default()
        } else {
            out.last().filter(|before| before["role"] == "assistant").map(|before| ids(before, "tool_use", "id")).unwrap_or_default()
        };
        let blocks: Vec<Value> = message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| match b["type"].as_str() {
                Some("tool_use") => b["id"].as_str().is_some_and(|id| keep.contains(id)),
                Some("tool_result") => b["tool_use_id"].as_str().is_some_and(|id| keep.contains(id)),
                _ => true,
            })
            .cloned()
            .collect();
        if blocks.is_empty() || (out.is_empty() && role == "assistant") {
            continue;
        }
        match out.last_mut().filter(|last| last["role"] == role) {
            Some(last) => last["content"].as_array_mut().unwrap().extend(blocks),
            None => out.push(json!({ "role": role, "content": blocks })),
        }
    }
    out
}

fn claude_request(messages: &[Value]) -> Value {
    let messages = paired(messages);
    let names: BTreeSet<String> = messages
        .iter()
        .flat_map(|m| m["content"].as_array().into_iter().flatten())
        .filter(|b| b["type"] == "tool_use")
        .filter_map(|b| b["name"].as_str().map(str::to_owned))
        .collect();
    let mut request = json!({ "model": "", "max_tokens": 8192, "messages": messages });
    if !names.is_empty() {
        request["tools"] = names
            .iter()
            .map(|name| json!({ "name": name, "description": "Rebuilt from a transcript; the original definition was not kept.", "input_schema": { "type": "object" } }))
            .collect();
    }
    request
}

struct Pending {
    key: String,
    ts: String,
    /// The request is everything before this index.
    at: usize,
    chars: usize,
    task: &'static str,
    answer_id: Option<String>,
    parts: Vec<Value>,
    model: String,
    usage: Usage,
    closed: bool,
}

fn claude_file(file: &Path, cutoff: &str, want: Want, sink: Sink) -> Result<()> {
    let text = std::fs::read_to_string(file)?;
    let mut messages: Vec<Value> = Vec::new();
    let mut chars = 0usize;
    let mut pending: Option<Pending> = None;
    let mut session = String::new();
    let mut version = None;

    let push = |messages: &mut Vec<Value>, chars: &mut usize, role: &str, blocks: Vec<Value>| {
        if blocks.is_empty() {
            return;
        }
        *chars += blocks.iter().map(size).sum::<usize>();
        match messages.last_mut().filter(|last| last["role"] == role) {
            Some(last) => last["content"].as_array_mut().unwrap().extend(blocks),
            None => messages.push(json!({ "role": role, "content": blocks })),
        }
    };
    let mut finish = |pending: &mut Option<Pending>, messages: &[Value], session: &str, version: &Option<String>| -> Result<()> {
        let Some(p) = pending.take() else { return Ok(()) };
        // `<synthetic>` marks a message the tool wrote itself, such as an error notice.
        if p.parts.is_empty() || p.ts.as_str() < cutoff || session.is_empty() || p.model.starts_with('<') {
            return Ok(());
        }
        let built = want(&p.key).then(|| (claude_request(&messages[..p.at]), json!([{ "role": "assistant", "parts": p.parts }])));
        sink(Found {
            key: p.key, session: session.to_string(), harness: "claude-code", version: version.clone(), ts: p.ts, model: p.model,
            task: p.task, chars: p.chars, usage: p.usage, wire: "anthropic_messages", path: "/v1/messages", built,
        })
    };

    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else { continue };
        if entry["isSidechain"] == true {
            continue;
        }
        if session.is_empty() {
            if let Some(id) = entry["sessionId"].as_str() {
                session = id.to_string();
            }
        }
        if version.is_none() {
            version = entry["version"].as_str().map(str::to_owned);
        }
        match entry["type"].as_str() {
            Some("user") => {
                let blocks = claude_blocks(&entry["message"]["content"]);
                if blocks.is_empty() {
                    continue;
                }
                if has(&blocks, "tool_result") {
                    if let Some(p) = pending.as_mut() {
                        p.closed = true;
                    }
                    push(&mut messages, &mut chars, "user", blocks);
                    continue;
                }
                finish(&mut pending, &messages, &session, &version)?;
                if entry["isCompactSummary"] == true {
                    // From here the model saw only the summary.
                    messages.clear();
                    chars = 0;
                    push(&mut messages, &mut chars, "user", blocks);
                    continue;
                }
                let said: String = blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n");
                push(&mut messages, &mut chars, "user", blocks);
                if entry["isMeta"] == true {
                    continue;
                }
                pending = Some(Pending {
                    key: entry["uuid"].as_str().unwrap_or_default().to_string(),
                    ts: entry["timestamp"].as_str().unwrap_or_default().to_string(),
                    at: messages.len(),
                    chars,
                    task: features::classify(&said),
                    answer_id: None,
                    parts: Vec::new(),
                    model: String::new(),
                    usage: Usage::default(),
                    closed: false,
                });
            }
            Some("assistant") => {
                let message = &entry["message"];
                let id = message["id"].as_str().unwrap_or_default();
                let blocks = claude_blocks(&message["content"]);
                if let Some(p) = pending.as_mut().filter(|p| !p.closed) {
                    if p.answer_id.is_none() {
                        p.answer_id = Some(id.to_string());
                        p.model = message["model"].as_str().unwrap_or_default().to_string();
                    }
                    if p.answer_id.as_deref() == Some(id) {
                        for block in &blocks {
                            match block["type"].as_str() {
                                Some("text") => p.parts.push(block.clone()),
                                Some("tool_use") => p.parts.push(json!({ "type": "toolCall", "name": block["name"], "arguments": block["input"] })),
                                _ => {}
                            }
                        }
                        let u = &message["usage"];
                        let n = |k: &str| u[k].as_u64();
                        if let Some(fresh) = n("input_tokens") {
                            let (read, write) = (n("cache_read_input_tokens").unwrap_or(0), n("cache_creation_input_tokens").unwrap_or(0));
                            p.usage = Usage { input: Some(fresh + read + write), output: n("output_tokens"), cache_read: Some(read), cache_write: Some(write) };
                        }
                    } else {
                        p.closed = true;
                    }
                }
                push(&mut messages, &mut chars, "assistant", blocks);
            }
            _ => {}
        }
    }
    finish(&mut pending, &messages, &session, &version)
}

// ---- Codex ------------------------------------------------------------------

/// A transcript item as a Responses `input` item, or nothing when it cannot
/// be sent again (reasoning, settings, encrypted summaries).
fn codex_item(item: &Value) -> Option<Value> {
    match item["type"].as_str()? {
        "message" => {
            let role = item["role"].as_str()?;
            let content: Vec<Value> = item["content"]
                .as_array()?
                .iter()
                .map(|c| {
                    let kind = if role == "assistant" { "output_text" } else { "input_text" };
                    json!({ "type": kind, "text": c["text"].as_str().unwrap_or("[attachment left out]") })
                })
                .collect();
            (!content.is_empty()).then(|| json!({ "type": "message", "role": role, "content": content }))
        }
        "custom_tool_call" => Some(json!({ "type": "custom_tool_call", "call_id": item["call_id"], "name": item["name"], "input": item["input"] })),
        "function_call" => Some(json!({ "type": "function_call", "call_id": item["call_id"], "name": item["name"], "arguments": item["arguments"] })),
        kind @ ("custom_tool_call_output" | "function_call_output") => Some(json!({ "type": kind, "call_id": item["call_id"], "output": item["output"] })),
        _ => None,
    }
}

fn codex_request(items: &[Value], instructions: &Option<String>) -> Value {
    let is_output = |i: &Value| i["type"].as_str().is_some_and(|t| t.ends_with("_output"));
    let call_ids = |outputs: bool| -> HashSet<&str> {
        items.iter().filter(|i| i["call_id"].is_string() && is_output(i) == outputs).filter_map(|i| i["call_id"].as_str()).collect()
    };
    let (calls, outputs) = (call_ids(false), call_ids(true));
    let input: Vec<Value> = items
        .iter()
        .filter(|i| match i["call_id"].as_str() {
            Some(id) => calls.contains(id) && outputs.contains(id),
            None => true,
        })
        .cloned()
        .collect();
    let mut request = json!({ "model": "", "input": input });
    if let Some(text) = instructions {
        request["instructions"] = json!(text);
    }
    request
}

fn codex_file(file: &Path, cutoff: &str, want: Want, sink: Sink) -> Result<()> {
    let text = std::fs::read_to_string(file)?;
    let mut items: Vec<Value> = Vec::new();
    let mut chars = 0usize;
    let mut session = String::new();
    let mut version = None;
    let mut instructions: Option<String> = None;
    let mut model = String::new();
    // A task has started and the model has not answered yet.
    let mut armed: Option<String> = None;
    let mut asked = String::new();
    let mut pending: Option<Pending> = None;

    let mut finish = |pending: &mut Option<Pending>, items: &[Value], session: &str, version: &Option<String>, instructions: &Option<String>| -> Result<()> {
        let Some(p) = pending.take() else { return Ok(()) };
        if p.parts.is_empty() || p.ts.as_str() < cutoff || session.is_empty() {
            return Ok(());
        }
        let built = want(&p.key).then(|| (codex_request(&items[..p.at], instructions), json!([{ "role": "assistant", "parts": p.parts }])));
        sink(Found {
            key: p.key, session: session.to_string(), harness: "codex", version: version.clone(), ts: p.ts, model: p.model,
            task: p.task, chars: p.chars, usage: p.usage, wire: "openai_responses", path: "/v1/responses", built,
        })
    };

    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else { continue };
        let payload = &entry["payload"];
        let ts = entry["timestamp"].as_str().unwrap_or_default();
        match entry["type"].as_str() {
            Some("session_meta") => {
                session = payload["id"].as_str().or(payload["session_id"].as_str()).unwrap_or_default().to_string();
                version = payload["cli_version"].as_str().map(str::to_owned);
                instructions = payload["base_instructions"]["text"].as_str().map(str::to_owned);
            }
            Some("turn_context") => {
                if let Some(m) = payload["model"].as_str() {
                    model = m.to_string();
                }
            }
            Some("token_usage_record") => {
                if let Some(p) = pending.as_mut().filter(|p| p.usage.input.is_none()) {
                    let u = &payload["usage"];
                    p.usage = Usage {
                        input: u["input_tokens"].as_u64(),
                        output: u["output_tokens"].as_u64(),
                        cache_read: u["cached_input_tokens"].as_u64(),
                        cache_write: u["cache_write_input_tokens"].as_u64(),
                    };
                }
            }
            Some("compacted") => {
                finish(&mut pending, &items, &session, &version, &instructions)?;
                items = payload["replacement_history"].as_array().into_iter().flatten().filter_map(codex_item).collect();
                chars = items.iter().map(size).sum();
            }
            Some("event_msg") if payload["type"] == "task_started" => {
                finish(&mut pending, &items, &session, &version, &instructions)?;
                armed = payload["turn_id"].as_str().map(str::to_owned);
            }
            Some("response_item") => {
                let kind = payload["type"].as_str().unwrap_or_default();
                let from_model = kind == "reasoning" || kind.ends_with("_call") || (kind == "message" && payload["role"] == "assistant");
                if from_model {
                    if let Some(key) = armed.take() {
                        pending = Some(Pending {
                            key, ts: ts.to_string(), at: items.len(), chars, task: features::classify(&asked), answer_id: None,
                            parts: Vec::new(), model: model.clone(), usage: Usage::default(), closed: false,
                        });
                    }
                    if let Some(p) = pending.as_mut().filter(|p| !p.closed) {
                        match kind {
                            "message" => p.parts.extend(payload["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).filter(|t| !t.trim().is_empty()).map(text_block)),
                            "custom_tool_call" => p.parts.push(json!({ "type": "toolCall", "name": payload["name"], "arguments": payload["input"] })),
                            "function_call" => p.parts.push(json!({ "type": "toolCall", "name": payload["name"], "arguments": payload["arguments"] })),
                            _ => {}
                        }
                    }
                } else if let Some(p) = pending.as_mut() {
                    p.closed = true;
                }
                if kind == "message" && payload["role"] == "user" {
                    asked = payload["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n");
                }
                if let Some(item) = codex_item(payload) {
                    chars += size(&item);
                    items.push(item);
                }
            }
            _ => {}
        }
    }
    finish(&mut pending, &items, &session, &version, &instructions)
}

// ---- Both -------------------------------------------------------------------

fn recent(root: &Path, depth: usize, since: SystemTime, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            if depth > 0 {
                recent(&path, depth - 1, since, out);
            }
        } else if path.extension().is_some_and(|x| x == "jsonl") && meta.modified().is_ok_and(|m| m >= since) {
            out.push(path);
        }
    }
}

/// The name under [models] for a provider's model id.
fn known_model(config: &Config, id: &str) -> Option<String> {
    let provider_id = |name: &String| config.models[name].model.clone().unwrap_or_else(|| name.clone());
    config
        .models
        .keys()
        .find(|name| provider_id(name) == id)
        .or_else(|| config.models.keys().find(|name| id.strip_prefix(provider_id(name).as_str()).is_some_and(|rest| rest.starts_with('-'))))
        .cloned()
}

pub fn run(config: &Config, store: &Store, options: &Options) -> Result<Summary> {
    if !["claude", "codex", "all"].contains(&options.source.as_str()) {
        bail!("import from `claude`, `codex` or `all`, not `{}`", options.source);
    }
    let route = match &options.route {
        Some(name) if config.routes.contains_key(name) => name.clone(),
        Some(name) => bail!("no route named `{name}`; choose one of: {}", config.routes.keys().cloned().collect::<Vec<_>>().join(", ")),
        None if config.routes.contains_key("code") => "code".to_string(),
        None => config.routes.keys().next().cloned().context("the config has no routes")?,
    };
    let since = SystemTime::now() - Duration::from_secs(options.days.max(0) as u64 * 86_400);
    let cutoff = (time::OffsetDateTime::now_utc() - time::Duration::days(options.days))
        .format(&time::format_description::well_known::Rfc3339)?;

    let mut files: Vec<(PathBuf, bool)> = Vec::new();
    for (wanted, dir, depth, is_codex) in [("claude", &options.claude_dir, 1, false), ("codex", &options.codex_dir, 4, true)] {
        if options.source == wanted || options.source == "all" {
            let mut found = Vec::new();
            recent(dir, depth, since, &mut found);
            found.sort();
            files.extend(found.into_iter().map(|f| (f, is_codex)));
        }
    }
    let read = |file: &Path, is_codex: bool, want: Want, sink: Sink| {
        if is_codex { codex_file(file, &cutoff, want, sink) } else { claude_file(file, &cutoff, want, sink) }
    };

    let mut summary = Summary { dry_run: options.dry_run, route: route.clone(), files: files.len(), ..Default::default() };
    let existing: HashSet<String> = store.read_turns()?.into_iter().map(|t| t.turn_id).collect();

    // First pass: what is there. Nothing is built or kept.
    let mut candidates: Vec<(String, String)> = Vec::new();
    let mut sessions: HashSet<String> = HashSet::new();
    for (file, is_codex) in &files {
        let result = read(file, *is_codex, &|_| false, &mut |found: Found| {
            summary.found += 1;
            sessions.insert(found.session.clone());
            let id = turn_id(found.harness, &found.session, &found.key);
            if config.routes.contains_key(&found.model) {
                summary.through_hotroute += 1;
            } else if existing.contains(&id) {
                summary.already_imported += 1;
            } else if found.chars > options.max_chars {
                summary.too_long += 1;
            } else {
                candidates.push((found.ts, id));
            }
            Ok(())
        });
        if result.is_err() {
            summary.unreadable_files += 1;
        }
    }
    summary.sessions = sessions.len();
    candidates.sort_by(|a, b| b.cmp(a));
    summary.over_the_limit = candidates.len().saturating_sub(options.max);
    let chosen: HashSet<String> = candidates.into_iter().take(options.max).map(|(_, id)| id).collect();

    // Second pass: build and store the chosen turns, one at a time.
    let mut seq: HashMap<String, u64> = HashMap::new();
    let mut known_sessions: HashSet<String> = HashSet::new();
    for (file, is_codex) in &files {
        let harness = if *is_codex { "codex" } else { "claude-code" };
        let wanted = |session: &str, key: &str| chosen.contains(&turn_id(harness, session, key));
        // The parser knows the key before the session only for Claude Code, so match on either.
        let any = |key: &str| sessions.iter().any(|s| wanted(s, key));
        let _ = read(file, *is_codex, &any, &mut |found: Found| {
            let id = turn_id(found.harness, &found.session, &found.key);
            if !chosen.contains(&id) {
                return Ok(());
            }
            let model = known_model(config, &found.model);
            if model.is_none() && !found.model.is_empty() {
                summary.unknown_models.insert(found.model.clone());
            }
            let name = model.clone().unwrap_or_else(|| found.model.clone());
            *summary.by_source.entry(found.harness.into()).or_default() += 1;
            *summary.by_task.entry(found.task.into()).or_default() += 1;
            *summary.by_model.entry(name.clone()).or_default() += 1;
            if summary.first.as_ref().is_none_or(|f| &found.ts < f) {
                summary.first = Some(found.ts.clone());
            }
            if summary.last.as_ref().is_none_or(|l| &found.ts > l) {
                summary.last = Some(found.ts.clone());
            }
            summary.imported += 1;
            let Some((mut request, mut response)) = found.built.filter(|_| !options.dry_run) else { return Ok(()) };

            request["model"] = json!(route);
            let mut turn = capture::new_turn(
                id.clone(),
                found.wire,
                found.path,
                DecisionRecord {
                    route: route.clone(),
                    route_table_version: "imported".into(),
                    engine: ENGINE.into(),
                    algorithm: None,
                    selected_model: name.clone(),
                    fallbacks: Vec::new(),
                    reason: "imported".into(),
                    evidence: json!({ "source": found.harness }),
                    pinned: false,
                    pin: None,
                    decision_ms: 0.0,
                    decision_calls: Vec::new(),
                },
            );
            turn.session_id = Some(found.session.clone());
            let n = seq.entry(found.session.clone()).or_default();
            turn.seq = *n;
            *n += 1;
            turn.ts = found.ts.clone();
            turn.features = Some(features::extract(found.wire, &request));
            store.record_request(&mut turn, request, CaptureMode::Content)?;
            store.append_turn(&turn)?;
            if known_sessions.insert(found.session.clone()) {
                store.append_session(&SessionRecord {
                    session_id: found.session.clone(),
                    harness: found.harness.into(),
                    harness_version: found.version.clone(),
                    user: None,
                    started_at: found.ts.clone(),
                    capture: "content".into(),
                })?;
            }
            crate::mask::mask_value(&mut response);
            let (input, output) = (found.usage.input, found.usage.output);
            let cost = input.zip(output).and_then(|(i, o)| config.priced(&name, i, o));
            let served = Served {
                schema: SCHEMA,
                subject: "turn".into(),
                id,
                ts: found.ts,
                model: Some(name),
                provider_model: Some(found.model),
                status: "ok".into(),
                input_tokens: input,
                output_tokens: output,
                cache_read_tokens: found.usage.cache_read,
                cache_write_tokens: found.usage.cache_write,
                cost_usd: cost,
                cost_source: cost.map(|_| "config".into()),
                response_ref: Some(store.put_blob(&turn.owner, &response)?),
                response_source: Some("transcript".into()),
                ..Default::default()
            };
            store.append_dated("served", &served.ts, &served)
        });
    }
    Ok(summary)
}

/// What `hotroute import` prints.
pub fn render(s: &Summary) -> String {
    let list = |m: &BTreeMap<String, usize>| {
        let mut rows: Vec<_> = m.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1));
        rows.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ")
    };
    let mut out = format!("{} transcript files, {} sessions, {} turns where you spoke.\n", s.files, s.sessions, s.found);
    out.push_str(&format!(
        "{} {} turns onto route `{}`",
        if s.dry_run { "Would import" } else { "Imported" },
        s.imported,
        s.route
    ));
    if let (Some(first), Some(last)) = (&s.first, &s.last) {
        out.push_str(&format!(", from {} to {}", &first[..first.len().min(10)], &last[..last.len().min(10)]));
    }
    out.push_str(".\n");
    for (label, n) in [("already imported", s.already_imported), ("went through hotroute at the time, so are already recorded", s.through_hotroute), ("left out as too long", s.too_long), ("older ones left out by --max", s.over_the_limit), ("files that could not be read", s.unreadable_files)] {
        if n > 0 {
            out.push_str(&format!("  {n} {label}\n"));
        }
    }
    if s.imported > 0 {
        out.push_str(&format!("From: {}\nKind of work: {}\nAnswered by: {}\n", list(&s.by_source), list(&s.by_task), list(&s.by_model)));
    }
    if !s.unknown_models.is_empty() {
        out.push_str(&format!(
            "No entry under [models] matches: {}. Add one with that id as `model` to compare against it by name.\n",
            s.unknown_models.iter().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    if !s.dry_run && s.imported > 0 {
        out.push_str("\nNext: try them on another model, for example\n  hotroute replay --to <model> --task debugging --last 10\n");
    }
    out
}
