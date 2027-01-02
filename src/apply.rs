//! `hotroute apply` and `hotroute undo`: change the route table in a way that
//! can be reversed. The running service picks the change up on its own.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use toml_edit::{Array, DocumentMut, Item, Table, value};

use crate::config::Config;

fn history_dir(config: &Config) -> PathBuf {
    config.server.data_dir.join("history")
}

/// Writes `new_text` over the config, after checking that it loads and after
/// keeping the old text so `undo` can restore it.
fn commit(config_path: &Path, text: &str, new_text: String) -> Result<(Config, Config)> {
    let before = Config::parse(text)?;
    // Refuse a change that would not load.
    let after = Config::parse(&new_text)?;
    let dir = history_dir(&before);
    std::fs::create_dir_all(&dir)?;
    // Snapshots are undone newest first by name, so two changes in the same
    // millisecond must still sort in the order they were made.
    let latest = std::fs::read_dir(&dir)?
        .flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.split('-').next()?.parse::<u128>().ok()))
        .max();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis();
    let stamp = latest.map_or(now, |l| now.max(l + 1));
    std::fs::write(dir.join(format!("{stamp:020}-{}.toml", before.version)), text)?;
    let tmp = config_path.with_extension("tmp");
    std::fs::write(&tmp, new_text)?;
    std::fs::rename(tmp, config_path)?;
    Ok((before, after))
}

/// One change to the config file, as the page sends it.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Edit {
    /// Adds a model or replaces its settings.
    SetModel {
        name: String,
        provider: String,
        model: Option<String>,
        api_key_env: Option<String>,
        base_url: Option<String>,
        #[serde(default)]
        formats: Vec<String>,
        input_price: Option<f64>,
        output_price: Option<f64>,
        /// Left as it is when absent.
        cache_markers: Option<bool>,
        /// Cloud account settings, each left as it is when absent and
        /// removed when empty.
        aws_region: Option<String>,
        aws_role_arn: Option<String>,
        vertex_project: Option<String>,
        vertex_region: Option<String>,
        azure_resource: Option<String>,
        azure_resource_type: Option<String>,
        azure_api_version: Option<String>,
        azure_project: Option<String>,
    },
    RemoveModel { name: String },
    /// Adds a route or replaces how it picks. Its per-task branches are kept.
    SetRoute {
        name: String,
        engine: String,
        model: Option<String>,
        #[serde(default)]
        efficient: Vec<String>,
        #[serde(default)]
        capable: Vec<String>,
        /// `warm`, `session` or `off`. Left as it is when absent.
        pin: Option<String>,
    },
    RemoveRoute { name: String },
    /// Fixes one kind of work on a route to a model, or clears that with no model.
    SetBranch { route: String, task: String, model: Option<String> },
    SetCapture { mode: String },
    SetJudge { model: Option<String> },
    /// Turns Typesafe's Jev on or off as the replay judge and as the namer of
    /// kinds of work. Each is left as it is when absent.
    SetJev { judge: Option<bool>, classify: Option<bool> },
    /// The model that answers questions typed in the search bar.
    SetAsk { model: Option<String> },
    /// How long a provider cache is taken to stay warm.
    SetCache { ttl_seconds: u64 },
}

fn named(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok {
        bail!("`{name}` is not a usable name: use letters, digits, `-`, `_` and `.`");
    }
    Ok(())
}

fn table<'a>(doc: &'a mut DocumentMut, section: &str) -> Result<&'a mut Table> {
    let item = doc.entry(section).or_insert(Item::Table(Table::new()));
    if let Some(t) = item.as_table_mut() {
        t.set_implicit(true);
    }
    item.as_table_mut().with_context(|| format!("[{section}] is not a table"))
}

fn put(t: &mut Table, key: &str, text: &Option<String>) {
    match text.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => t[key] = value(v),
        None => {
            t.remove(key);
        }
    }
}

fn put_number(t: &mut Table, key: &str, number: Option<f64>) {
    match number {
        Some(v) => t[key] = value(v),
        None => {
            t.remove(key);
        }
    }
}

fn put_list(t: &mut Table, key: &str, items: &[String]) {
    if items.is_empty() {
        t.remove(key);
    } else {
        t[key] = value(items.iter().map(String::as_str).collect::<Array>());
    }
}

