//! The decision endpoint the gateway calls once per turn.

use std::sync::Arc;
use std::time::Instant;

use axum::extract::State as AxumState;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::capture::{self, DecisionRecord, Recorder, SessionRecord, Signal};
use crate::engine::{Decision, TurnInput};
use crate::features;
use crate::served::Collector;
use crate::state::{SessionState, StateStore};
use crate::table::Tables;

#[derive(Clone)]
pub struct App {
    pub tables: Arc<Tables>,
    pub states: Arc<dyn StateStore>,
    pub recorder: Recorder,
    pub collector: Collector,
}

#[derive(Deserialize)]
struct DecisionCall {
    /// The path the harness called on the gateway, for example `/v1/messages`.
    path: String,
    /// The request body the harness sent.
    request: Value,
    /// Protocol headers a replay needs, such as `anthropic-beta`.
    #[serde(default)]
    protocol: std::collections::BTreeMap<String, String>,
}

pub fn router(app: App) -> Router {
    let ui = crate::ui::router(Arc::clone(&app.tables));
    Router::new()
        .route("/v1/decision", post(decision))
        .route("/healthz", get(health))
        // The gateway exports trace spans here. They are accepted and dropped
        // for now; a later slice reads usage and timing from them.
        .route("/otlp/v1/traces", post(|| async { StatusCode::OK }))
        .with_state(app)
        // Requests with long histories are large.
        .layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024))
        .merge(ui)
}

async fn health(AxumState(app): AxumState<App>) -> Json<Value> {
    let table = app.tables.current();
    Json(json!({
        "ok": true,
        "route_table_version": table.config.version,
        "routes": table.config.routes.keys().collect::<Vec<_>>(),
        "config_error": app.tables.last_error(),
    }))
}

pub fn wire_format_for(path: &str) -> &'static str {
    if path.ends_with("/messages") {
        "anthropic_messages"
    } else if path.ends_with("/responses") {
        "openai_responses"
    } else {
        "openai_chat"
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty())
}

/// The trace id from a W3C `traceparent` header.
fn trace_id(headers: &HeaderMap) -> Option<String> {
    let mut parts = header(headers, "traceparent")?.split('-');
    let (_version, id) = (parts.next()?, parts.next()?);
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_string())
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": { "message": message.into() } }))).into_response()
}

