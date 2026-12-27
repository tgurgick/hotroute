//! `hotroute apply` and `hotroute undo`: change the route table in a way that
//! can be reversed. The running service picks the change up on its own.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use toml_edit::{DocumentMut, Item, Table, value};

use crate::config::Config;

fn history_dir(config: &Config) -> PathBuf {
    config.server.data_dir.join("history")
}

/// Fixes `model` for `task` work on `route`. `change` is `route/task/model`.
pub fn apply(config_path: &Path, change: &str) -> Result<String> {
    let parts: Vec<&str> = change.split('/').collect();
    let [route, task, model] = parts.as_slice() else {
        bail!("give the change as route/task/model, for example auto/docs/haiku");
    };
    let text = std::fs::read_to_string(config_path)
        .with_context(|| format!("cannot read {}", config_path.display()))?;
    let before = Config::parse(&text)?;
    if !before.routes.contains_key(*route) {
        bail!("no route named `{route}`");
    }

    let mut doc: DocumentMut = text.parse()?;
    let route_table = doc["routes"][*route].as_table_mut().context("route is not a table")?;
    let by_task = route_table.entry("by_task").or_insert(Item::Table(Table::new()));
    by_task[*task] = value(*model);
    let new_text = doc.to_string();
    // Refuse a change that would not load.
    let after = Config::parse(&new_text)?;

    let dir = history_dir(&before);
    std::fs::create_dir_all(&dir)?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis();
    std::fs::write(dir.join(format!("{stamp:020}-{}.toml", before.version)), &text)?;

    let tmp = config_path.with_extension("tmp");
    std::fs::write(&tmp, new_text)?;
    std::fs::rename(tmp, config_path)?;
    Ok(format!(
        "{task} work on route `{route}` now goes to {model} (route table {} -> {}).\nUndo with: hotroute undo",
        before.version, after.version
    ))
}

/// Restores the file as it was before the latest `apply`.
pub fn undo(config_path: &Path) -> Result<String> {
    let current = Config::load(config_path)?;
    let dir = history_dir(&current);
    let mut saved: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(entries) => entries.flatten().map(|e| e.path()).collect(),
        Err(_) => Vec::new(),
    };
    saved.sort();
    let Some(latest) = saved.pop() else {
        bail!("nothing to undo");
    };
    let text = std::fs::read_to_string(&latest)?;
    let restored = Config::parse(&text)?;
    let tmp = config_path.with_extension("tmp");
    std::fs::write(&tmp, &text)?;
    std::fs::rename(tmp, config_path)?;
    std::fs::remove_file(&latest)?;
    Ok(format!("Restored route table {} (was {}).", restored.version, current.version))
}
