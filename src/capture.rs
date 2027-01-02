//! Writes turn records and request content to disk, in the format described
//! in docs/SCHEMA.md.
//!
//! Layout under the data directory:
//!   turns/<date>.jsonl            one line per turn, append-only
//!   sessions.jsonl                one line per session, written when first seen
//!   blobs/<owner>/<aa>/<hash>     gzip, one per message / tool set / system prompt
//!
//! Content is masked first, then split and stored by hash, so a turn adds only
//! what is new. Writing happens on its own task after the decision has been
//! returned.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};

use crate::config::CaptureMode;
use crate::features::Features;
use crate::mask;

pub const SCHEMA: u32 = 1;
/// Local mode has one user.
pub const LOCAL_OWNER: &str = "local";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Turn {
    pub schema: u32,
    pub turn_id: String,
    pub session_id: Option<String>,
    pub seq: u64,
    pub ts: String,
    pub trace_id: Option<String>,
    pub owner: String,
    pub wire_format: String,
    pub path: String,
    pub envelope: Option<Value>,
    pub system_ref: Option<String>,
    pub tools_ref: Option<String>,
    pub message_refs: Vec<String>,
    pub request_bytes: u64,
    pub prefix_hash: Option<String>,
    pub replayable: bool,
    pub not_replayable_reason: Option<String>,
    pub decision: DecisionRecord,
    /// Derived from the request in memory; holds no content.
    #[serde(default)]
    pub features: Option<Features>,
    /// Protocol headers the request was sent with that a replay must repeat
    /// (`anthropic-beta`, `anthropic-version`). Never credentials.
    #[serde(default)]
    pub protocol: std::collections::BTreeMap<String, String>,
    pub checks: Checks,
}