async fn decision(
    AxumState(app): AxumState<App>,
    headers: HeaderMap,
    Json(call): Json<DecisionCall>,
) -> Response {
    let started = Instant::now();
    let table = app.tables.current();

    let Some(route_name) = call.request.get("model").and_then(Value::as_str).map(str::to_owned) else {
        return error(StatusCode::BAD_REQUEST, "request has no `model`");
    };
    let Some(engine) = table.engines.get(&route_name) else {
        return error(StatusCode::NOT_FOUND, format!("no route named `{route_name}`"));
    };
    let wire_format = wire_format_for(&call.path);
    let session_id = header(&headers, "x-hr-session").map(str::to_owned);

    // Routing state is hotroute's, keyed by session.
    let mut session = None;
    let mut first_turn = false;
    if let Some(id) = &session_id {
        match app.states.get(id) {
            Ok(Some(state)) => session = Some(state),
            Ok(None) => {
                first_turn = true;
                session = Some(SessionState {
                    session_id: id.clone(),
                    started_at: capture::now_rfc3339(),
                    ..Default::default()
                });
            }
            Err(e) => eprintln!("hotroute: could not read session state: {e:#}"),
        }
    }
    let engine_state = session
        .as_ref()
        .filter(|s| s.route.as_deref() == Some(route_name.as_str()))
        .and_then(|s| s.engine_state.clone());

    // Learned from the request while it is in memory; none of it is content.
    let mut feats = features::extract(wire_format, &call.request);
    // With `[jev] classify` on, Jev names the kind of work; the rules stand when it cannot.
    if let Some(kind) = crate::jev::classify(&table.config, &features::last_user_text(wire_format, &call.request)).await {
        feats.task_type = kind;
        feats.classified_by = "jev".into();
    }
    let route = &table.config.routes[&route_name];

    // A model fixed for this kind of work wins over the engine.
    let pinned = route.by_task.get(&feats.task_type).cloned();
    let decided = match &pinned {
        Some(model) => Ok(Decision {
            model: model.clone(),
            fallbacks: Vec::new(),
            reason: "task_rule".into(),
            algorithm: None,
            evidence: json!({ "task_type": feats.task_type, "rule": format!("by_task.{}", feats.task_type) }),
            // Leave the engine's state as it was.
            state: engine_state.clone(),
        }),
        None => {
            engine
                .decide(TurnInput { wire_format, request: &call.request, state: engine_state })
                .await
        }
    };
    let mut decided = match decided {
        Ok(d) => d,
        Err(e) => return error(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}")),
    };
    let ts = capture::now_rfc3339();

    // A session stays on the model it is on for this route while that keeps
    // the provider cache warm. See `pin.rs`.
    let mut pin_note = None;
    if let Some(state) = &session {
        let on = state
            .pins
            .get(&route_name)
            .filter(|held| table.config.models.contains_key(&held.model));
        let current = on.map(|held| (held.model.as_str(), capture::seconds_between(&held.last_ts, &ts)));
        let moves_up = pinned.is_none()
            && route.capable.contains(&decided.model)
            && on.is_some_and(|held| !route.capable.contains(&held.model));
        let settled =
            crate::pin::settle(route.pin, table.config.cache.ttl_seconds, current, &decided.model, moves_up);
        if settled.held {
            decided.model = settled.model;
            decided.fallbacks = Vec::new();
            decided.reason = "session_pin".into();
        }
        pin_note = Some(settled.note);
    }
    let held = decided.reason == "session_pin";
    let decision_ms = started.elapsed().as_secs_f64() * 1000.0;

    let turn_id = uuid::Uuid::now_v7().simple().to_string();

    // What this request says about the session's previous turn.
    let mut signals = Vec::new();
    if let Some(previous) = session.as_ref().and_then(|s| s.last_turn_id.clone()) {
        let mut signal = |kind: &str, count: usize| {
            if count > 0 {
                signals.push(Signal {
                    schema: capture::SCHEMA,
                    ts: ts.clone(),
                    session_id: session_id.clone(),
                    turn_id: previous.clone(),
                    kind: kind.into(),
                    count: count as u64,
                    source: "request".into(),
                });
            }
        };
        signal("tool_error", feats.tool_errors);
        signal("tool_ok", feats.tool_results - feats.tool_errors);
        signal("user_turn", usize::from(feats.last_input == "user"));
        let changed = session.as_ref().and_then(|s| s.route.as_deref()) != Some(route_name.as_str());
        signal("route_changed", usize::from(changed));
    }

    let mut seq = 0;
    if let Some(state) = &mut session {
        state.seq += 1;
        seq = state.seq;
        state.last_turn_id = Some(turn_id.clone());
        state.route = Some(route_name.clone());
        state.engine_state = decided.state.clone();
        let since_seq = match state.pins.get(&route_name) {
            Some(on) if on.model == decided.model => on.since_seq,
            _ => seq,
        };
        state.pins.insert(
            route_name.clone(),
            crate::state::Held { model: decided.model.clone(), since_seq, last_ts: ts.clone() },
        );
        if let Err(e) = app.states.put(state) {
            eprintln!("hotroute: could not save session state: {e:#}");
        }
    }

    let mut turn = capture::new_turn(
        turn_id.clone(),
        wire_format,
        &call.path,
        DecisionRecord {
            route: route_name.clone(),
            route_table_version: table.config.version.clone(),
            engine: if pinned.is_some() && !held { "rule".into() } else { engine.name().into() },
            algorithm: decided.algorithm.clone(),
            selected_model: decided.model.clone(),
            fallbacks: decided.fallbacks.clone(),
            reason: decided.reason.clone(),
            evidence: decided.evidence.clone(),
            pinned: pinned.is_some() && !held,
            pin: pin_note,
            decision_ms: (decision_ms * 1000.0).round() / 1000.0,
            decision_calls: Vec::new(),
        },
    );
    turn.session_id = session_id.clone();
    turn.seq = seq;
    turn.ts = ts;
    turn.trace_id = trace_id(&headers);
    turn.features = Some(feats.clone());
    turn.protocol = call.protocol.into_iter().filter(|(_, v)| !v.is_empty()).collect();
    if let Some(trace) = &turn.trace_id {
        app.collector.follow(&turn.turn_id, &turn.owner, &decided.model, trace);
    }

    let mode = table.config.server.capture;
    let session_record = match (&session_id, first_turn) {
        (Some(id), true) => {
            let (harness, harness_version) =
                capture::harness_from_user_agent(header(&headers, "x-hr-client"));
            Some(SessionRecord {
                session_id: id.clone(),
                harness,
                harness_version,
                user: None,
                started_at: turn.ts.clone(),
                capture: mode.as_str().into(),
            })
        }
        _ => None,
    };
    // Recording happens after the reply; the turn does not wait on the disk.
    app.recorder.record(turn, call.request, mode, session_record, signals);

    Json(json!({
        "selected": { "model": decided.model },
        "fallbacks": decided.fallbacks,
        "turn_id": turn_id,
        "route": route_name,
        "reason": decided.reason,
        "task_type": feats.task_type,
    }))
    .into_response()
}
