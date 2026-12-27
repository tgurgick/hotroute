//! NVIDIA Switchyard's routing library as an engine.
//!
//! This is the only file that names a Switchyard type. The library is pre-1.0
//! and pinned to one exact version in Cargo.toml.
//!
//! State: the library keeps session state in its own process memory when a
//! request carries a session id. hotroute never gives it one. Instead the
//! state returned by each run is handed back to hotroute, which stores it per
//! session and passes it in on the next turn. That keeps decisions the same
//! across restarts and replicas.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use futures::StreamExt;
use serde_json::{Value, json};
use switchyard_libsy::{
    Algorithm, PickerMode, RuntimeModels, StageRouter, StageRouterConfig, State, Step,
};
use switchyard_protocol::{Category, Metadata, Request, WireFormat};
use switchyard_translation::{FormatRegistry, TranslationEngine, TranslationPolicy};

use super::{DecideFuture, Decision, Engine, TurnInput};
use crate::config::Route;

pub struct Libsy {
    algorithm: Arc<dyn Algorithm>,
    algorithm_name: String,
    models: Arc<RuntimeModels>,
    translation: TranslationEngine,
    policy: TranslationPolicy,
}

impl Libsy {
    pub fn new(route: &Route) -> Result<Self> {
        let name = route.algorithm.as_deref().unwrap_or("auto");
        if name != "auto" {
            bail!("algorithm `{name}` is not supported yet (only `auto`)");
        }
        // `auto` is Switchyard's stage router preset: start on the efficient
        // tier, move up when tool history shows trouble.
        let config = StageRouterConfig::new(PickerMode::EfficientFirst, route.threshold.unwrap_or(0.5));
        let algorithm: Arc<dyn Algorithm> =
            Arc::new(StageRouter::new(config).map_err(|e| anyhow!("stage router: {e}"))?);
        let ids = |names: &[String]| names.iter().map(|n| n.as_str().into()).collect::<Vec<_>>();
        let mut any = ids(&route.efficient);
        for id in ids(&route.capable) {
            if !any.contains(&id) {
                any.push(id);
            }
        }
        let models = Arc::new(RuntimeModels::new(HashMap::from([
            (Category::Efficient, ids(&route.efficient)),
            (Category::Capable, ids(&route.capable)),
            (Category::Any, any),
        ])));
        Ok(Self {
            algorithm,
            algorithm_name: name.to_string(),
            models,
            translation: TranslationEngine::new(FormatRegistry::with_builtins()),
            policy: TranslationPolicy::default(),
        })
    }
}

fn wire_format(name: &str) -> Result<WireFormat> {
    Ok(match name {
        "anthropic_messages" => WireFormat::AnthropicMessages,
        "openai_chat" => WireFormat::OpenAiChat,
        "openai_responses" => WireFormat::OpenAiResponses,
        other => bail!("unsupported request format `{other}`"),
    })
}

impl Engine for Libsy {
    fn name(&self) -> &'static str {
        "libsy"
    }

    fn decide<'a>(&'a self, input: TurnInput<'a>) -> DecideFuture<'a> {
        Box::pin(async move {
            let decoded = self
                .translation
                .decode_request(wire_format(input.wire_format)?, input.request, &self.policy)
                .map_err(|e| anyhow!("cannot read request: {e}"))?;
            let mut llm_request = decoded.request;
            // The model field holds the route name; clear it so the router picks.
            llm_request.model = None;
            let request = Request {
                llm_request,
                raw_request: None,
                // No session id: see the note on state at the top of this file.
                metadata: Some(Metadata::default()),
            };
            let state: State = match input.state {
                Some(value) => serde_json::from_value(value).unwrap_or_default(),
                None => State::default(),
            };

            let mut steps = Arc::clone(&self.algorithm).run_stream(request, Arc::clone(&self.models), state);
            while let Some(step) = steps.next().await {
                match step.map_err(|e| anyhow!("routing failed: {e}"))? {
                    Step::CallModel(_) | Step::CallDecision(_) => {
                        bail!("this algorithm asked for a model call, which hotroute does not serve yet")
                    }
                    Step::Done(outcome) => {
                        let mut ids = outcome.selected_model_ids.iter().map(|m| m.to_string());
                        let model = ids.next().context("router selected no model")?;
                        let evidence = outcome
                            .metadata
                            .as_ref()
                            .and_then(|m| m.evidence.clone())
                            .unwrap_or_else(|| json!({}));
                        return Ok(Decision {
                            model,
                            fallbacks: ids.collect(),
                            reason: reason_from(&evidence),
                            algorithm: Some(self.algorithm_name.clone()),
                            evidence,
                            state: Some(serde_json::to_value(&outcome.state)?),
                        });
                    }
                }
            }
            bail!("router ended without a decision")
        })
    }
}

/// A short reason code from the router's evidence, which is otherwise kept as is.
fn reason_from(evidence: &Value) -> String {
    for key in ["override_reason", "reason", "decision_source", "source"] {
        if let Some(text) = evidence.get(key).and_then(Value::as_str) {
            if !text.is_empty() {
                return text.to_string();
            }
        }
    }
    "routed".into()
}
