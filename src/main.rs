mod config;
mod index;
mod manifest;
mod metadata;
mod package;
mod pages;
mod publish;
mod server;
mod urls;
mod v1;
mod v2;

#[cfg(test)]
mod testutil;

use std::path::PathBuf;
use std::process::ExitCode;

use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use crate::config::Config;
use crate::server::AppState;

const USAGE: &str = "\
modhost: a self-hosted mod source with a Thunderstore-compatible package listing

Usage: modhost [--config <path>]

The config file defaults to ./modhost.toml when it exists (or MODHOST_CONFIG).
MODHOST_BIND_ADDRESS, MODHOST_PORT, MODHOST_PUBLIC_URL, MODHOST_PACKAGES_DIR and
MODHOST_DATA_DIR override the matching settings.";

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let config_path = match parse_args() {
        Ok(path) => path,
        Err(code) => return code,
    };
    let config = match Config::load(config_path.as_deref()) {
        Ok(config) => config,
        Err(e) => {
            error!("config: {e}");
            return ExitCode::FAILURE;
        }
    };
    let address = format!("{}:{}", config.bind_address, config.port);
    let state = match AppState::new(config) {
        Ok(state) => state,
        Err(e) => {
            error!("{e}");
            return ExitCode::FAILURE;
        }
    };
    state.rescan().await;

    let listener = match tokio::net::TcpListener::bind(&address).await {
        Ok(listener) => listener,
        Err(e) => {
            error!("cannot listen on {address}: {e}");
            return ExitCode::FAILURE;
        }
    };
    info!(
        "listening on http://{address}, public URL {}, packages in {}",
        state.config.public_url,
        state.config.packages_dir.display()
    );
    tokio::spawn(server::run_rescans(state.clone()));
    let result = axum::serve(listener, server::router(state.clone()))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await;
    state.save_downloads();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// The config path to use, or the exit code when the arguments only asked for help or were wrong.
fn parse_args() -> Result<Option<PathBuf>, ExitCode> {
    let mut args = std::env::args().skip(1);
    let mut config = std::env::var_os("MODHOST_CONFIG").map(PathBuf::from);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" | "-c" => match args.next() {
                Some(path) => config = Some(path.into()),
                None => {
                    eprintln!("--config needs a path");
                    return Err(ExitCode::from(2));
                }
            },
            "--help" | "-h" => {
                println!("{USAGE}");
                return Err(ExitCode::SUCCESS);
            }
            "--version" | "-V" => {
                println!("modhost {}", env!("CARGO_PKG_VERSION"));
                return Err(ExitCode::SUCCESS);
            }
            other => {
                eprintln!("unknown argument {other}\n\n{USAGE}");
                return Err(ExitCode::from(2));
            }
        }
    }
    Ok(config)
}
