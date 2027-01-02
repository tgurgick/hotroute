//! `hotroute serve` runs the decision service. `hotroute up` also writes the
//! gateway's config and runs the gateway beside it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::capture::{Recorder, Store};
use crate::config::Config;
use crate::served::Collector;
use crate::server::{self, App};
use crate::state::FileStateStore;
use crate::table::Tables;

/// The service without a gateway to read from: decisions and turn records only.
pub fn app(tables: Arc<Tables>) -> Result<App> {
    build_app(tables, false)
}

pub fn build_app(tables: Arc<Tables>, follow_gateway: bool) -> Result<App> {
    let data_dir = tables.current().config.server.data_dir.clone();
    let collector = if follow_gateway {
        Collector::start(Arc::clone(&tables), Arc::new(Store::open(&data_dir)?))
    } else {
        Collector::disabled()
    };
    Ok(App {
        states: Arc::new(FileStateStore::new(data_dir.join("state"))?),
        recorder: Recorder::start(Store::open(&data_dir)?),
        collector,
        tables,
    })
}

fn write_gateway_config(config: &Config, path: &Path) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&config.gateway_config_with(crate::connect::has_key))?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

fn gateway_binary(config: &Config) -> String {
    std::env::var("HOTROUTE_GATEWAY").unwrap_or_else(|_| config.gateway.binary.clone())
}

/// Resolves on Ctrl-C or a terminate signal, so the gateway is always stopped
/// along with hotroute.
async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            },
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

pub async fn run(config_path: &Path, with_gateway: bool) -> Result<()> {
    let keys = crate::connect::load_env_file(config_path);
    let tables = Tables::open(config_path)?;
    let config = tables.current().config.clone();
    let app = build_app(Arc::clone(&tables), true)?;
    let recorder = app.recorder.clone();

    let listener = tokio::net::TcpListener::bind(&config.server.listen)
        .await
        .with_context(|| format!("cannot listen on {}", config.server.listen))?;

    let mut gateway = None;
    if with_gateway {
        std::fs::create_dir_all(&config.server.data_dir)?;
        let gateway_config: PathBuf = config.server.data_dir.join("gateway.yaml");
        write_gateway_config(&config, &gateway_config)?;
        // The gateway reloads its own config when the file changes, so a
        // change to models or routes reaches it without a restart.
        let path = gateway_config.clone();
        tables.on_change(move |new| {
            if let Err(e) = write_gateway_config(new, &path) {
                eprintln!("hotroute: could not update the gateway config: {e:#}");
            }
        });
        let binary = gateway_binary(&config);
        let log = std::fs::File::create(config.server.data_dir.join("gateway.log"))?;
        let child = tokio::process::Command::new(&binary)
            .arg("-f")
            .arg(&gateway_config)
            .envs(keys)
            .stdout(log.try_clone()?)
            .stderr(log)
            .kill_on_drop(true)
            .spawn();
        match child {
            Ok(child) => gateway = Some(child),
            Err(e) => bail!(
                "cannot start the gateway `{binary}`: {e}. Set [gateway] binary in the config, \
                 or HOTROUTE_GATEWAY, to the agentgateway binary."
            ),
        }
    }
    tables.watch(Duration::from_millis(300));

    eprintln!(
        "hotroute: deciding on http://{}  (route table {}, capture {})",
        config.server.listen,
        config.version,
        config.server.capture.as_str()
    );
    eprintln!("hotroute: open http://{} to see it working", config.server.listen);
    if with_gateway {
        eprintln!(
            "hotroute: gateway on http://127.0.0.1:{}  routes: {}",
            config.gateway.port,
            config.routes.keys().cloned().collect::<Vec<_>>().join(", ")
        );
        eprintln!("hotroute: point a harness at that address and ask for a route by name as the model");
    }

    let serve = axum::serve(listener, server::router(app));
    let result = match &mut gateway {
        Some(child) => tokio::select! {
            r = serve => r.map_err(Into::into),
            status = child.wait() => Err(anyhow::anyhow!(
                "the gateway stopped ({}); see {}",
                status.map(|s| s.to_string()).unwrap_or_else(|e| e.to_string()),
                config.server.data_dir.join("gateway.log").display()
            )),
            _ = shutdown() => Ok(()),
        },
        None => tokio::select! {
            r = serve => r.map_err(Into::into),
            _ = shutdown() => Ok(()),
        },
    };
    recorder.flush().await;
    if let Some(mut child) = gateway {
        let _ = child.kill().await;
    }
    result
}
