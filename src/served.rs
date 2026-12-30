//! What actually answered a turn or a replay: model, status, tokens, cost,
//! timing and (when capture is `content`) the response.
//!
//! The source is the gateway's request log, looked up by trace id. Turn
//! records are append-only, so these are written beside them and merged when
//! read.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::capture::{SCHEMA, Store, now_rfc3339};
use crate::config::{CaptureMode, Config};
use crate::table::Tables;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Served {
    pub schema: u32,
    /// `turn` or `run`.
    pub subject: String,
    /// The turn id or run id.
    pub id: String,
    pub trace_id: String,
    pub ts: String,
    /// The model by its name under [models].
    pub model: Option<String>,
    /// The model id the provider was sent, as the gateway logged it.
    #[serde(default)]
    pub provider_model: Option<String>,
    pub provider: Option<String>,
    /// `ok`, `error`, or `missing` when the gateway had no record in time.
    pub status: String,
    pub http_status: Option<i64>,
    pub error: Option<String>,
    pub finish_reason: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    /// `gateway` or `config`: where the cost figure came from.
    pub cost_source: Option<String>,
    pub ttft_ms: Option<f64>,
    pub duration_ms: Option<f64>,
    /// The response as ordered parts: text, tool call, reasoning.
    pub response_ref: Option<String>,
    pub response_source: Option<String>,
}