/// What happened afterwards. Many per turn.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Signal {
    pub schema: u32,
    pub ts: String,
    pub session_id: Option<String>,
    /// The turn the signal is about.
    pub turn_id: String,
    /// `tool_ok`, `tool_error`, `user_turn`, `route_changed`.
    pub kind: String,
    pub count: u64,
    pub source: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DecisionRecord {
    pub route: String,
    pub route_table_version: String,
    pub engine: String,
    pub algorithm: Option<String>,
    pub selected_model: String,
    pub fallbacks: Vec<String>,
    pub reason: String,
    pub evidence: Value,
    pub pinned: bool,
    /// What session pinning did on this turn: `state` is `new`, `kept`,
    /// `held` (a different choice was set aside to keep the cache warm) or
    /// `switched`, with the reason and the models involved.
    #[serde(default)]
    pub pin: Option<Value>,
    pub decision_ms: f64,
    pub decision_calls: Vec<Value>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Checks {
    pub masked: usize,
    pub policy: Vec<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionRecord {
    pub session_id: String,
    pub harness: String,
    pub harness_version: Option<String>,
    pub user: Option<String>,
    pub started_at: String,
    pub capture: String,
}

/// `claude-cli/2.1.269 (external, sdk-cli)` -> (`claude-code`, `2.1.269`).
pub fn harness_from_user_agent(user_agent: Option<&str>) -> (String, Option<String>) {
    let Some(ua) = user_agent else { return ("unknown".into(), None) };
    let first = ua.split_whitespace().next().unwrap_or("");
    let (name, version) = match first.split_once('/') {
        Some((n, v)) => (n, Some(v.to_string())),
        None => (first, None),
    };
    let lower = name.to_ascii_lowercase();
    let harness = if lower.starts_with("claude-cli") || lower.starts_with("claude-code") {
        "claude-code"
    } else if lower.starts_with("codex") {
        "codex"
    } else if lower.starts_with("cursor") {
        "cursor"
    } else {
        return ("unknown".into(), None);
    };
    (harness.into(), version)
}

/// Where each format keeps its system prompt and message list.
struct Shape {
    system: Option<&'static str>,
    messages: &'static str,
}

fn shape(wire_format: &str) -> Shape {
    match wire_format {
        "anthropic_messages" => Shape { system: Some("system"), messages: "messages" },
        "openai_responses" => Shape { system: Some("instructions"), messages: "input" },
        _ => Shape { system: None, messages: "messages" },
    }
}

pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        std::fs::create_dir_all(root.join("turns"))?;
        std::fs::create_dir_all(root.join("blobs"))?;
        Ok(Self { root: root.to_path_buf() })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn blob_path(&self, owner: &str, hash: &str) -> PathBuf {
        let hex = hash.trim_start_matches("sha256:");
        self.root.join("blobs").join(owner).join(&hex[..2]).join(hex)
    }

    /// Stores `value` under its hash unless it is already there.
    pub fn put_blob(&self, owner: &str, value: &Value) -> Result<String> {
        // serde_json keeps object keys sorted, so this text is canonical.
        let text = serde_json::to_vec(value)?;
        let hash = format!("sha256:{}", hex::encode(Sha256::digest(&text)));
        let path = self.blob_path(owner, &hash);
        if !path.exists() {
            std::fs::create_dir_all(path.parent().unwrap())?;
            let tmp = path.with_extension(format!("tmp{}", std::process::id()));
            let mut encoder = GzEncoder::new(std::fs::File::create(&tmp)?, Compression::fast());
            encoder.write_all(&text)?;
            encoder.finish()?;
            std::fs::rename(tmp, &path)?;
        }
        Ok(hash)
    }

    pub fn get_blob(&self, owner: &str, hash: &str) -> Result<Value> {
        let path = self.blob_path(owner, hash);
        let file = std::fs::File::open(&path).with_context(|| format!("missing blob {hash}"))?;
        let mut text = Vec::new();
        GzDecoder::new(file).read_to_end(&mut text)?;
        Ok(serde_json::from_slice(&text)?)
    }

    /// Fills the request part of `turn` from `request`, storing content when
    /// capture is on. The request is masked in place first.
    pub fn record_request(&self, turn: &mut Turn, mut request: Value, mode: CaptureMode) -> Result<()> {
        turn.request_bytes = serde_json::to_vec(&request)?.len() as u64;
        turn.checks.masked = mask::mask_value(&mut request);

        let Value::Object(mut body) = request else {
            turn.replayable = false;
            turn.not_replayable_reason = Some("not_an_object".into());
            return Ok(());
        };
        let server_side_state = body.get("previous_response_id").is_some_and(|v| !v.is_null())
            || body.get("conversation").is_some_and(|v| !v.is_null());

        let shape = shape(&turn.wire_format);
        let system = shape.system.and_then(|key| body.remove(key));
        let tools = body.remove("tools");
        // A Responses `input` may be a plain string; that stays in the envelope.
        let messages = match body.get(shape.messages) {
            Some(Value::Array(_)) => match body.remove(shape.messages) {
                Some(Value::Array(items)) => Some(items),
                _ => None,
            },
            _ => None,
        };
        turn.envelope = Some(Value::Object(body));

        if mode == CaptureMode::Metadata {
            turn.replayable = false;
            turn.not_replayable_reason = Some("capture_off".into());
            return Ok(());
        }

        let owner = turn.owner.clone();
        if let Some(system) = &system {
            turn.system_ref = Some(self.put_blob(&owner, system)?);
        }
        if let Some(tools) = &tools {
            turn.tools_ref = Some(self.put_blob(&owner, tools)?);
        }
        if let Some(messages) = &messages {
            for message in messages {
                turn.message_refs.push(self.put_blob(&owner, message)?);
            }
        }
        // Equal prefixes mean a provider cache hit is possible.
        let mut prefix = Sha256::new();
        prefix.update(turn.system_ref.as_deref().unwrap_or("-"));
        prefix.update(turn.tools_ref.as_deref().unwrap_or("-"));
        let all_but_last = turn.message_refs.len().saturating_sub(1);
        for hash in &turn.message_refs[..all_but_last] {
            prefix.update(hash);
        }
        turn.prefix_hash = Some(format!("sha256:{}", hex::encode(prefix.finalize())));

        turn.replayable = !server_side_state;
        if server_side_state {
            turn.not_replayable_reason = Some("server_side_state".into());
        }
        Ok(())
    }

    /// The request as it was sent (after masking), rebuilt from a turn record.
    pub fn rebuild_request(&self, turn: &Turn) -> Result<Value> {
        let mut body: Map<String, Value> = match &turn.envelope {
            Some(Value::Object(map)) => map.clone(),
            _ => anyhow::bail!("turn {} has no stored request", turn.turn_id),
        };
        if turn.not_replayable_reason.as_deref() == Some("capture_off") {
            anyhow::bail!("turn {} was recorded with content capture off", turn.turn_id);
        }
        let shape = shape(&turn.wire_format);
        if let (Some(key), Some(hash)) = (shape.system, &turn.system_ref) {
            body.insert(key.into(), self.get_blob(&turn.owner, hash)?);
        }
        if let Some(hash) = &turn.tools_ref {
            body.insert("tools".into(), self.get_blob(&turn.owner, hash)?);
        }
        if !turn.message_refs.is_empty() || !body.contains_key(shape.messages) {
            let mut messages = Vec::with_capacity(turn.message_refs.len());
            for hash in &turn.message_refs {
                messages.push(self.get_blob(&turn.owner, hash)?);
            }
            body.insert(shape.messages.into(), Value::Array(messages));
        }
        Ok(Value::Object(body))
    }

    /// Appends one record to `<kind>/<date>.jsonl`.
    pub fn append_dated<T: Serialize>(&self, kind: &str, ts: &str, record: &T) -> Result<()> {
        std::fs::create_dir_all(self.root.join(kind))?;
        let date = ts.get(..10).unwrap_or("undated");
        self.append(&format!("{kind}/{date}.jsonl"), &serde_json::to_value(record)?)
    }

    /// Every record under `<kind>/`, oldest first. Lines that do not parse
    /// (for example from a newer version) are skipped.
    pub fn read_all<T: serde::de::DeserializeOwned>(&self, kind: &str) -> Result<Vec<T>> {
        let dir = self.root.join(kind);
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
            .collect();
        files.sort();
        let mut out = Vec::new();
        for file in files {
            for line in std::fs::read_to_string(&file)?.lines() {
                if let Ok(record) = serde_json::from_str::<T>(line) {
                    out.push(record);
                }
            }
        }
        Ok(out)
    }

    fn append(&self, relative: &str, line: &Value) -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join(relative))?;
        let mut text = serde_json::to_vec(line)?;
        text.push(b'\n');
        file.write_all(&text)?;
        Ok(())
    }

    pub fn append_turn(&self, turn: &Turn) -> Result<()> {
        let date = turn.ts.get(..10).unwrap_or("undated");
        self.append(&format!("turns/{date}.jsonl"), &serde_json::to_value(turn)?)
    }

    pub fn append_session(&self, session: &SessionRecord) -> Result<()> {
        self.append("sessions.jsonl", &serde_json::to_value(session)?)
    }

    /// Every turn on disk, oldest first.
    pub fn read_turns(&self) -> Result<Vec<Turn>> {
        self.read_all("turns")
    }
}

