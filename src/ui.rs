//! The local UI: one page, and the small API it reads and acts through.
//!
//! `GET /` is the page. `GET /api/state` is everything the page shows, built
//! from the records on disk each time it is asked for. The `POST` calls change
//! the route table or start a replay, exactly as the commands of the same name
//! do.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use axum::extract::{Query, State as AxumState};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::capture::{SessionRecord, Signal, Store, Turn};
use crate::config::Config;
use crate::judge::{self, Judgment};
use crate::replay::{self, Run, Selection};
use crate::report::{self, Compared};
use crate::served::{self, Served};
use crate::table::Tables;
use crate::{apply, features};

const PAGE: &str = include_str!("../ui/index.html");

/// A replay is judged proven at this many compared turns.
pub const EVIDENCE_BAR: usize = 20;
/// Faster than baseline by this share, with quality held, is "on fire".
pub const FIRE_AT: f64 = 0.15;
/// Slower than baseline by this share is "held back".
pub const ICE_AT: f64 = -0.25;
/// Live turns needed after a change before its effect is called.
pub const LIVE_TURNS_TO_CALL: usize = 3;
/// A turn with no answer recorded is shown as in flight for this long.
const IN_FLIGHT_SECS: i64 = 180;

#[derive(Clone, Default)]
pub struct Job {
    id: u64,
    label: String,
    /// `running`, `done` or `failed`.
    status: String,
    detail: String,
}

#[derive(Clone)]
pub struct Ui {
    tables: Arc<Tables>,
    jobs: Arc<Mutex<Vec<Job>>>,
}

pub fn router(tables: Arc<Tables>) -> Router {
    let ui = Ui { tables, jobs: Arc::new(Mutex::new(Vec::new())) };
    Router::new()
        .route("/", get(|| async { Html(PAGE) }))
        .route("/api/state", get(state))
        .route("/api/turn", get(turn_detail))
        .route("/api/ask", post(ask_question))
        .route("/api/apply", post(apply_change))
        .route("/api/undo", post(undo_change))
        .route("/api/config", post(edit_config))
        .route("/api/connect", post(connect_tool))
        .route("/api/autostart", post(set_autostart))
        .route("/api/replay", post(start_replay))
        .with_state(ui)
}