/// Looks one request up in the gateway's log by trace id.
pub async fn lookup(
    http: &reqwest::Client,
    config: &Config,
    trace_id: &str,
) -> Result<Option<(Served, Option<Value>)>> {
    let admin = config.gateway_admin_url();
    let found: Value = http
        .post(format!("{admin}/api/logs/search"))
        .json(&json!({ "limit": 1, "includeAttributes": true, "filters": { "traceId": trace_id } }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let Some(entry) = found["logs"].as_array().and_then(|l| l.first()) else {
        return Ok(None);
    };
    let attrs = &entry["attributes"];
    let int = |v: &Value| v.as_u64();
    let attr = |name: &str| attrs.get(name).cloned().unwrap_or(Value::Null);

    let mut served = Served {
        schema: SCHEMA,
        trace_id: trace_id.to_string(),
        ts: now_rfc3339(),
        provider_model: entry["genAi"]["requestModel"].as_str().map(str::to_owned),
        provider: entry["genAi"]["providerName"].as_str().map(str::to_owned),
        http_status: entry["httpStatus"].as_i64(),
        error: entry["error"].as_str().map(str::to_owned),
        finish_reason: attr("gen_ai.response.finish_reasons")
            .as_array()
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map(str::to_owned),
        input_tokens: int(&entry["usage"]["inputTokens"]),
        output_tokens: int(&entry["usage"]["outputTokens"]),
        cache_read_tokens: int(&attr("gen_ai.usage.cache_read.input_tokens")),
        cache_write_tokens: int(&attr("gen_ai.usage.cache_creation.input_tokens"))
            .or_else(|| int(&attr("gen_ai.usage.cache_write.input_tokens"))),
        // The gateway reports first-token time in seconds.
        ttft_ms: attr("agw.ai.time_to_first_token").as_f64().map(|s| (s * 1e6).round() / 1e3),
        duration_ms: entry["durationMs"].as_f64(),
        ..Default::default()
    };
    served.status = match (served.http_status, &served.error) {
        (Some(code), None) if (200..300).contains(&code) => "ok",
        _ => "error",
    }
    .into();
    if let Some(cost) = entry["cost"].as_f64() {
        served.cost_usd = Some(cost);
        served.cost_source = Some("gateway".into());
    }

    let mut response = None;
    if config.server.capture == CaptureMode::Content && entry["hasPayload"] == true {
        if let Some(id) = entry["id"].as_str() {
            let full: Value = http
                .post(format!("{admin}/api/logs/get"))
                .json(&json!({ "id": id, "includePayload": true }))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let completion = &full["log"]["payload"]["responseCompletion"];
            if !completion.is_null() {
                response = Some(completion.clone());
            }
        }
    }
    Ok(Some((served, response)))
}

/// Polls until the gateway has written its record, then stores the result.
/// The gateway writes its log a few seconds after a request completes.
pub async fn wait_and_store(
    http: &reqwest::Client,
    config: &Config,
    store: &Store,
    subject: &str,
    id: &str,
    owner: &str,
    model: &str,
    trace_id: &str,
    timeout: Duration,
    // What the caller itself saw go wrong, for when the gateway's record has
    // a status but no reason.
    seen_error: Option<String>,
) -> Served {
    let started = Instant::now();
    let mut found = None;
    while started.elapsed() < timeout {
        match lookup(http, config, trace_id).await {
            Ok(Some(hit)) => {
                found = Some(hit);
                break;
            }
            Ok(None) | Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    }
    let mut served = match found {
        Some((mut served, response)) => {
            if let Some(response) = response {
                match store.put_blob(owner, &response) {
                    Ok(hash) => {
                        served.response_ref = Some(hash);
                        served.response_source = Some("gateway_log".into());
                    }
                    Err(e) => eprintln!("hotroute: could not store a response: {e:#}"),
                }
            }
            served
        }
        None => Served {
            schema: SCHEMA,
            trace_id: trace_id.to_string(),
            ts: now_rfc3339(),
            status: "missing".into(),
            ..Default::default()
        },
    };
    served.subject = subject.into();
    served.id = id.into();
    // The gateway logs the provider's model id; keep our own name for it.
    served.model = Some(model.to_string());
    if served.status != "ok" && served.error.is_none() {
        served.error = seen_error;
    }
    if served.cost_usd.is_none() {
        if let (Some(i), Some(o)) = (served.input_tokens, served.output_tokens) {
            if let Some(cost) = config.priced(model, i, o) {
                served.cost_usd = Some(cost);
                served.cost_source = Some("config".into());
            }
        }
    }
    if let Err(e) = store.append_dated("served", &served.ts, &served) {
        eprintln!("hotroute: could not record what served {id}: {e:#}");
    }
    served
}

/// The latest record for each turn or run id.
pub fn by_id(store: &Store) -> Result<HashMap<String, Served>> {
    let mut map = HashMap::new();
    for served in store.read_all::<Served>("served")? {
        // A later record replaces an earlier `missing` one.
        map.insert(served.id.clone(), served);
    }
    Ok(map)
}

/// Follows live turns: for each one, waits for the gateway's record.
#[derive(Clone)]
pub struct Collector {
    tx: mpsc::UnboundedSender<(String, String, String, String)>,
}

impl Collector {
    pub fn start(tables: Arc<Tables>, store: Arc<Store>) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<(String, String, String, String)>();
        tokio::spawn(async move {
            let http = reqwest::Client::new();
            while let Some((turn_id, owner, model, trace_id)) = rx.recv().await {
                let (tables, store, http) = (Arc::clone(&tables), Arc::clone(&store), http.clone());
                tokio::spawn(async move {
                    // A turn can run for minutes before the gateway logs it.
                    let config = tables.current().config.clone();
                    wait_and_store(
                        &http, &config, &store, "turn", &turn_id, &owner, &model, &trace_id,
                        Duration::from_secs(900),
                        None,
                    )
                    .await;
                });
            }
        });
        Self { tx }
    }

    /// A collector that drops everything, for running without a gateway.
    pub fn disabled() -> Self {
        let (tx, _rx) = mpsc::unbounded_channel();
        Self { tx }
    }

    pub fn follow(&self, turn_id: &str, owner: &str, model: &str, trace_id: &str) {
        let _ = self.tx.send((turn_id.into(), owner.into(), model.into(), trace_id.into()));
    }
}