enum Job {
    Turn {
        turn: Box<Turn>,
        request: Value,
        mode: CaptureMode,
        session: Option<SessionRecord>,
        signals: Vec<Signal>,
    },
    Flush(oneshot::Sender<()>),
}

/// Hands turns to a single writer task, so records land in order and the
/// decision call never waits on the disk.
#[derive(Clone)]
pub struct Recorder {
    tx: mpsc::UnboundedSender<Job>,
}

impl Recorder {
    pub fn start(store: Store) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<Job>();
        tokio::task::spawn_blocking(move || {
            while let Some(job) = rx.blocking_recv() {
                match job {
                    Job::Turn { mut turn, request, mode, session, signals } => {
                        let result = (|| -> Result<()> {
                            if let Some(session) = &session {
                                store.append_session(session)?;
                            }
                            store.record_request(&mut turn, request, mode)?;
                            store.append_turn(&turn)?;
                            for signal in &signals {
                                store.append_dated("signals", &signal.ts, signal)?;
                            }
                            Ok(())
                        })();
                        if let Err(error) = result {
                            eprintln!("hotroute: could not record turn {}: {error:#}", turn.turn_id);
                        }
                    }
                    Job::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
        });
        Self { tx }
    }

    pub fn record(
        &self,
        turn: Turn,
        request: Value,
        mode: CaptureMode,
        session: Option<SessionRecord>,
        signals: Vec<Signal>,
    ) {
        let _ = self.tx.send(Job::Turn { turn: Box::new(turn), request, mode, session, signals });
    }

    /// Resolves once everything handed over so far is on disk.
    pub async fn flush(&self) {
        let (done, wait) = oneshot::channel();
        if self.tx.send(Job::Flush(done)).is_ok() {
            let _ = wait.await;
        }
    }
}

pub fn now_rfc3339() -> String {
    use time::format_description::well_known::Rfc3339;
    time::OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_default()
}

/// Whole seconds from one timestamp to a later one.
pub fn seconds_between(earlier: &str, later: &str) -> Option<i64> {
    use time::format_description::well_known::Rfc3339;
    let a = time::OffsetDateTime::parse(earlier, &Rfc3339).ok()?;
    let b = time::OffsetDateTime::parse(later, &Rfc3339).ok()?;
    Some((b - a).whole_seconds())
}

/// An empty turn; the request part is filled by [`Store::record_request`].
pub fn new_turn(turn_id: String, wire_format: &str, path: &str, decision: DecisionRecord) -> Turn {
    Turn {
        schema: SCHEMA,
        turn_id,
        session_id: None,
        seq: 0,
        ts: now_rfc3339(),
        trace_id: None,
        owner: LOCAL_OWNER.into(),
        wire_format: wire_format.into(),
        path: path.into(),
        envelope: None,
        system_ref: None,
        tools_ref: None,
        message_refs: Vec::new(),
        request_bytes: 0,
        prefix_hash: None,
        replayable: false,
        not_replayable_reason: None,
        decision,
        features: None,
        protocol: Default::default(),
        checks: Checks::default(),
    }
}
