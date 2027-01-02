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
    /// Typesafe's Jev, for judging replays and naming kinds of work.
    pub jev: Option<Jev>,
    #[serde(default)]
    pub ask: Ask,
    #[serde(default)]
    pub cache: Cache,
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

/// What hotroute assumes about provider prompt caches.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Cache {
    /// How long a provider keeps a prompt prefix after its last use. A
    /// session idle for longer is treated as cold: its next turn pays full
    /// price whichever model answers, so that is when a route may switch.
    pub ttl_seconds: u64,
}

impl Default for Cache {
    fn default() -> Self {
        Self { ttl_seconds: 300 }
    }
}

/// Whether a session keeps the model it is on for a route.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Pin {
    /// Decide every turn afresh.
    Off,
    /// Keep the model while the provider cache is warm; decide afresh after
    /// an idle gap longer than `[cache] ttl_seconds`.
    #[default]
    Warm,
    /// Keep the model for the whole session.
    Session,
}

impl Pin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Warm => "warm",
            Self::Session => "session",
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

/// Typesafe's Jev. Present means the gateway is set up to reach it; what it
/// is used for is chosen by `judge` and `classify`. Both send conversation
/// text to Typesafe.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Jev {
    /// Environment variable the gateway reads the Typesafe key from.
    pub api_key_env: String,
    pub model: String,
    /// `host:port` of the API.
    pub host: String,
    /// Off only for a stand-in on this machine.
    pub tls: bool,
    /// Judge replayed answers with Jev.
    pub judge: bool,
    /// Name each turn's kind of work with Jev, in place of the built-in rules.
    pub classify: bool,
}

impl Default for Jev {
    fn default() -> Self {
        Self { api_key_env: "TYPESAFE_API_KEY".into(), model: "jev-latest".into(), host: "api.typesafe.ai:443".into(), tls: true, judge: false, classify: false }
    }
}

/// The model that answers plain-language questions in the search bar.
/// Without one, the first model with its key set is used.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Ask {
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
    /// The address the gateway takes model requests on. This machine only,
    /// unless you change it: whoever can reach it can spend your keys.
    pub bind: std::net::IpAddr,
}

