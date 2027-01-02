//! Changing the config the way the page does, and starting tools through hotroute.

use hotroute::apply::{self, Edit};
use hotroute::config::Config;
use hotroute::connect;

const START: &str = r#"# kept comment
[server]
data_dir = "DATA"

[models.sonnet]
provider = "anthropic"

[routes.code]
engine = "alias"
model = "sonnet"
"#;

fn config_in(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("hotroute.toml");
    std::fs::write(&path, START.replace("DATA", &dir.join("data").display().to_string())).unwrap();
    path
}

fn edit(path: &std::path::Path, json: &str) -> anyhow::Result<String> {
    apply::edit(path, &serde_json::from_str::<Edit>(json).unwrap())
}

#[test]
fn edits_are_written_checked_and_undone() {
    let dir = tempfile::tempdir().unwrap();
    let path = config_in(dir.path());
    let original = std::fs::read_to_string(&path).unwrap();

    edit(&path, r#"{"op":"set_model","name":"gpt","provider":"openAI","model":"gpt-5.4-mini","api_key_env":"OPENAI_API_KEY","input_price":0.5}"#).unwrap();
    edit(&path, r#"{"op":"set_route","name":"codex","engine":"alias","model":"gpt"}"#).unwrap();
    edit(&path, r#"{"op":"set_branch","route":"code","task":"docs","model":"gpt"}"#).unwrap();
    let config = Config::load(&path).unwrap();
    assert_eq!(config.models["gpt"].api_key_env.as_deref(), Some("OPENAI_API_KEY"));
    assert_eq!(config.models["gpt"].input_price, Some(0.5));
    assert_eq!(config.routes["codex"].model.as_deref(), Some("gpt"));
    assert_eq!(config.routes["code"].by_task["docs"], "gpt");
    assert!(std::fs::read_to_string(&path).unwrap().starts_with("# kept comment"));

    // A change that would not load is refused and nothing is written.
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(edit(&path, r#"{"op":"remove_model","name":"gpt"}"#).is_err());
    assert!(edit(&path, r#"{"op":"set_route","name":"bad name","engine":"alias","model":"gpt"}"#).is_err());
    assert!(edit(&path, r#"{"op":"set_capture","mode":"everything"}"#).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

    // Clearing a branch, then undoing every step, ends where it started.
    edit(&path, r#"{"op":"set_branch","route":"code","task":"docs","model":null}"#).unwrap();
    assert!(Config::load(&path).unwrap().routes["code"].by_task.is_empty());
    for _ in 0..4 {
        apply::undo(&path).unwrap();
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn each_tool_is_pointed_at_the_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let path = config_in(dir.path());
    edit(&path, r#"{"op":"set_route","name":"codex","engine":"alias","model":"sonnet"}"#).unwrap();
    let config = Config::load(&path).unwrap();
    let gateway = config.gateway_url();

    let claude = connect::launch(&config, "claude", None).unwrap();
    assert!(claude.env.contains(&("ANTHROPIC_BASE_URL".into(), gateway.clone())));
    assert!(claude.env.contains(&("ANTHROPIC_MODEL".into(), "code".into())));

    // A route named after the tool is the one it asks for.
    let codex = connect::launch(&config, "codex", None).unwrap();
    assert_eq!(codex.args.last().map(String::as_str), Some("codex"));
    assert!(codex.args.iter().any(|a| a.contains(&format!("{gateway}/v1"))));

    let agy = connect::launch(&config, "agy", Some("codex")).unwrap();
    assert!(agy.env.contains(&("AGY_LLM_GATEWAY_MODELS".into(), "codex,code".into())));

    assert!(connect::launch(&config, "claude", Some("missing")).is_err());
    assert!(connect::launch(&config, "cursor", None).is_err());
}

#[test]
fn connect_writes_each_tools_settings_and_disconnect_restores_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = config_in(dir.path());
    let config = Config::load(&path).unwrap();
    let home = dir.path().join("home");
    let gateway = config.gateway_url();

    // Each tool starts with settings of its own that must survive.
    let files = [
        ("claude", r#"{
  "enabledPlugins": {
    "a": true
  },
  "env": {
    "ANTHROPIC_MODEL": "mine",
    "KEEP": "1"
  }
}
"#),
        ("codex", "model = \"gpt-mine\"\nmodel_reasoning_effort = \"high\"\n\n[features]\nx = true\n"),
        ("agy", "{\n  \"plugins\": {},\n  \"userSettings\": {\n    \"a\": 1\n  }\n}\n"),
    ];
    for (tool, text) in files {
        let file = connect::settings_file(tool, &home).unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();

        assert!(!connect::is_connected(&config, tool, &home));
        connect::connect(&config, tool, None, &home).unwrap();
        assert!(connect::is_connected(&config, tool, &home));
        let after = std::fs::read_to_string(&file).unwrap();
        assert!(after.contains(&gateway), "{tool}: {after}");
        // Connecting twice is the same as once.
        connect::connect(&config, tool, None, &home).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), after);

        connect::disconnect(&config, tool, &home).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text, "{tool}");
        assert!(!connect::is_connected(&config, tool, &home));
        assert!(connect::disconnect(&config, tool, &home).is_err());
    }

    // A tool with no settings file yet gets one, and loses only what was added.
    let fresh = dir.path().join("fresh");
    connect::connect(&config, "claude", None, &fresh).unwrap();
    connect::disconnect(&config, "claude", &fresh).unwrap();
    assert_eq!(std::fs::read_to_string(connect::settings_file("claude", &fresh).unwrap()).unwrap().trim(), "{}");

    // Settings hotroute cannot read are left exactly as they are.
    let broken = connect::settings_file("claude", &home).unwrap();
    std::fs::write(&broken, "{ not json").unwrap();
    assert!(connect::connect(&config, "claude", None, &home).is_err());
    assert_eq!(std::fs::read_to_string(&broken).unwrap(), "{ not json");
}

#[test]
fn the_login_item_starts_hotroute_with_this_config() {
    let plist = connect::agent_plist("/a/hotroute".as_ref(), "/b & c/hotroute.toml".as_ref(), "/b/log".as_ref());
    assert!(plist.contains("<string>/a/hotroute</string>"));
    assert!(plist.contains("<string>/b &amp; c/hotroute.toml</string>"));
    assert!(plist.contains("<string>up</string>"));
    assert!(plist.contains("<key>KeepAlive</key><true/>"));
}

#[test]
fn pinning_cache_lifetime_and_markers_are_set_and_left_alone_when_unsaid() {
    use hotroute::config::Pin;
    let dir = tempfile::tempdir().unwrap();
    let path = config_in(dir.path());
    assert_eq!(Config::load(&path).unwrap().routes["code"].pin, Pin::Warm);
    assert_eq!(Config::load(&path).unwrap().cache.ttl_seconds, 300);

    edit(&path, r#"{"op":"set_route","name":"code","engine":"alias","model":"sonnet","pin":"session"}"#).unwrap();
    edit(&path, r#"{"op":"set_cache","ttl_seconds":3600}"#).unwrap();
    edit(&path, r#"{"op":"set_model","name":"sonnet","provider":"anthropic","cache_markers":true}"#).unwrap();
    // Saying nothing about them keeps them.
    edit(&path, r#"{"op":"set_route","name":"code","engine":"alias","model":"sonnet"}"#).unwrap();
    edit(&path, r#"{"op":"set_model","name":"sonnet","provider":"anthropic","input_price":3.0}"#).unwrap();
    let config = Config::load(&path).unwrap();
    assert_eq!(config.routes["code"].pin, Pin::Session);
    assert_eq!(config.cache.ttl_seconds, 3600);
    assert!(config.models["sonnet"].cache_markers);
    let gateway = config.gateway_config();
    assert_eq!(gateway["llm"]["models"][0]["promptCaching"]["cacheSystem"], true);

    // Unknown modes and a zero lifetime are refused; the default is not written out.
    assert!(edit(&path, r#"{"op":"set_route","name":"code","engine":"alias","model":"sonnet","pin":"forever"}"#).is_err());
    assert!(edit(&path, r#"{"op":"set_cache","ttl_seconds":0}"#).is_err());
    edit(&path, r#"{"op":"set_route","name":"code","engine":"alias","model":"sonnet","pin":"warm"}"#).unwrap();
    assert!(!std::fs::read_to_string(&path).unwrap().contains("pin ="));
}

#[test]
fn cloud_models_carry_their_account_settings_to_the_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let path = config_in(dir.path());

    // A cloud provider without where to find it is refused, and nothing is written.
    assert!(edit(&path, r#"{"op":"set_model","name":"aws","provider":"bedrock"}"#).is_err());
    edit(&path, r#"{"op":"set_model","name":"aws","provider":"bedrock","model":"us.anthropic.claude-sonnet-5-6","aws_region":"us-east-1"}"#).unwrap();
    edit(&path, r#"{"op":"set_model","name":"gcp","provider":"vertex","vertex_project":"proj"}"#).unwrap();
    edit(&path, r#"{"op":"set_model","name":"az","provider":"azure","model":"deploy","azure_resource":"res"}"#).unwrap();
    // An edit that leaves the cloud settings out keeps them.
    edit(&path, r#"{"op":"set_model","name":"aws","provider":"bedrock","model":"us.anthropic.claude-sonnet-5-6","input_price":3.0}"#).unwrap();

    let config = Config::load(&path).unwrap();
    assert_eq!(config.models["aws"].aws_region.as_deref(), Some("us-east-1"));
    // Cloud models use this machine's account, so hotroute can call them; a sign-in model it cannot.
    assert!(config.models["aws"].callable(|_| false));
    assert!(!config.models["sonnet"].callable(|_| false));

    let gateway = config.gateway_config();
    let model = |name: &str| gateway["llm"]["models"].as_array().unwrap().iter().find(|m| m["name"] == name).unwrap().clone();
    assert_eq!(model("aws")["params"]["awsRegion"], "us-east-1");
    assert_eq!(model("gcp")["params"]["vertexProject"], "proj");
    assert_eq!(model("az")["params"]["azureResourceName"], "res");
    assert_eq!(model("az")["params"]["azureResourceType"], "openAI");
    // Model requests are taken on this machine only.
    assert_eq!(gateway["gateways"]["default"]["bindAddress"], "127.0.0.1");
    assert!(gateway["llm"].get("port").is_none());
}