/// Makes one change to the config file. `undo` reverses it.
pub fn edit(config_path: &Path, change: &Edit) -> Result<String> {
    let text = std::fs::read_to_string(config_path)
        .with_context(|| format!("cannot read {}", config_path.display()))?;
    let mut doc: DocumentMut = text.parse()?;
    let said = match change {
        Edit::SetModel {
            name, provider, model, api_key_env, base_url, formats, input_price, output_price, cache_markers,
            aws_region, aws_role_arn, vertex_project, vertex_region, azure_resource, azure_resource_type, azure_api_version, azure_project,
        } => {
            named(name)?;
            let models = table(&mut doc, "models")?;
            let entry = models.entry(name).or_insert(Item::Table(Table::new()));
            let t = entry.as_table_mut().context("model is not a table")?;
            t["provider"] = value(provider.trim());
            put(t, "model", model);
            put(t, "api_key_env", api_key_env);
            put(t, "base_url", base_url);
            put_list(t, "formats", formats);
            put_number(t, "input_price", *input_price);
            put_number(t, "output_price", *output_price);
            match cache_markers {
                Some(true) => t["cache_markers"] = value(true),
                Some(false) => {
                    t.remove("cache_markers");
                }
                None => {}
            }
            for (key, field) in [
                ("aws_region", aws_region), ("aws_role_arn", aws_role_arn), ("vertex_project", vertex_project), ("vertex_region", vertex_region),
                ("azure_resource", azure_resource), ("azure_resource_type", azure_resource_type), ("azure_api_version", azure_api_version), ("azure_project", azure_project),
            ] {
                if field.is_some() {
                    put(t, key, field);
                }
            }
            format!("Saved model `{name}`.")
        }
        Edit::RemoveModel { name } => {
            if table(&mut doc, "models")?.remove(name).is_none() {
                bail!("no model named `{name}`");
            }
            format!("Removed model `{name}`.")
        }
        Edit::SetRoute { name, engine, model, efficient, capable, pin } => {
            named(name)?;
            let routes = table(&mut doc, "routes")?;
            let entry = routes.entry(name).or_insert(Item::Table(Table::new()));
            let t = entry.as_table_mut().context("route is not a table")?;
            t["engine"] = value(engine.as_str());
            if engine == "alias" {
                put(t, "model", model);
                t.remove("efficient");
                t.remove("capable");
                t.remove("algorithm");
                t.remove("threshold");
            } else {
                t.remove("model");
                put_list(t, "efficient", efficient);
                put_list(t, "capable", capable);
            }
            match pin.as_deref() {
                // The default is left out of the file.
                Some("warm") => {
                    t.remove("pin");
                }
                Some(mode) => t["pin"] = value(mode),
                None => {}
            }
            format!("Saved route `{name}`.")
        }
        Edit::RemoveRoute { name } => {
            if table(&mut doc, "routes")?.remove(name).is_none() {
                bail!("no route named `{name}`");
            }
            format!("Removed route `{name}`.")
        }
        Edit::SetBranch { route, task, model } => {
            let routes = table(&mut doc, "routes")?;
            let t = routes.get_mut(route).and_then(Item::as_table_mut).with_context(|| format!("no route named `{route}`"))?;
            match model.as_deref().filter(|m| !m.is_empty()) {
                Some(m) => {
                    let by_task = t.entry("by_task").or_insert(Item::Table(Table::new()));
                    by_task[task.as_str()] = value(m);
                    format!("{task} work on `{route}` now goes to {m}.")
                }
                None => {
                    let emptied = t.get_mut("by_task").and_then(Item::as_table_like_mut).map(|b| {
                        b.remove(task);
                        b.is_empty()
                    });
                    if emptied == Some(true) {
                        t.remove("by_task");
                    }
                    format!("{task} work on `{route}` follows the route again.")
                }
            }
        }
        Edit::SetCapture { mode } => {
            table(&mut doc, "server")?["capture"] = value(mode.as_str());
            format!("Capture is now `{mode}`.")
        }
        Edit::SetCache { ttl_seconds } => {
            table(&mut doc, "cache")?["ttl_seconds"] = value(*ttl_seconds as i64);
            format!("A provider cache is now taken to stay warm for {ttl_seconds} s.")
        }
        Edit::SetJev { judge, classify } => {
            let jev = table(&mut doc, "jev")?;
            for (key, on) in [("judge", judge), ("classify", classify)] {
                if let Some(on) = on {
                    jev[key] = value(*on);
                }
            }
            "Saved what Jev is used for.".to_string()
        }
        Edit::SetAsk { model } => {
            let ask = table(&mut doc, "ask")?;
            put(ask, "model", model);
            match model.as_deref().filter(|m| !m.is_empty()) {
                Some(m) => format!("Questions are now answered by {m}."),
                None => "Questions go to the first model with a key.".to_string(),
            }
        }
        Edit::SetJudge { model } => {
            let judge = table(&mut doc, "judge")?;
            put(judge, "model", model);
            match model.as_deref().filter(|m| !m.is_empty()) {
                Some(m) => format!("Replays are now judged by {m}."),
                None => "Replays are no longer judged.".to_string(),
            }
        }
    };
    let new_text = doc.to_string();
    if new_text == text {
        // Nothing to write, and nothing for `undo` to reverse.
        return Ok(said);
    }
    let (before, after) = commit(config_path, &text, new_text)?;
    Ok(format!("{said} Route table {} -> {}.", before.version, after.version))
}

/// Fixes `model` for `task` work on `route`. `change` is `route/task/model`.
pub fn apply(config_path: &Path, change: &str) -> Result<String> {
    let parts: Vec<&str> = change.split('/').collect();
    let [route, task, model] = parts.as_slice() else {
        bail!("give the change as route/task/model, for example auto/docs/haiku");
    };
    let text = std::fs::read_to_string(config_path)
        .with_context(|| format!("cannot read {}", config_path.display()))?;
    if !Config::parse(&text)?.routes.contains_key(*route) {
        bail!("no route named `{route}`");
    }

    let mut doc: DocumentMut = text.parse()?;
    let route_table = doc["routes"][*route].as_table_mut().context("route is not a table")?;
    let by_task = route_table.entry("by_task").or_insert(Item::Table(Table::new()));
    by_task[*task] = value(*model);
    let (before, after) = commit(config_path, &text, doc.to_string())?;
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
