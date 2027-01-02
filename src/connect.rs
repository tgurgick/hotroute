//! `hotroute run <tool>`: start a coding tool with its model traffic sent
//! through hotroute. Nothing about the tool's own setup is changed; the
//! settings apply to that one run.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::config::Config;

pub const TOOLS: [&str; 3] = ["claude", "codex", "agy"];

/// What to run and with which settings.
pub struct Launch {
    pub program: String,
    pub env: Vec<(String, String)>,
    pub args: Vec<String>,
}

/// The route a tool asks for when none is named: one named after the tool if
/// there is one, else `code`, else the first route.
pub fn default_route(config: &Config, tool: &str) -> Option<String> {
    for name in [tool, "code"] {
        if config.routes.contains_key(name) {
            return Some(name.into());
        }
    }
    config.routes.keys().next().cloned()
}

pub fn launch(config: &Config, tool: &str, route: Option<&str>) -> Result<Launch> {
    let route = match route {
        Some(r) => r.to_string(),
        None => default_route(config, tool).ok_or_else(|| anyhow::anyhow!("no routes defined"))?,
    };
    if !config.routes.contains_key(&route) {
        bail!("no route named `{route}`");
    }
    let gateway = config.gateway_url();
    let env = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    Ok(match tool {
        // Claude Code keeps its own sign-in; only the address and model names change.
        "claude" => {
            let small = if config.routes.contains_key("quick") { "quick" } else { route.as_str() };
            Launch {
                program: "claude".into(),
                env: env(&[
                    ("ANTHROPIC_BASE_URL", &gateway),
                    ("ANTHROPIC_MODEL", &route),
                    ("ANTHROPIC_DEFAULT_SONNET_MODEL", &route),
                    ("ANTHROPIC_DEFAULT_OPUS_MODEL", &route),
                    ("ANTHROPIC_DEFAULT_HAIKU_MODEL", small),
                    ("ANTHROPIC_SMALL_FAST_MODEL", small),
                ]),
                args: Vec::new(),
            }
        }
        "codex" => {
            let set = |key: &str, value: &str| ["-c".to_string(), format!("model_providers.hotroute.{key}={value}")];
            let mut args = vec!["-c".to_string(), "model_provider=\"hotroute\"".to_string()];
            args.extend(set("name", "\"hotroute\""));
            args.extend(set("base_url", &format!("\"{gateway}/v1\"")));
            args.extend(set("wire_api", "\"responses\""));
            args.extend(set("requires_openai_auth", "true"));
            args.extend(["-m".to_string(), route]);
            Launch { program: "codex".into(), env: Vec::new(), args }
        }
        // Antigravity's command line. The key here only satisfies its gateway
        // mode; the provider's real key is the one hotroute holds.
        // It takes the first listed model as its default and refuses a
        // `--model` it does not know, so the route goes first in the list.
        "agy" => {
            let mut models = vec![route.clone()];
            models.extend(config.routes.keys().filter(|r| **r != route).cloned());
            Launch {
                program: "agy".into(),
                env: env(&[
                    ("AGY_LLM_GATEWAY_URL", &gateway),
                    ("AGY_LLM_GATEWAY_API_KEY", "hotroute"),
                    ("AGY_LLM_GATEWAY_WIRE_PROTOCOL", "openai"),
                    ("AGY_LLM_GATEWAY_MODELS", &models.join(",")),
                ]),
                args: Vec::new(),
            }
        }
        other => bail!("`{other}` is not a tool hotroute can start (use one of {})", TOOLS.join(", ")),
    })
}

static ENV_FILE: OnceLock<BTreeMap<String, String>> = OnceLock::new();

/// Reads `.env` beside the config file once: `NAME=value` lines holding
/// provider keys. They are handed to the gateway and never written anywhere.
pub fn load_env_file(config_path: &Path) -> &'static BTreeMap<String, String> {
    ENV_FILE.get_or_init(|| {
        let path = config_path.parent().unwrap_or(Path::new(".")).join(".env");
        let mut vars = BTreeMap::new();
        for line in std::fs::read_to_string(path).unwrap_or_default().lines() {
            let line = line.trim().trim_start_matches("export ").trim();
            if line.starts_with('#') {
                continue;
            }
            if let Some((name, value)) = line.split_once('=') {
                let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
                if !name.trim().is_empty() && !value.is_empty() {
                    vars.insert(name.trim().to_string(), value.to_string());
                }
            }
        }
        vars
    })
}

/// Whether a key is set where hotroute runs, in its environment or its `.env`.
pub fn has_key(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
        || ENV_FILE.get().is_some_and(|vars| vars.contains_key(name))
}

// ---------- one-time setup: write the gateway into a tool's own settings ----------

/// The settings file hotroute edits for a tool, under `home`.
pub fn settings_file(tool: &str, home: &Path) -> Result<PathBuf> {
    Ok(match tool {
        "claude" => home.join(".claude/settings.json"),
        "codex" => home.join(".codex/config.toml"),
        "agy" => home.join(".gemini/config/config.json"),
        other => bail!("`{other}` is not a tool hotroute can connect (use one of {})", TOOLS.join(", ")),
    })
}

