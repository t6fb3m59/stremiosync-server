// SPDX-License-Identifier: AGPL-3.0-or-later
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use stremiosync_server::{Config, Limits, VERSION, Verifier, bind, healthcheck, serve, shutdown_signal};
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

    /// Most rooms at once; when full, the longest-empty room makes way. 0 = no limit
    #[arg(long, env = "STREMIOSYNC_MAX_ROOMS", default_value_t = Limits::default().rooms)]
    max_rooms: usize,

    /// Most people in a room. 0 = no limit
    #[arg(long, env = "STREMIOSYNC_MAX_MEMBERS", default_value_t = Limits::default().members)]
    max_members: usize,

    /// Messages a second one connection may send (bursts of 3 s worth); faster is closed. 0 = no limit
    #[arg(long, env = "STREMIOSYNC_MAX_MESSAGES", default_value_t = Limits::default().messages)]
    max_messages: u32,

    /// Behind a reverse proxy: take clients' addresses from its X-Forwarded-For (only for limiting guesses)
    #[arg(long, env = "STREMIOSYNC_TRUST_PROXY", action = clap::ArgAction::SetTrue,
          value_parser = clap::builder::FalseyValueParser::new())]
    trust_proxy: bool,

    /// Save the rooms here on shutdown and load them on start, so viewers stay in their rooms across a restart
    #[arg(long, env = "STREMIOSYNC_STATE_FILE")]
    state_file: Option<PathBuf>,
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

    let password = (!cli.password.is_empty()).then(|| Verifier::generate(&cli.password));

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
        "StremioSync server {VERSION} on http://{addr} (password={}, trust_proxy={})",
        password.is_some(),
        cli.trust_proxy
    );

    let config = Config {
        password,
        limits: Limits {
            rooms: cli.max_rooms,
            members: cli.max_members,
            messages: cli.max_messages,
        },
        state_file: cli.state_file.filter(|p| !p.as_os_str().is_empty()),
        trust_proxy: cli.trust_proxy,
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
