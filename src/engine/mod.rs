//! The engine interface. An engine picks a model for one turn. Everything
//! hotroute knows about any particular router lives behind this trait.

use std::future::Future;
use std::pin::Pin;

use anyhow::Result;
use serde_json::Value;

use crate::config::{Config, Route};

pub mod alias;
pub mod libsy;

/// What an engine is given for one turn.
pub struct TurnInput<'a> {
    /// `anthropic_messages`, `openai_chat` or `openai_responses`.
    pub wire_format: &'a str,
    /// The request body as the harness sent it.
    pub request: &'a Value,
    /// State this engine returned on the session's previous turn, if any.
    pub state: Option<Value>,
}

#[derive(Clone, Debug)]
pub struct Decision {
    pub model: String,
    pub fallbacks: Vec<String>,
    /// Short code, for example `alias`, `default_tier`, `repeated_failure`.
    pub reason: String,
    pub algorithm: Option<String>,
    /// Engine output, kept verbatim.
    pub evidence: Value,
    /// State to hand back on the session's next turn.
    pub state: Option<Value>,
}

pub type DecideFuture<'a> = Pin<Box<dyn Future<Output = Result<Decision>> + Send + 'a>>;

pub trait Engine: Send + Sync {
    fn name(&self) -> &'static str;
    fn decide<'a>(&'a self, input: TurnInput<'a>) -> DecideFuture<'a>;
}

pub fn build(route_name: &str, route: &Route, _config: &Config) -> Result<Box<dyn Engine>> {
    match route.engine.as_str() {
        "alias" => Ok(Box::new(alias::Alias::new(route)?)),
        "libsy" => Ok(Box::new(libsy::Libsy::new(route)?)),
        other => anyhow::bail!("route `{route_name}`: unknown engine `{other}`"),
    }
}
