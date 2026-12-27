//! A fixed name for one model.

use anyhow::{Context, Result};
use serde_json::json;

use super::{DecideFuture, Decision, Engine, TurnInput};
use crate::config::Route;

pub struct Alias {
    model: String,
}

impl Alias {
    pub fn new(route: &Route) -> Result<Self> {
        Ok(Self { model: route.model.clone().context("alias route needs `model`")? })
    }
}

impl Engine for Alias {
    fn name(&self) -> &'static str {
        "alias"
    }

    fn decide<'a>(&'a self, _input: TurnInput<'a>) -> DecideFuture<'a> {
        Box::pin(async move {
            Ok(Decision {
                model: self.model.clone(),
                fallbacks: Vec::new(),
                reason: "alias".into(),
                algorithm: None,
                evidence: json!({}),
                state: None,
            })
        })
    }
}
