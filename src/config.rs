//! The config file: server settings, the models the gateway can reach, and the
//! route table. Also renders the gateway's own config from it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub server: Server,
    #[serde(default)]
    pub gateway: Gateway,
    #[serde(default)]
    pub models: BTreeMap<String, Model>,
    #[serde(default)]
    pub routes: BTreeMap<String, Route>,
    #[serde(default)]
    pub judge: Judge,
    /// Short hash of the file this was read from.
    #[serde(skip)]
    pub version: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Server {
    pub listen: String,
    pub data_dir: PathBuf,
    pub capture: CaptureMode,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:4710".into(),
            data_dir: ".hotroute".into(),
            capture: CaptureMode::Metadata,
        }
    }
}

/// A model that compares a replay answer with the original. Optional:
/// without one, replays are compared by structure only.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Judge {
    pub model: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CaptureMode {
    Metadata,
    Content,
}

impl CaptureMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Metadata => "metadata",
            Self::Content => "content",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Gateway {
    pub binary: String,
    pub port: u16,
    pub admin_port: u16,
}

impl Default for Gateway {
    fn default() -> Self {
        Self { binary: "agentgateway".into(), port: 4700, admin_port: 15900 }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    /// A gateway provider name: `anthropic`, `openAI`, `bedrock`, `vertex`,
    /// `azure`, `databricks`, ... or `custom`.
    pub provider: String,
    /// The model id sent to the provider. Defaults to the key.
    pub model: Option<String>,
    /// Environment variable the gateway reads the key from.
    pub api_key_env: Option<String>,
    pub base_url: Option<String>,
    /// For `custom` providers: which request formats the backend accepts
    /// (`completions`, `messages`, `responses`).
    #[serde(default)]
    pub formats: Vec<String>,
    /// USD per million tokens, used when the gateway cannot price the model.
    pub input_price: Option<f64>,
    pub output_price: Option<f64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub engine: String,
    /// `alias` engine: the one model to use.
    pub model: Option<String>,
    /// `libsy` engine: the algorithm name.
    pub algorithm: Option<String>,
    #[serde(default)]
    pub efficient: Vec<String>,
    #[serde(default)]
    pub capable: Vec<String>,
    /// Signal-confidence threshold for the `libsy` stage router.
    pub threshold: Option<f64>,
    /// A fixed model for a kind of work, used instead of the engine:
    /// `by_task = { docs = "haiku" }`. `hotroute apply` writes these.
    #[serde(default)]
    pub by_task: BTreeMap<String, String>,
}

impl Config {
    pub fn gateway_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.gateway.port)
    }

    pub fn gateway_admin_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.gateway.admin_port)
    }

    /// Cost from the config's prices, when the model has them.
    pub fn priced(&self, model: &str, input_tokens: u64, output_tokens: u64) -> Option<f64> {
        let m = self.models.get(model)?;
        let (i, o) = (m.input_price?, m.output_price?);
        Some((input_tokens as f64 * i + output_tokens as f64 * o) / 1_000_000.0)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("{} is not valid", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let mut config: Config = toml::from_str(text)?;
        config.version = hex::encode(&Sha256::digest(text.as_bytes())[..6]);
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        if self.routes.is_empty() {
            bail!("no routes defined");
        }
        let known = |name: &String, route: &str| -> Result<()> {
            if !self.models.contains_key(name) {
                bail!("route `{route}` names model `{name}`, which is not under [models]");
            }
            Ok(())
        };
        for (name, route) in &self.routes {
            if self.models.contains_key(name) {
                bail!("`{name}` is both a route and a model; names must differ");
            }
            match route.engine.as_str() {
                "alias" => {
                    let Some(model) = &route.model else {
                        bail!("route `{name}` (alias) needs `model`");
                    };
                    known(model, name)?;
                }
                "libsy" => {
                    let algorithm = route.algorithm.as_deref().unwrap_or("auto");
                    if algorithm != "auto" {
                        bail!("route `{name}`: algorithm `{algorithm}` is not supported yet (only `auto`)");
                    }
                    if route.efficient.is_empty() || route.capable.is_empty() {
                        bail!("route `{name}` (libsy) needs `efficient` and `capable` models");
                    }
                    for model in route.efficient.iter().chain(&route.capable) {
                        known(model, name)?;
                    }
                    if let Some(t) = route.threshold {
                        if !(0.0..=1.0).contains(&t) {
                            bail!("route `{name}`: threshold must be between 0 and 1");
                        }
                    }
                }
                other => bail!("route `{name}`: unknown engine `{other}` (use `alias` or `libsy`)"),
            }
            for (task, model) in &route.by_task {
                if !crate::features::TASK_TYPES.contains(&task.as_str()) {
                    bail!(
                        "route `{name}`: `{task}` is not a kind of work (use one of {})",
                        crate::features::TASK_TYPES.join(", ")
                    );
                }
                known(model, name)?;
            }
        }
        if let Some(model) = &self.judge.model {
            if !self.models.contains_key(model) {
                bail!("[judge] names model `{model}`, which is not under [models]");
            }
        }
        for (name, model) in &self.models {
            if model.provider == "custom" && model.base_url.is_none() {
                bail!("model `{name}`: a custom provider needs `base_url`");
            }
        }
        Ok(())
    }

    /// The gateway's config. JSON is valid YAML, so the gateway reads it as is.
    /// Keys are written as `$ENV_NAME`; the gateway substitutes them itself.
    pub fn gateway_config(&self) -> Value {
        let decision = format!("http://{}/v1/decision", self.server.listen);
        let models: Vec<Value> = self
            .models
            .iter()
            .map(|(name, m)| {
                let mut params = serde_json::Map::new();
                if let Some(env) = &m.api_key_env {
                    params.insert("apiKey".into(), json!(format!("${env}")));
                }
                if let Some(url) = &m.base_url {
                    params.insert("baseUrl".into(), json!(url));
                }
                let provider = if m.provider == "custom" {
                    if m.api_key_env.is_none() {
                        params.insert("apiKey".into(), json!("none"));
                    }
                    let formats: Vec<Value> =
                        m.formats.iter().map(|f| json!({ "type": f })).collect();
                    let mut custom = serde_json::Map::new();
                    custom.insert("formats".into(), json!(formats));
                    if let Some(id) = &m.model {
                        custom.insert("model".into(), json!(id));
                    }
                    json!({ "custom": custom })
                } else {
                    params.insert("model".into(), json!(m.model.as_deref().unwrap_or(name)));
                    json!(m.provider)
                };
                json!({ "name": name, "provider": provider, "params": params })
            })
            .collect();
        let virtual_models: Vec<Value> = self
            .routes
            .keys()
            .map(|name| {
                json!({
                    "name": name,
                    "routing": { "callout": {
                        "host": decision,
                        "headers": {
                            "x-hr-session": "request.agent.session",
                            "x-hr-client": "request.headers[\"user-agent\"]",
                        },
                        // Two protocol headers are passed along because a
                        // request cannot be replayed without them. No other
                        // header, and no credential, reaches hotroute.
                        "body": concat!(
                            "{\"path\": request.path, \"request\": llmRequest, \"protocol\": {",
                            "\"anthropic-beta\": \"anthropic-beta\" in request.headers ? request.headers[\"anthropic-beta\"] : \"\", ",
                            "\"anthropic-version\": \"anthropic-version\" in request.headers ? request.headers[\"anthropic-version\"] : \"\"}}"
                        ),
                        "transformation": { "model": "callout.body.selected.model" },
                        "failureMode": "failClosed",
                    }}
                })
            })
            .collect();
        let admin = self.gateway.admin_port;
        json!({
            "config": {
                "adminAddr": format!("127.0.0.1:{admin}"),
                "statsAddr": format!("127.0.0.1:{}", admin + 20),
                "readinessAddr": format!("127.0.0.1:{}", admin + 21),
                "database": { "url": self.server.data_dir.join("gateway.sqlite").to_string_lossy() },
            },
            // Tracing is what gives each turn an id shared with the gateway's
            // own record. Spans are sent to hotroute, which drops them for now.
            "frontendPolicies": {
                "tracing": {
                    "host": self.server.listen,
                    "protocol": "http",
                    "path": "/otlp/v1/traces",
                    "randomSampling": "true",
                },
                // The gateway's own request log is where usage, cost and timing
                // come from. It stores responses only when capture is `content`.
                "accessLog": { "database": {
                    "llm": if self.server.capture == CaptureMode::Content { "full" } else { "metadata" },
                }},
            },
            "llm": {
                "port": self.gateway.port,
                "models": models,
                "virtualModels": virtual_models,
            }
        })
    }
}
