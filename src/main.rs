// SPDX-License-Identifier: AGPL-3.0-or-later
use std::io::IsTerminal;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use stremiosync_server::{Config, VERSION, bind, healthcheck, serve, shutdown_signal};
use tracing::{error, info};

/// Watch-together rooms for the StremioSync plugin. Plain HTTP + WebSocket; put TLS in front.
#[derive(Parser)]
#[command(name = "stremiosync-server", version = VERSION)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Address to listen on (plain HTTP); `:PORT` means every interface
    #[arg(long, env = "STREMIOSYNC_LISTEN", default_value = ":47801", global = true)]
    listen: String,

    /// Server password; empty = open
    #[arg(
        long,
        env = "STREMIOSYNC_PASSWORD",
        default_value = "",
        hide_env_values = true,
        hide_default_value = true
    )]
    password: String,

    /// Extra allowed browser origins, comma-separated
    #[arg(long, env = "STREMIOSYNC_ORIGINS", default_value = "", hide_default_value = true)]
    origins: String,
}

#[derive(Subcommand)]
enum Command {
    /// Exit 0 if the local server answers /health (for container healthchecks)
    Healthcheck,
    /// Print the version
    Version,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Version) => {
            println!("{VERSION}");
            return ExitCode::SUCCESS;
        }
        Some(Command::Healthcheck) => {
            return match healthcheck(&cli.listen) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::FAILURE
                }
            };
        }
        None => {}
    }

    tracing_subscriber::fmt()
        .with_target(false)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();

    let listener = match bind(&cli.listen).await {
        Ok(l) => l,
        Err(e) => {
            error!("can't listen on {}: {e}", cli.listen);
            return ExitCode::FAILURE;
        }
    };
    let addr = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or(cli.listen.clone());
    info!(
        "StremioSync server {VERSION} on http://{addr} (password={})",
        !cli.password.is_empty()
    );

    let config = Config {
        password: cli.password,
        extra_origins: cli
            .origins
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
    };
    match serve(listener, config, shutdown_signal()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{e}");
            ExitCode::FAILURE
        }
    }
}