/// Where the values a tool had before `connect` are kept, so `disconnect`
/// puts back exactly those.
fn saved_file(config: &Config, tool: &str) -> PathBuf {
    config.server.data_dir.join("connected").join(format!("{tool}.json"))
}

/// Whether the tool's settings under `home` are the ones hotroute connected.
pub fn is_connected(config: &Config, tool: &str, home: &Path) -> bool {
    let Ok(file) = settings_file(tool, home) else { return false };
    std::fs::read_to_string(saved_file(config, tool))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .is_some_and(|record| record["file"].as_str().map(Path::new) == Some(file.as_path()))
}

fn write_atomically(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("hotroute-tmp");
    std::fs::write(&tmp, text)?;
    // Settings files often hold tokens: keep them private to the user.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path).map(|m| m.permissions().mode()).unwrap_or(0o600);
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    }
    std::fs::rename(tmp, path)?;
    Ok(())
}

fn read_json(path: &Path) -> Result<Map<String, Value>> {
    match std::fs::read_to_string(path) {
        Ok(text) if !text.trim().is_empty() => serde_json::from_str(&text)
            .with_context(|| format!("{} is not JSON hotroute can edit; it was left alone", path.display())),
        _ => Ok(Map::new()),
    }
}

fn write_json(path: &Path, doc: &Map<String, Value>) -> Result<()> {
    write_atomically(path, &(serde_json::to_string_pretty(doc)? + "\n"))
}

/// Sets `wanted` keys on a JSON object and returns what was there before
/// (null for a key that was absent).
fn swap(target: &mut Map<String, Value>, wanted: Map<String, Value>) -> Map<String, Value> {
    let mut before = Map::new();
    for (key, value) in wanted {
        before.insert(key.clone(), target.insert(key, value).unwrap_or(Value::Null));
    }
    before
}

/// Puts saved values back: null removes the key.
fn restore(target: &mut Map<String, Value>, saved: &Map<String, Value>) {
    for (key, value) in saved {
        if value.is_null() {
            target.remove(key);
        } else {
            target.insert(key.clone(), value.clone());
        }
    }
}

fn codex_value(v: &Value) -> Option<toml_edit::Item> {
    v.as_str().map(toml_edit::value)
}

/// Writes the gateway into the tool's settings so every session of it goes
/// through hotroute. `disconnect` reverses it.
pub fn connect(config: &Config, tool: &str, route: Option<&str>, home: &Path) -> Result<String> {
    let start = launch(config, tool, route)?;
    let path = settings_file(tool, home)?;
    let saved_path = saved_file(config, tool);
    if saved_path.exists() {
        disconnect(config, tool, home)?;
    }
    let gateway = config.gateway_url();
    let saved: Value = match tool {
        "claude" => {
            let mut doc = read_json(&path)?;
            let mut env = doc.get("env").and_then(Value::as_object).cloned().unwrap_or_default();
            let wanted = start.env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
            let before = swap(&mut env, wanted);
            doc.insert("env".into(), Value::Object(env));
            write_json(&path, &doc)?;
            json!({ "env": before })
        }
        "codex" => {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let mut doc: toml_edit::DocumentMut =
                text.parse().with_context(|| format!("{} is not TOML hotroute can edit; it was left alone", path.display()))?;
            let route = start.args.last().cloned().unwrap_or_default();
            let before = json!({
                "model_provider": doc.get("model_provider").and_then(|i| i.as_str()),
                "model": doc.get("model").and_then(|i| i.as_str()),
            });
            doc["model_provider"] = toml_edit::value("hotroute");
            doc["model"] = toml_edit::value(route);
            let providers = doc.entry("model_providers").or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
            if let Some(t) = providers.as_table_mut() {
                t.set_implicit(true);
            }
            let mut entry = toml_edit::Table::new();
            entry["name"] = toml_edit::value("hotroute");
            entry["base_url"] = toml_edit::value(format!("{gateway}/v1"));
            entry["wire_api"] = toml_edit::value("responses");
            entry["requires_openai_auth"] = toml_edit::value(true);
            providers["hotroute"] = toml_edit::Item::Table(entry);
            write_atomically(&path, &doc.to_string())?;
            before
        }
        _ => {
            let mut doc = read_json(&path)?;
            let models: Vec<Value> = start
                .env
                .iter()
                .find(|(k, _)| k == "AGY_LLM_GATEWAY_MODELS")
                .map(|(_, v)| v.split(',').map(|m| json!({ "modelId": m })).collect())
                .unwrap_or_default();
            let default = models.first().and_then(|m| m["modelId"].as_str()).unwrap_or_default().to_string();
            let mut wanted = Map::new();
            wanted.insert("gateway".into(), json!({ "enabled": true, "url": gateway, "apiKey": "hotroute", "wireProtocol": "openai" }));
            wanted.insert("models".into(), json!({ "defaultModelId": default, "list": models }));
            let before = swap(&mut doc, wanted);
            write_json(&path, &doc)?;
            Value::Object(before)
        }
    };
    write_atomically(&saved_path, &serde_json::to_string_pretty(&json!({ "file": path, "saved": saved }))?)?;
    Ok(format!("{tool} now always goes through hotroute ({}). Undo with: hotroute disconnect {tool}", path.display()))
}