impl Default for Gateway {
    fn default() -> Self {
        Self { binary: "agentgateway".into(), port: 4700, admin_port: 15900, bind: std::net::Ipv4Addr::LOCALHOST.into() }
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
    /// Have the gateway add cache markers to requests for this model, for
    /// clients that do not mark their own. Leave off for harnesses such as
    /// Claude Code, which already do.
    #[serde(default)]
    pub cache_markers: bool,
    /// `bedrock`: the AWS region. Credentials are the ones the AWS tools
    /// use on this machine (environment, profile, SSO).
    pub aws_region: Option<String>,
    /// `bedrock`: a role to assume with those credentials.
    pub aws_role_arn: Option<String>,
    /// `vertex`: the Google Cloud project. Credentials are the application
    /// default ones (`gcloud auth application-default login`).
    pub vertex_project: Option<String>,
    /// `vertex`: a region; `global` when unset.
    pub vertex_region: Option<String>,
    /// `azure`: the resource name, as in `<name>.openai.azure.com`.
    pub azure_resource: Option<String>,
    /// `azure`: `openAI` (the default), `foundry` or `aiServices`.
    pub azure_resource_type: Option<String>,
    pub azure_api_version: Option<String>,
    /// `azure`, type `foundry`: the project, when it is not the resource name.
    pub azure_project: Option<String>,
}

/// Providers reached with the cloud account signed in on this machine.
pub const CLOUD_PROVIDERS: [&str; 3] = ["bedrock", "vertex", "azure"];

impl Model {
    /// Whether hotroute can call this model by itself, which a replay, a
    /// judge and a question need: it has a key that is set, or it uses this
    /// machine's cloud account. A model reached through a tool's sign-in
    /// cannot be called without that tool.
    pub fn callable(&self, has_key: impl Fn(&str) -> bool) -> bool {
        match &self.api_key_env {
            Some(env) => has_key(env),
            None => CLOUD_PROVIDERS.contains(&self.provider.as_str()),
        }
    }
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
    /// Whether a session stays on the model it started with: `warm`
    /// (default), `session` or `off`.
    #[serde(default)]
    pub pin: Pin,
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
        if self.cache.ttl_seconds == 0 {
            bail!("[cache] ttl_seconds must be above 0");
        }
        if let Some(model) = &self.ask.model {
            if !self.models.contains_key(model) {
                bail!("[ask] names model `{model}`, which is not under [models]");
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
            // The gateway refuses its whole config over one of these.
            let needs = |field: &Option<String>, key: &str| -> Result<()> {
                if field.as_deref().is_none_or(|v| v.trim().is_empty()) {
                    bail!("model `{name}`: provider `{}` needs `{key}`", model.provider);
                }
                Ok(())
            };
            match model.provider.as_str() {
                "bedrock" => needs(&model.aws_region, "aws_region")?,
                "vertex" => needs(&model.vertex_project, "vertex_project")?,
                "azure" => {
                    needs(&model.azure_resource, "azure_resource")?;
                    let kind = model.azure_resource_type.as_deref().unwrap_or("openAI");
                    if !["openAI", "foundry", "aiServices"].contains(&kind) {
                        bail!("model `{name}`: azure_resource_type is `openAI`, `foundry` or `aiServices`, not `{kind}`");
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The gateway's config. JSON is valid YAML, so the gateway reads it as is.
    /// Keys are written as `$ENV_NAME`; the gateway substitutes them itself.
    pub fn gateway_config(&self) -> Value {
        self.gateway_config_with(|_| true)
    }

    /// As `gateway_config`, leaving out any key for which `has_key` is false.
    pub fn gateway_config_with(&self, has_key: impl Fn(&str) -> bool) -> Value {
        let decision = format!("http://{}/v1/decision", self.server.listen);
        let models: Vec<Value> = self
            .models
            .iter()
            .map(|(name, m)| {
                let mut params = serde_json::Map::new();
                // A key that is not set is left out: the gateway refuses to
                // start on a missing variable, which would take every other
                // model down with it. Turns to this model fail until it is set.
                if let Some(env) = m.api_key_env.as_ref().filter(|e| has_key(e)) {
                    params.insert("apiKey".into(), json!(format!("${env}")));
                }
                if let Some(url) = &m.base_url {
                    params.insert("baseUrl".into(), json!(url));
                }
                let mut put = |key: &str, v: &Option<String>| {
                    if let Some(v) = v.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                        params.insert(key.into(), json!(v));
                    }
                };
                match m.provider.as_str() {
                    "bedrock" => put("awsRegion", &m.aws_region),
                    "vertex" => {
                        put("vertexProject", &m.vertex_project);
                        put("vertexRegion", &m.vertex_region);
                    }
                    "azure" => {
                        put("azureResourceName", &m.azure_resource);
                        put("azureResourceType", &Some(m.azure_resource_type.clone().unwrap_or_else(|| "openAI".into())));
                        put("azureApiVersion", &m.azure_api_version);
                        put("azureProjectName", &m.azure_project);
                    }
                    _ => {}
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
                let mut entry = json!({ "name": name, "provider": provider, "params": params });
                if let Some(role) = m.aws_role_arn.as_deref().filter(|_| m.provider == "bedrock") {
                    entry["auth"] = json!({ "aws": { "assumeRole": { "roleArn": role } } });
                }
                if m.cache_markers {
                    entry["promptCaching"] =
                        json!({ "cacheSystem": true, "cacheMessages": true, "cacheTools": true });
                }
                entry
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
        // Jev is not a chat model, so it gets a plain route: the gateway
        // forwards the call and adds the key. Left out while the key is unset.
        let mut routes: Vec<Value> = Vec::new();
        if let Some(jev) = self.jev.as_ref().filter(|j| has_key(&j.api_key_env)) {
            let host = jev.host.split(':').next().unwrap_or(&jev.host);
            let mut backend = json!({ "backendAuth": { "key": format!("${}", jev.api_key_env) } });
            if jev.tls {
                backend["backendTLS"] = json!({});
            }
            routes.push(json!({
                "name": "jev",
                "matches": [{ "path": { "pathPrefix": crate::jev::GATEWAY_PATH } }],
                "policies": { "urlRewrite": { "path": { "prefix": "/v1" }, "authority": { "full": host } } },
                "backends": [{ "host": jev.host, "policies": backend }],
            }));
        }
        json!({
            "routes": routes,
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
            // The model listener, on this machine only unless `bind` says otherwise.
            "gateways": { "default": { "port": self.gateway.port, "bindAddress": self.gateway.bind.to_string() } },
            "llm": {
                "models": models,
                "virtualModels": virtual_models,
            }
        })
    }
}
