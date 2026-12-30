use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use hotroute::capture::Store;
use hotroute::config::Config;
use hotroute::{apply, replay, report, trace, up};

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
    /// Make a suggested change to the route table (route/task/model).
    Apply { change: String },
    /// Reverse the latest `apply`.
    Undo,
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
