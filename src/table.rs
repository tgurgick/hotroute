//! The route table in force, and reloading it when the config file changes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Result;

use crate::config::Config;
use crate::engine::{self, Engine};

/// One loaded, validated config with an engine built for each route.
pub struct Table {
    pub config: Config,
    pub engines: BTreeMap<String, Box<dyn Engine>>,
}

impl Table {
    pub fn build(config: Config) -> Result<Self> {
        let mut engines = BTreeMap::new();
        for (name, route) in &config.routes {
            engines.insert(name.clone(), engine::build(name, route, &config)?);
        }
        Ok(Self { config, engines })
    }
}

type OnChange = Box<dyn Fn(&Config) + Send + Sync>;

pub struct Tables {
    path: PathBuf,
    current: RwLock<Arc<Table>>,
    last_error: RwLock<Option<String>>,
    on_change: RwLock<Option<OnChange>>,
}

impl Tables {
    pub fn open(path: &Path) -> Result<Arc<Self>> {
        let table = Table::build(Config::load(path)?)?;
        Ok(Arc::new(Self {
            path: path.to_path_buf(),
            current: RwLock::new(Arc::new(table)),
            last_error: RwLock::new(None),
            on_change: RwLock::new(None),
        }))
    }

    /// The config file this table is read from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn current(&self) -> Arc<Table> {
        Arc::clone(&self.current.read().unwrap())
    }

    /// The reason the newest file on disk was rejected, if it was.
    pub fn last_error(&self) -> Option<String> {
        self.last_error.read().unwrap().clone()
    }

    /// Called with the new config after each successful reload.
    pub fn on_change(&self, f: impl Fn(&Config) + Send + Sync + 'static) {
        *self.on_change.write().unwrap() = Some(Box::new(f));
    }

    /// Reads the file again. A file that fails to load leaves the table in
    /// force unchanged. Returns true when a new table took effect.
    pub fn reload(&self) -> bool {
        match Config::load(&self.path).and_then(Table::build) {
            Ok(table) => {
                if table.config.version == self.current().config.version {
                    *self.last_error.write().unwrap() = None;
                    return false;
                }
                eprintln!("hotroute: route table {} now in force", table.config.version);
                if let Some(f) = self.on_change.read().unwrap().as_ref() {
                    f(&table.config);
                }
                *self.current.write().unwrap() = Arc::new(table);
                *self.last_error.write().unwrap() = None;
                true
            }
            Err(error) => {
                let message = format!("{error:#}");
                if self.last_error().as_deref() != Some(&message) {
                    eprintln!(
                        "hotroute: config rejected, keeping table {}: {message}",
                        self.current().config.version
                    );
                }
                *self.last_error.write().unwrap() = Some(message);
                false
            }
        }
    }

    /// Checks the file for changes on an interval until the process ends.
    pub fn watch(self: &Arc<Self>, every: Duration) {
        let tables = Arc::clone(self);
        tokio::spawn(async move {
            let stamp = |path: &Path| {
                std::fs::metadata(path).ok().map(|m| (m.modified().ok(), m.len()))
            };
            let mut seen = stamp(&tables.path);
            loop {
                tokio::time::sleep(every).await;
                let now = stamp(&tables.path);
                if now != seen {
                    seen = now;
                    tables.reload();
                }
            }
        });
    }
}
