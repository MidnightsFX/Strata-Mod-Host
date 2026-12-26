mod account;
mod admin;
mod app_auth;
mod art;
mod auth;
mod config;
mod db;
mod email;
mod images;
mod index;
mod likes;
mod manifest;
mod metadata;
mod modpack_pages;
mod modpacks;
mod package;
mod pages;
mod part_uploads;
mod publish;
mod server;
mod strata;
mod upload;
mod urls;
mod v1;
mod v2;

#[cfg(test)]
mod testutil;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use crate::config::Config;
use crate::server::AppState;

const USAGE: &str = "\
strata-mod-host: a self-hosted mod source with a package listing for mod managers

Usage: strata-mod-host [--config <path>]

The config file defaults to ./strata-mod-host.yaml when it exists (or STRATA_MOD_HOST_CONFIG).
STRATA_MOD_HOST_BIND_ADDRESS, STRATA_MOD_HOST_PORT, STRATA_MOD_HOST_PUBLIC_URL,
STRATA_MOD_HOST_PACKAGES_DIR and STRATA_MOD_HOST_DATA_DIR override the matching settings.
STRATA_MOD_HOST_STEAM_API_KEY, STRATA_MOD_HOST_DISCORD_CLIENT_SECRET,
STRATA_MOD_HOST_GITHUB_CLIENT_SECRET and STRATA_MOD_HOST_SMTP_URL fill in secrets for sections
the config file has.";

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
    tokio::spawn(strata::run_release_checks(state.clone()));
    tokio::spawn(art::run_fetches(state.clone()));
    tokio::spawn(modpacks::run_cleanups(state.clone()));
    let app = server::router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let result = axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await;
    info!("shutting down");
    state.save_downloads();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{e}");
            ExitCode::FAILURE
        }
    }
}

async fn shutdown_signal() {
    // Docker and systemd stop a service with SIGTERM. As PID 1 in a container an unhandled SIGTERM is
    // ignored, so Docker would kill the server after its timeout and the unsaved download counts with it.
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// The config path to use, or the exit code when the arguments only asked for help or were wrong.
fn parse_args() -> Result<Option<PathBuf>, ExitCode> {
    let mut args = std::env::args().skip(1);
    let mut config = std::env::var_os("STRATA_MOD_HOST_CONFIG").map(PathBuf::from);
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
                println!("strata-mod-host {}", env!("CARGO_PKG_VERSION"));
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
