use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use hotroute::capture::Store;
use hotroute::config::Config;
use hotroute::{apply, connect, replay, report, sessions, trace, up};

#[derive(Parser)]
#[command(name = "hotroute", version, about = "A routing and learning service for LLM traffic")]
struct Cli {
    /// The config file, which is also the route table.
    #[arg(long, short, global = true, default_value = "hotroute.toml")]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start hotroute and the gateway.
    Up,
    /// Start hotroute only, for a gateway you run yourself.
    Serve,
    /// Show why a turn was routed the way it was (the latest, or by id).
    Trace {
        /// A turn id or the start of one. Defaults to the latest turn.
        turn: Option<String>,
        /// List recent turns instead.
        #[arg(long)]
        list: bool,
    },
    /// Resend stored turns to another model and compare the answers.
    Replay {
        /// The model to try, by its name under [models].
        #[arg(long)]
        to: String,
        /// Only turns that asked for this route.
        #[arg(long)]
        route: Option<String>,
        /// Only this kind of work (debugging, docs, tests, ...).
        #[arg(long)]
        task: Option<String>,
        /// One turn, by the start of its id.
        #[arg(long)]
        turn: Option<String>,
        /// The most recent N matching turns.
        #[arg(long, default_value_t = 10)]
        last: usize,
    },
    /// Show what is working for you and what is worth changing.
    Report,
    /// Seed hotroute with turns from past Claude Code and Codex chats on this machine.
    Import {
        /// `claude`, `codex` or `all`.
        #[arg(default_value = "all")]
        source: String,
        /// How far back to read.
        #[arg(long, default_value_t = 30)]
        days: i64,
        /// At most this many turns, newest first.
        #[arg(long, default_value_t = 300)]
        max: usize,
        /// Leave out turns whose conversation is longer than this many characters.
        #[arg(long, default_value_t = 400_000)]
        max_chars: usize,
        /// The route the turns are filed under. Defaults to `code`, else the first route.
        #[arg(long)]
        route: Option<String>,
        /// Show what would be imported and store nothing.
        #[arg(long)]
        dry_run: bool,
        /// Print the summary as JSON.
        #[arg(long)]
        json: bool,
        /// Where Claude Code keeps transcripts. Defaults to ~/.claude/projects.
        #[arg(long)]
        claude_dir: Option<std::path::PathBuf>,
        /// Where Codex keeps transcripts. Defaults to ~/.codex/sessions.
        #[arg(long)]
        codex_dir: Option<std::path::PathBuf>,
    },
    /// Show what each session cost and how well the provider cache held.
    Sessions {
        /// How many of the latest sessions to list.
        #[arg(long, default_value_t = 20)]
        last: usize,
    },
    /// Make a suggested change to the route table (route/task/model).
    Apply { change: String },
    /// Reverse the latest `apply`.
    Undo,
    /// Start a coding tool (claude, codex, agy) with its turns sent through hotroute.
    Run {
        tool: String,
        /// The route it asks for. Defaults to `code`, else the first route.
        #[arg(long)]
        route: Option<String>,
        /// Passed on to the tool.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Make a tool (claude, codex, agy) always go through hotroute, by
    /// writing the gateway into the tool's own settings.
    Connect {
        tool: String,
        #[arg(long)]
        route: Option<String>,
    },
    /// Put a tool's settings back as they were before `connect`.
    Disconnect { tool: String },
    /// Start hotroute at login and keep it running (`on`), or stop that (`off`).
    Autostart { state: String },
    /// Check the config file and print the routes it defines.
    Check,
    /// Print the gateway config hotroute would write.
    GatewayConfig,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Up => up::run(&cli.config, true).await,
        Command::Serve => up::run(&cli.config, false).await,
        Command::Trace { turn, list } => {
            let config = Config::load(&cli.config)?;
            let store = Store::open(&config.server.data_dir)?;
            let text = if list {
                trace::list(&store, 20)?
            } else {
                trace::render(&store, turn.as_deref())?
            };
            print!("{text}");
            Ok(())
        }
        Command::Import { source, days, max, max_chars, route, dry_run, json, claude_dir, codex_dir } => {
            let config = Config::load(&cli.config)?;
            let store = Store::open(&config.server.data_dir)?;
            let home = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default());
            let options = hotroute::import::Options {
                source, days, max, max_chars, route, dry_run,
                claude_dir: claude_dir.unwrap_or_else(|| home.join(".claude/projects")),
                codex_dir: codex_dir.unwrap_or_else(|| home.join(".codex/sessions")),
            };
            let summary = hotroute::import::run(&config, &store, &options)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&summary)?);
            } else {
                print!("{}", hotroute::import::render(&summary));
            }
            Ok(())
        }
        Command::Sessions { last } => {
            let config = Config::load(&cli.config)?;
            let store = Store::open(&config.server.data_dir)?;
            let (rollups, totals) = sessions::load(&config, &store)?;
            print!("{}", sessions::render(&rollups, &totals, last));
            Ok(())
        }
        Command::Replay { to, route, task, turn, last } => {
            let config = Config::load(&cli.config)?;
            let store = Store::open(&config.server.data_dir)?;
            let selection = replay::Selection { route, task, turn, last };
            let outcomes = replay::run(&config, &store, &selection, &to).await?;
            for o in &outcomes {
                let verdict = match o.judgments.last() {
                    Some(j) => format!("{}: {}", j.verdict, j.reason),
                    None => o.note.clone().unwrap_or_else(|| "not judged".into()),
                };
                println!("{}  {} -> {}  {}  {verdict}", &o.run.turn_id[..12], o.run.original_model.as_deref().unwrap_or("?"), o.run.model, o.served.status);
            }
            println!("\n{} turns replayed to {to}. See the comparison with: hotroute report", outcomes.len());
            Ok(())
        }
        Command::Report => {
            let config = Config::load(&cli.config)?;
            print!("{}", report::build(&Store::open(&config.server.data_dir)?)?.text);
            Ok(())
        }
        Command::Apply { change } => {
            println!("{}", apply::apply(&cli.config, &change)?);
            Ok(())
        }
        Command::Undo => {
            println!("{}", apply::undo(&cli.config)?);
            Ok(())
        }
        Command::Run { tool, route, args } => {
            let config = Config::load(&cli.config)?;
            let start = connect::launch(&config, &tool, route.as_deref())?;
            let address = config.gateway_url();
            let reachable = address.strip_prefix("http://").and_then(|a| a.parse::<std::net::SocketAddr>().ok())
                .is_some_and(|a| std::net::TcpStream::connect_timeout(&a, std::time::Duration::from_millis(300)).is_ok());
            if !reachable {
                anyhow::bail!("hotroute is not running at {address}. Start it with: hotroute -c {} up", cli.config.display());
            }
            use std::os::unix::process::CommandExt;
            let error = std::process::Command::new(&start.program).envs(start.env).args(start.args).args(args).exec();
            Err(anyhow::anyhow!("cannot start `{}`: {error}", start.program))
        }
        Command::Connect { tool, route } => {
            let config = Config::load(&cli.config)?;
            println!("{}", connect::connect(&config, &tool, route.as_deref(), &connect::home()?)?);
            Ok(())
        }
        Command::Disconnect { tool } => {
            let config = Config::load(&cli.config)?;
            println!("{}", connect::disconnect(&config, &tool, &connect::home()?)?);
            Ok(())
        }
        Command::Autostart { state } => {
            let on = match state.as_str() {
                "on" => true,
                "off" => false,
                _ => anyhow::bail!("say `on` or `off`"),
            };
            println!("{}", connect::autostart(on, &cli.config, &connect::home()?)?);
            Ok(())
        }
        Command::Check => {
            let config = Config::load(&cli.config)?;
            println!("ok: route table {}", config.version);
            for (name, route) in &config.routes {
                let detail = match route.engine.as_str() {
                    "alias" => format!("always {}", route.model.as_deref().unwrap_or("?")),
                    _ => format!(
                        "{} / {}: efficient {:?}, capable {:?}",
                        route.engine,
                        route.algorithm.as_deref().unwrap_or("auto"),
                        route.efficient,
                        route.capable
                    ),
                };
                println!("  {name}: {detail}");
            }
            Ok(())
        }
        Command::GatewayConfig => {
            let config = Config::load(&cli.config)?;
            println!("{}", serde_json::to_string_pretty(&config.gateway_config())?);
            Ok(())
        }
    }
}