fn fail(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

/// Calls that change something are only accepted from the page itself: a
/// local address in `Host`, and no other site in `Origin`. This keeps a web
/// page open in the same browser from driving hotroute.
fn local_only(headers: &HeaderMap) -> Result<(), Response> {
    let text = |name| headers.get(name).and_then(|v: &axum::http::HeaderValue| v.to_str().ok());
    let host = text(header::HOST).unwrap_or("");
    let name = host.rsplit_once(':').map_or(host, |(n, _)| n);
    if !matches!(name, "127.0.0.1" | "localhost" | "[::1]") {
        return Err(fail(StatusCode::FORBIDDEN, "hotroute answers only at its own local address"));
    }
    if let Some(origin) = text(header::ORIGIN) {
        if origin != format!("http://{host}") {
            return Err(fail(StatusCode::FORBIDDEN, "another site cannot use hotroute"));
        }
    }
    Ok(())
}

async fn state(AxumState(ui): AxumState<Ui>, headers: HeaderMap) -> Response {
    // Reads are checked too: a page on another site must not see your records.
    if let Err(refused) = local_only(&headers) {
        return refused;
    }
    let table = ui.tables.current();
    let jobs = ui.jobs.lock().unwrap().clone();
    let config = table.config.clone();
    let error = ui.tables.last_error();
    let built = tokio::task::spawn_blocking(move || build(&config, &jobs, error)).await;
    match built {
        Ok(Ok(mut value)) => {
            // How to start each tool through this hotroute, for the page to show.
            let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "hotroute".into());
            let path = std::fs::canonicalize(ui.tables.path()).unwrap_or_else(|_| ui.tables.path().to_path_buf());
            let gateway = table.config.gateway_url();
            let up = gateway.strip_prefix("http://").and_then(|a| a.parse::<std::net::SocketAddr>().ok())
                .is_some_and(|a| std::net::TcpStream::connect_timeout(&a, std::time::Duration::from_millis(150)).is_ok());
            value["connect"] = json!({
                "command": format!("{exe} -c {}", path.display()),
                "config_file": path.display().to_string(),
                "env_file": path.parent().map(|d| d.join(".env").display().to_string()),
                "gateway_up": up,
                "routes": crate::connect::TOOLS.iter().map(|t| (t.to_string(), crate::connect::default_route(&table.config, t))).collect::<std::collections::BTreeMap<_, _>>(),
                "tools": crate::connect::TOOLS,
                "connected": crate::connect::TOOLS.iter().map(|t| (t.to_string(), crate::connect::home().is_ok_and(|h| crate::connect::is_connected(&table.config, t, &h)))).collect::<std::collections::BTreeMap<_, _>>(),
                "autostart": crate::connect::home().is_ok_and(|h| crate::connect::agent_file(&h).exists()),
            });
            Json(value).into_response()
        }
        Ok(Err(e)) => fail(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct ApplyCall {
    /// `route/task/model`.
    change: String,
}

async fn apply_change(AxumState(ui): AxumState<Ui>, headers: HeaderMap, Json(call): Json<ApplyCall>) -> Response {
    if let Err(refused) = local_only(&headers) {
        return refused;
    }
    match apply::apply(ui.tables.path(), &call.change) {
        Ok(message) => {
            ui.tables.reload();
            Json(json!({ "ok": true, "message": message })).into_response()
        }
        Err(e) => fail(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

#[derive(Deserialize)]
struct ConnectCall {
    tool: String,
    on: bool,
}

async fn connect_tool(AxumState(ui): AxumState<Ui>, headers: HeaderMap, Json(call): Json<ConnectCall>) -> Response {
    if let Err(refused) = local_only(&headers) {
        return refused;
    }
    let config = ui.tables.current().config.clone();
    let done = crate::connect::home().and_then(|home| match call.on {
        true => crate::connect::connect(&config, &call.tool, None, &home),
        false => crate::connect::disconnect(&config, &call.tool, &home),
    });
    match done {
        Ok(message) => Json(json!({ "ok": true, "message": message })).into_response(),
        Err(e) => fail(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

#[derive(Deserialize)]
struct AutostartCall {
    on: bool,
}

async fn set_autostart(AxumState(ui): AxumState<Ui>, headers: HeaderMap, Json(call): Json<AutostartCall>) -> Response {
    if let Err(refused) = local_only(&headers) {
        return refused;
    }
    // Turning it on hands this very process over to the system, which starts
    // a fresh copy: that is done from the command line, not from here.
    if call.on {
        return fail(StatusCode::BAD_REQUEST, "run `hotroute autostart on` in a terminal: it restarts hotroute under the system's care");
    }
    match crate::connect::home().and_then(|home| crate::connect::autostart(false, ui.tables.path(), &home)) {
        Ok(message) => Json(json!({ "ok": true, "message": message })).into_response(),
        Err(e) => fail(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

async fn edit_config(AxumState(ui): AxumState<Ui>, headers: HeaderMap, Json(change): Json<apply::Edit>) -> Response {
    if let Err(refused) = local_only(&headers) {
        return refused;
    }
    match apply::edit(ui.tables.path(), &change) {
        Ok(message) => {
            ui.tables.reload();
            Json(json!({ "ok": true, "message": message })).into_response()
        }
        Err(e) => fail(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

async fn undo_change(AxumState(ui): AxumState<Ui>, headers: HeaderMap) -> Response {
    if let Err(refused) = local_only(&headers) {
        return refused;
    }
    match apply::undo(ui.tables.path()) {
        Ok(message) => {
            ui.tables.reload();
            Json(json!({ "ok": true, "message": message })).into_response()
        }
        Err(e) => fail(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

#[derive(Deserialize)]
struct AskCall {
    question: String,
}

/// Sends a question and a trimmed copy of the page's numbers to the ask model.
async fn ask_question(AxumState(ui): AxumState<Ui>, headers: HeaderMap, Json(call): Json<AskCall>) -> Response {
    if let Err(refused) = local_only(&headers) {
        return refused;
    }
    let question: String = call.question.trim().chars().take(crate::ask::MAX_QUESTION).collect();
    if question.is_empty() {
        return fail(StatusCode::BAD_REQUEST, "ask a question first");
    }
    let config = ui.tables.current().config.clone();
    let Some(model) = crate::ask::model(&config) else {
        return fail(StatusCode::BAD_REQUEST, "no model has a key set; add one under [models], or name one under [ask]");
    };
    let jobs = ui.jobs.lock().unwrap().clone();
    let for_build = config.clone();
    let state = match tokio::task::spawn_blocking(move || build(&for_build, &jobs, None)).await {
        Ok(Ok(state)) => state,
        Ok(Err(e)) => return fail(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
        Err(e) => return fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    match crate::ask::ask(&reqwest::Client::new(), &config, &model, &question, &state).await {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => fail(StatusCode::BAD_GATEWAY, format!("{e:#}")),
    }
}

#[derive(Deserialize)]
struct TurnQuery {
    id: String,
}

/// One turn explained, as `hotroute trace` prints it.
async fn turn_detail(AxumState(ui): AxumState<Ui>, headers: HeaderMap, Query(query): Query<TurnQuery>) -> Response {
    if let Err(refused) = local_only(&headers) {
        return refused;
    }
    let config = ui.tables.current().config.clone();
    let text = tokio::task::spawn_blocking(move || {
        Store::open(&config.server.data_dir).and_then(|store| crate::trace::render(&store, Some(&query.id)))
    })
    .await;
    match text {
        Ok(Ok(text)) => Json(json!({ "text": text })).into_response(),
        Ok(Err(e)) => fail(StatusCode::NOT_FOUND, format!("{e:#}")),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct ReplayCall {
    to: String,
    route: Option<String>,
    task: Option<String>,
    /// One turn by id, in place of the latest matching ones.
    turn: Option<String>,
    #[serde(default = "default_last")]
    last: usize,
}

fn default_last() -> usize {
    EVIDENCE_BAR
}

/// Starts a replay and returns at once; the page follows it under `jobs`.
async fn start_replay(AxumState(ui): AxumState<Ui>, headers: HeaderMap, Json(call): Json<ReplayCall>) -> Response {
    if let Err(refused) = local_only(&headers) {
        return refused;
    }
    let config = ui.tables.current().config.clone();
    if !config.models.contains_key(&call.to) {
        return fail(StatusCode::BAD_REQUEST, format!("`{}` is not under [models]", call.to));
    }
    let last = call.last.clamp(1, 50);
    let label = match &call.turn {
        Some(id) => format!("Replay turn {} to {}", id.chars().take(8).collect::<String>(), call.to),
        None => format!("Replay {} {} turns to {}", last, call.task.as_deref().unwrap_or("recent"), call.to),
    };
    let id = {
        let mut jobs = ui.jobs.lock().unwrap();
        if jobs.iter().any(|j| j.status == "running") {
            return fail(StatusCode::CONFLICT, "a replay is already running");
        }
        let id = jobs.last().map_or(1, |j| j.id + 1);
        jobs.push(Job { id, label: label.clone(), status: "running".into(), detail: String::new() });
        // Keep the list short.
        let extra = jobs.len().saturating_sub(5);
        jobs.drain(..extra);
        id
    };
    let jobs = Arc::clone(&ui.jobs);
    tokio::spawn(async move {
        let selection = Selection { route: call.route, task: call.task, turn: call.turn, last };
        let outcome = match Store::open(&config.server.data_dir) {
            Ok(store) => replay::run(&config, &store, &selection, &call.to).await,
            Err(e) => Err(e),
        };
        let (status, detail) = match outcome {
            Ok(done) => {
                let held = done
                    .iter()
                    .filter(|o| o.judgments.last().and_then(Judgment::held_up) == Some(true))
                    .count();
                ("done", format!("{} turns replayed; {} did as well", done.len(), held))
            }
            Err(e) => ("failed", format!("{e:#}")),
        };
        if let Some(job) = jobs.lock().unwrap().iter_mut().find(|j| j.id == id) {
            job.status = status.into();
            job.detail = detail;
        }
    });
    Json(json!({ "ok": true, "job": id, "label": label })).into_response()
}

fn seconds_since(ts: &str, now: OffsetDateTime) -> Option<i64> {
    OffsetDateTime::parse(ts, &Rfc3339).ok().map(|t| (now - t).whole_seconds())
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn median_of(values: &[f64]) -> Option<f64> {
    let mut v = values.to_vec();
    report::median(&mut v)
}

/// A stored answer as text, shortened for the page.
fn answer_text(store: &Store, owner: &str, served: Option<&Served>) -> Option<String> {
    let hash = served?.response_ref.as_deref()?;
    let text = judge::render(&store.get_blob(owner, hash).ok()?);
    let text = text.trim();
    let short: String = text.chars().take(360).collect();
    Some(if short.len() < text.len() { format!("{short}…") } else { short })
}

/// Everything the page shows.
pub fn build(config: &Config, jobs: &[Job], config_error: Option<String>) -> Result<Value> {
    let store = Store::open(&config.server.data_dir)?;
    // Turns imported from old transcripts are there to be replayed. They did
    // not go through hotroute, so live figures leave them out.
    let all_turns: Vec<Turn> = store.read_turns()?;
    let (imported, turns): (Vec<Turn>, Vec<Turn>) =
        all_turns.iter().cloned().partition(|t| t.decision.engine == crate::import::ENGINE);
    let served: HashMap<String, Served> = served::by_id(&store)?;
    let signals: Vec<Signal> = store.read_all("signals")?;
    let runs: Vec<Run> = store.read_all("runs")?;
    let judgments: Vec<Judgment> = store.read_all("judgments")?;
    let sessions: HashMap<String, SessionRecord> = std::fs::read_to_string(store.root().join("sessions.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<SessionRecord>(line).ok())
        .map(|s| (s.session_id.clone(), s))
        .collect();
    let now = OffsetDateTime::now_utc();

    let task_of = |t: &Turn| t.features.as_ref().map_or("other".to_string(), |f| f.task_type.clone());
    let model_of = |t: &Turn| {
        served
            .get(&t.turn_id)
            .and_then(|s| s.model.clone())
            .unwrap_or_else(|| t.decision.selected_model.clone())
    };
    let harness_of = |t: &Turn| {
        t.session_id
            .as_ref()
            .and_then(|id| sessions.get(id))
            .map_or("unknown".to_string(), |s| s.harness.clone())
    };

    // ---- Turns, newest last
    let mut rows = Vec::new();
    let mut in_flight = Vec::new();
    for t in &turns {
        let s = served.get(&t.turn_id);
        let row = json!({
            "id": t.turn_id,
            "session": t.session_id,
            "ts": t.ts,
            "harness": harness_of(t),
            "route": t.decision.route,
            "task": task_of(t),
            "model": model_of(t),
            "reason": t.decision.reason,
            "pinned": t.decision.pinned,
            "held": t.decision.reason == "session_pin",
            "status": s.map_or("pending", |s| s.status.as_str()),
            "ms": s.and_then(|s| s.duration_ms),
            "cost": s.and_then(|s| s.cost_usd),
        });
        if s.is_none() {
            if let Some(age) = seconds_since(&t.ts, now).filter(|a| (0..IN_FLIGHT_SECS).contains(a)) {
                let mut waiting = row.clone();
                waiting["seconds"] = json!(age);
                in_flight.push(waiting);
            }
        }
        rows.push(row);
    }

    // ---- Totals
    let answered: Vec<&Served> = turns.iter().filter_map(|t| served.get(&t.turn_id)).collect();
    let durations: Vec<f64> = answered.iter().filter_map(|s| s.duration_ms).collect();
    let spend: f64 = answered.iter().filter_map(|s| s.cost_usd).sum();
    let unpriced_turns = answered.iter().filter(|s| s.cost_usd.is_none()).count();
    let input: u64 = answered.iter().filter_map(|s| s.input_tokens).sum();
    let cached: u64 = answered.iter().filter_map(|s| s.cache_read_tokens).sum();
    let tokens: Vec<f64> = answered
        .iter()
        .filter_map(|s| Some((s.input_tokens? + s.output_tokens?) as f64))
        .collect();

    // ---- Harnesses, kinds of work, models
    let mut harnesses: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut tasks: BTreeMap<String, usize> = BTreeMap::new();
    let mut cells: BTreeMap<(String, String), Vec<f64>> = BTreeMap::new();
    let mut cell_turns: BTreeMap<(String, String), usize> = BTreeMap::new();
    for t in &turns {
        let seen = harnesses.entry(harness_of(t)).or_default();
        seen.0 += 1;
        seen.1 = t.ts.clone();
        *tasks.entry(task_of(t)).or_default() += 1;
        let key = (task_of(t), model_of(t));
        *cell_turns.entry(key.clone()).or_default() += 1;
        if let Some(ms) = served.get(&t.turn_id).and_then(|s| s.duration_ms) {
            cells.entry(key).or_default().push(ms);
        }
    }
    let mut tool_calls: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let by_turn: HashMap<&str, &Turn> = all_turns.iter().map(|t| (t.turn_id.as_str(), t)).collect();
    for signal in &signals {
        let Some(t) = by_turn.get(signal.turn_id.as_str()) else { continue };
        let entry = tool_calls.entry(model_of(t)).or_default();
        match signal.kind.as_str() {
            "tool_error" => {
                entry.0 += signal.count;
                entry.1 += signal.count;
            }
            "tool_ok" => entry.1 += signal.count,
            _ => {}
        }
    }
    let models: Vec<Value> = config
        .models
        .iter()
        .map(|(name, m)| {
            let mine: Vec<&Served> =
                answered.iter().copied().filter(|s| s.model.as_deref() == Some(name.as_str())).collect();
            let ms: Vec<f64> = mine.iter().filter_map(|s| s.duration_ms).collect();
            let costs: Vec<f64> = mine.iter().filter_map(|s| s.cost_usd).collect();
            let (errors, calls) = tool_calls.get(name).copied().unwrap_or_default();
            json!({
                "name": name,
                "provider": m.provider,
                "provider_model": m.model.clone().unwrap_or_else(|| name.clone()),
                "api_key_env": m.api_key_env,
                // Only whether the key is set where hotroute runs; never its value.
                "key_present": m.api_key_env.as_ref().map(|e| crate::connect::has_key(e)),
                // Whether hotroute can call it by itself: a set key, or this machine's cloud account.
                "callable": m.callable(crate::connect::has_key),
                "aws_region": m.aws_region,
                "aws_role_arn": m.aws_role_arn,
                "vertex_project": m.vertex_project,
                "vertex_region": m.vertex_region,
                "azure_resource": m.azure_resource,
                "azure_resource_type": m.azure_resource_type,
                "azure_api_version": m.azure_api_version,
                "azure_project": m.azure_project,
                "base_url": m.base_url,
                "formats": m.formats,
                "input_price": m.input_price,
                "output_price": m.output_price,
                "cache_markers": m.cache_markers,
                "turns": mine.len(),
                "median_ms": median_of(&ms),
                "avg_cost": (!costs.is_empty()).then(|| costs.iter().sum::<f64>() / costs.len() as f64),
                "priced": mine.is_empty() || !costs.is_empty(),
                // `gateway` is the provider's list price; `config` is yours.
                "price_source": mine.iter().find_map(|s| s.cost_source.clone()),
                "tool_calls": calls,
                "tool_errors": errors,
            })
        })
        .collect();

    // ---- What replays showed
    let compared = report::compare(&all_turns, &served, &runs, &judgments);
    let pinned_to = |route: &str, task: &str| config.routes.get(route).and_then(|r| r.by_task.get(task)).cloned();
    let mut lessons = Vec::new();
    for ((route, task, original, candidate), row) in &compared {
        let row: &Compared = row;
        let judged = row.held + row.worse;
        let in_use = pinned_to(route, task).as_deref() == Some(candidate.as_str());
        let standing = if in_use { "in_use" } else { report::standing(row, original, candidate) };
        if standing == "same" {
            continue;
        }
        let (candidate_ms, original_ms) = (median_of(&row.candidate_ms), median_of(&row.original_ms));
        let projected = match (candidate_ms, original_ms) {
            (Some(c), Some(o)) if o > 0.0 => Some(round1((o - c) / o * 100.0)),
            _ => None,
        };
        let example = row.worse_runs.first().and_then(|(turn_id, run_id)| {
            let turn = by_turn.get(turn_id.as_str())?;
            let reason = judgments
                .iter()
                .rev()
                .find(|j| &j.run_id == run_id && j.held_up() == Some(false))
                .map(|j| j.reason.clone());
            Some(json!({
                "turn": turn_id,
                "original": answer_text(&store, &turn.owner, served.get(turn_id)),
                "candidate": answer_text(&store, &turn.owner, served.get(run_id)),
                "original_ms": served.get(turn_id).and_then(|s| s.duration_ms),
                "candidate_ms": served.get(run_id).and_then(|s| s.duration_ms),
                "reason": reason,
            }))
        });
        let live_turns = turns.iter().filter(|t| &t.decision.route == route && &task_of(t) == task).count();
        lessons.push(json!({
            "change": format!("{route}/{task}/{candidate}"),
            "route": route,
            "task": task,
            "original": original,
            "candidate": candidate,
            "standing": standing,
            "held": row.held,
            "worse": row.worse,
            "judged": judged,
            "unjudged": row.unjudged,
            "failed": row.failed,
            "confidence": report::confidence(row.held, judged),
            "cost_ratio": row.cost_ratio(),
            "candidate_cost": (row.priced > 0).then(|| row.candidate_cost / row.priced as f64),
            "candidate_ms": candidate_ms,
            "original_ms": original_ms,
            "projected_pct": projected,
            "live_turns": live_turns,
            "example": example,
        }));
    }

    // ---- Routes, as branches by kind of work
    let routes: Vec<Value> = config
        .routes
        .iter()
        .map(|(name, route)| {
            let mut branches: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
            for t in turns.iter().filter(|t| &t.decision.route == name) {
                *branches.entry(task_of(t)).or_default().entry(model_of(t)).or_default() += 1;
            }
            for task in route.by_task.keys() {
                branches.entry(task.clone()).or_default();
            }
            let total: usize = branches.values().flat_map(|m| m.values()).sum();
            let branches: Vec<Value> = branches
                .iter()
                .map(|(task, by_model)| {
                    let pin = route.by_task.get(task);
                    let usual = by_model.iter().max_by_key(|(_, n)| **n).map(|(m, _)| m.clone());
                    let model = pin.cloned().or(usual).or_else(|| route.model.clone());
                    json!({
                        "task": task,
                        "model": model,
                        "pinned": pin.is_some(),
                        "turns": by_model.values().sum::<usize>(),
                    })
                })
                .collect();
            json!({
                "name": name,
                "engine": route.engine,
                "algorithm": route.algorithm,
                "model": route.model,
                "efficient": route.efficient,
                "capable": route.capable,
                "pin": route.pin.as_str(),
                "turns": total,
                "branches": branches,
            })
        })
        .collect();

    // ---- Heat: live turns after a change, against the turns before it
    let mut pins = Vec::new();
    let mut weighted = 0.0;
    let mut weight = 0.0;
    for (route_name, route) in &config.routes {
        for (task, model) in &route.by_task {
            let matching = || turns.iter().filter(|t| &t.decision.route == route_name && &task_of(t) == task);
            let ms = |t: &Turn| served.get(&t.turn_id).and_then(|s| s.duration_ms);
            let before: Vec<f64> = matching().filter(|t| &model_of(t) != model).filter_map(|t| ms(t)).collect();
            let after: Vec<f64> = matching().filter(|t| &model_of(t) == model && t.decision.pinned).filter_map(|t| ms(t)).collect();
            let lesson = compared.iter().find(|((r, k, _, c), _)| r == route_name && k == task && c == model);
            let gap = match (median_of(&before), median_of(&after)) {
                (Some(b), Some(a)) if b > 0.0 && after.len() >= LIVE_TURNS_TO_CALL => Some((b - a) / b),
                _ => None,
            };
            if let Some(g) = gap {
                weighted += g * after.len() as f64;
                weight += after.len() as f64;
            }
            pins.push(json!({
                "route": route_name,
                "task": task,
                "model": model,
                "baseline_ms": median_of(&before),
                "now_ms": median_of(&after),
                "live_turns": after.len(),
                "needed": LIVE_TURNS_TO_CALL,
                "gap_pct": gap.map(|g| round1(g * 100.0)),
                "held": lesson.map(|(_, row)| row.held),
                "judged": lesson.map(|(_, row)| row.held + row.worse),
            }));
        }
    }
    let gap = (weight > 0.0).then(|| weighted / weight);
    let heat_state = match gap {
        Some(g) if g >= FIRE_AT => "fire",
        Some(g) if g <= ICE_AT => "ice",
        _ => "steady",
    };

    // Each recent turn against the usual time for its kind of work, smoothed.
    let mut usual: BTreeMap<(String, String), Vec<f64>> = BTreeMap::new();
    for t in &turns {
        let pinned_model = pinned_to(&t.decision.route, &task_of(t));
        if pinned_model.is_some_and(|m| m == model_of(t)) && t.decision.pinned {
            continue;
        }
        if let Some(ms) = served.get(&t.turn_id).and_then(|s| s.duration_ms) {
            usual.entry((t.decision.route.clone(), task_of(t))).or_default().push(ms);
        }
    }
    let gaps: Vec<f64> = turns
        .iter()
        .filter_map(|t| {
            let ms = served.get(&t.turn_id).and_then(|s| s.duration_ms)?;
            let base = median_of(usual.get(&(t.decision.route.clone(), task_of(t)))?)?;
            (base > 0.0).then(|| ((base - ms) / base * 100.0).clamp(-60.0, 60.0))
        })
        .collect();
    let window = 5;
    let trail: Vec<f64> = (0..gaps.len())
        .map(|i| {
            let from = i.saturating_sub(window - 1);
            round1(gaps[from..=i].iter().sum::<f64>() / (i - from + 1) as f64)
        })
        .collect();
    let trail = trail[trail.len().saturating_sub(40)..].to_vec();

    // ---- Sessions: cost, cache and switches for each piece of work
    let rollups = crate::sessions::rollups(&turns, &served, &signals, &sessions, config.cache.ttl_seconds);
    let session_totals = crate::sessions::totals(&rollups, &turns);
    let session_rows: Vec<Value> = rollups[rollups.len().saturating_sub(30)..]
        .iter()
        .map(|r| {
            let mut row = serde_json::to_value(r).unwrap_or_default();
            row["seconds_ago"] = json!(seconds_since(&r.last, now));
            row
        })
        .collect();

    let history = config.server.data_dir.join("history");
    let can_undo = std::fs::read_dir(history).is_ok_and(|mut d| d.next().is_some());

    let mut imported_tasks: BTreeMap<String, usize> = BTreeMap::new();
    for t in &imported {
        *imported_tasks.entry(task_of(t)).or_default() += 1;
    }
    let mut state = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "now": now.format(&Rfc3339).unwrap_or_default(),
        "config": {
            "route_table": config.version,
            "capture": config.server.capture.as_str(),
            "listen": config.server.listen,
            "gateway": config.gateway_url(),
            "judge": config.judge.model,
            "jev": config.jev.as_ref().map(|j| json!({
                "model": j.model, "judge": j.judge, "classify": j.classify,
                "key_env": j.api_key_env, "key_present": crate::connect::has_key(&j.api_key_env),
            })),
            "ask": config.ask.model,
            "ask_model": crate::ask::model(config),
            "cache_ttl_seconds": config.cache.ttl_seconds,
            "error": config_error,
        },
        "rules": {
            "evidence_bar": EVIDENCE_BAR,
            "min_judged": report::MIN_JUDGED,
            "fire_pct": FIRE_AT * 100.0,
            "ice_pct": ICE_AT * 100.0,
            "live_turns_to_call": LIVE_TURNS_TO_CALL,
            "task_types": features::TASK_TYPES,
        },
        "totals": {
            "turns": turns.len(),
            "sessions": sessions.len(),
            "first": turns.first().map(|t| t.ts.clone()),
            "last": turns.last().map(|t| t.ts.clone()),
            "median_ms": median_of(&durations),
            "median_tokens": median_of(&tokens),
            "spend": spend,
            "unpriced_turns": unpriced_turns,
            "list_priced_turns": answered.iter().filter(|s| s.cost_source.as_deref() == Some("gateway")).count(),
            "seconds_since_last": turns.last().and_then(|t| seconds_since(&t.ts, now)),
            "cache_share": (input > 0).then(|| cached as f64 / input as f64),
        },
        "harnesses": harnesses.iter().map(|(name, (turns, last))| json!({
            "name": name, "turns": turns, "last": last, "seconds_ago": seconds_since(last, now),
        })).collect::<Vec<_>>(),
        "tasks": tasks.iter().map(|(name, turns)| json!({ "name": name, "turns": turns })).collect::<Vec<_>>(),
        "imported": {
            "turns": imported.len(),
            "first": imported.iter().map(|t| t.ts.as_str()).min(),
            "last": imported.iter().map(|t| t.ts.as_str()).max(),
            "replayed": runs.iter().filter(|r| imported.iter().any(|t| t.turn_id == r.turn_id)).count(),
            "tasks": imported_tasks,
        },
        "models": models,
        "cells": cell_turns.iter().map(|((task, model), n)| json!({
            "task": task, "model": model, "turns": n,
            "median_ms": cells.get(&(task.clone(), model.clone())).and_then(|v| median_of(v)),
        })).collect::<Vec<_>>(),
        "routes": routes,
        "lessons": lessons,
        "heat": {
            "state": heat_state,
            "gap_pct": gap.map(|g| round1(g * 100.0)),
            "pins": pins,
            "trail": trail,
            "window": trail.len(),
        },
        "sessions": session_rows,
        "session_totals": session_totals,
        "recent": rows[rows.len().saturating_sub(200)..].to_vec(),
        "in_flight": in_flight,
        "can_undo": can_undo,
        "jobs": jobs.iter().map(|j| json!({ "id": j.id, "label": j.label, "status": j.status, "detail": j.detail })).collect::<Vec<_>>(),
    });
    state["advice"] = json!(crate::advice::advise(&state));
    Ok(state)
}