/// Puts the tool's settings back as they were before `connect`.
pub fn disconnect(config: &Config, tool: &str, home: &Path) -> Result<String> {
    let path = settings_file(tool, home)?;
    let saved_path = saved_file(config, tool);
    let Ok(text) = std::fs::read_to_string(&saved_path) else {
        bail!("{tool} is not connected");
    };
    let record: Value = serde_json::from_str(&text)?;
    let empty = Map::new();
    let saved = record["saved"].as_object().unwrap_or(&empty);
    match tool {
        "claude" => {
            let mut doc = read_json(&path)?;
            let mut env = doc.get("env").and_then(Value::as_object).cloned().unwrap_or_default();
            restore(&mut env, saved.get("env").and_then(Value::as_object).unwrap_or(&empty));
            if env.is_empty() {
                doc.remove("env");
            } else {
                doc.insert("env".into(), Value::Object(env));
            }
            write_json(&path, &doc)?;
        }
        "codex" => {
            let mut doc: toml_edit::DocumentMut = std::fs::read_to_string(&path).unwrap_or_default().parse()?;
            // Only undo what is still ours: if the provider was changed since,
            // the user's own choice of provider and model is kept.
            let ours = doc.get("model_provider").and_then(|i| i.as_str()) == Some("hotroute");
            for key in ["model_provider", "model"] {
                if !ours {
                    continue;
                }
                match saved.get(key).and_then(codex_value) {
                    Some(item) => doc[key] = item,
                    None => {
                        doc.remove(key);
                    }
                }
            }
            let emptied = doc.get_mut("model_providers").and_then(|i| i.as_table_mut()).map(|t| {
                t.remove("hotroute");
                t.is_empty()
            });
            if emptied == Some(true) {
                doc.remove("model_providers");
            }
            write_atomically(&path, &doc.to_string())?;
        }
        _ => {
            let mut doc = read_json(&path)?;
            restore(&mut doc, saved);
            write_json(&path, &doc)?;
        }
    }
    std::fs::remove_file(&saved_path)?;
    Ok(format!("{tool} is back on its own settings ({}).", path.display()))
}

// ---------- starting hotroute at login (macOS) ----------

/// The user's home folder, where the tools keep their settings.
pub fn home() -> Result<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).context("HOME is not set")
}

pub const AGENT: &str = "ai.hotroute";

pub fn agent_file(home: &Path) -> PathBuf {
    home.join("Library/LaunchAgents").join(format!("{AGENT}.plist"))
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The login item: start `hotroute up` at login and keep it running.
pub fn agent_plist(exe: &Path, config_path: &Path, log: &Path) -> String {
    let dir = config_path.parent().unwrap_or(Path::new("/"));
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{AGENT}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>-c</string>
    <string>{}</string>
    <string>up</string>
  </array>
  <key>WorkingDirectory</key><string>{}</string>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>StandardOutPath</key><string>{}</string>
  <key>StandardErrorPath</key><string>{}</string>
</dict>
</plist>
"#,
        xml(&exe.display().to_string()),
        xml(&config_path.display().to_string()),
        xml(&dir.display().to_string()),
        xml(&log.display().to_string()),
        xml(&log.display().to_string()),
    )
}

fn launchctl(args: &[&str]) -> bool {
    std::process::Command::new("launchctl").args(args).output().is_ok_and(|o| o.status.success())
}

fn user_domain() -> String {
    let uid = std::process::Command::new("id").arg("-u").output().ok()
        .and_then(|o| String::from_utf8(o.stdout).ok()).unwrap_or_default();
    format!("gui/{}", uid.trim())
}

/// Turns starting at login on or off. Turning it on also starts hotroute now,
/// under the system's care, so a copy already running must be stopped first.
pub fn autostart(on: bool, config_path: &Path, home: &Path) -> Result<String> {
    let file = agent_file(home);
    let domain = user_domain();
    if !on {
        launchctl(&["bootout", &format!("{domain}/{AGENT}")]);
        if file.exists() {
            std::fs::remove_file(&file)?;
        }
        return Ok("hotroute no longer starts at login, and the copy started that way is stopped.".into());
    }
    let config_path = std::fs::canonicalize(config_path)?;
    let config = Config::load(&config_path)?;
    let exe = std::env::current_exe()?;
    std::fs::create_dir_all(&config.server.data_dir)?;
    let log = config.server.data_dir.join("hotroute.log");
    write_atomically(&file, &agent_plist(&exe, &config_path, &log))?;
    launchctl(&["bootout", &format!("{domain}/{AGENT}")]);
    if !launchctl(&["bootstrap", &domain, &file.display().to_string()]) {
        bail!("wrote {} but the system would not load it; it will still start at next login", file.display());
    }
    Ok(format!("hotroute now starts at login and is kept running. Log: {}", log.display()))
}
