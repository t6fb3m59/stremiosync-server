// SPDX-License-Identifier: AGPL-3.0-or-later
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use stremiosync_server::{
    Config, DEFAULT_TRUSTED_PROXIES, Invite, Limits, VERSION, Verifier, bind, healthcheck, parse_trusted_proxies,
    serve, shutdown_signal,
};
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

    /// Wrong passwords and room codes a minute for the whole server, on top of each address's limit. 0 = no limit
    #[arg(long, env = "STREMIOSYNC_SERVER_GUESS_LIMIT", default_value_t = Limits::default().server_guesses)]
    server_guess_limit: u32,

    /// Most people in one room from one address (an IPv6 /64 counts as one); rooms can't turn it off. 0 = rooms decide
    #[arg(long, env = "STREMIOSYNC_ADDRESS_MEMBERS", default_value_t = Limits::default().address_members)]
    address_members: usize,

    /// Most open connections from one network (an IPv6 /56 counts as one). 0 = no limit
    #[arg(long, env = "STREMIOSYNC_ADDRESS_CONNECTIONS", default_value_t = Limits::default().address_connections)]
    address_connections: usize,

    /// Rooms one network may have open (an IPv6 /56 counts as one), opened at once, then one a minute. 0 = no limit
    #[arg(long, env = "STREMIOSYNC_ADDRESS_ROOMS", default_value_t = Limits::default().address_rooms)]
    address_rooms: u32,

    /// Reverse proxies whose X-Forwarded-For is believed (for the guess limits): addresses and ranges,
    /// comma-separated, or `none`. Empty = the default, this device only
    #[arg(
        long,
        env = "STREMIOSYNC_TRUSTED_PROXIES",
        default_value = "",
        hide_default_value = true
    )]
    trusted_proxies: String,

    /// Save the rooms here on shutdown and load them on start, so viewers stay in their rooms across a restart
    #[arg(long, env = "STREMIOSYNC_STATE_FILE")]
    state_file: Option<PathBuf>,

    /// What invites to this server's rooms start with, instead of the plugin's own. Empty = just the link
    #[arg(long, env = "STREMIOSYNC_INVITE_TEXT")]
    invite_text: Option<String>,

    /// Lines invites end with, one picked per room, one per line, instead of the plugin's own. Empty = none
    #[arg(long, env = "STREMIOSYNC_INVITE_LINES")]
    invite_lines: Option<String>,

    /// How much to log: error, warn, info, or debug (also each room opening, closing, joining and leaving)
    #[arg(long, env = "STREMIOSYNC_LOG_LEVEL", default_value = "info")]
    log_level: LogLevel,

    /// Seconds between summary lines (rooms, people, watching), logged only when they changed. 0 = none
    #[arg(long, env = "STREMIOSYNC_LOG_SUMMARY", default_value_t = 300)]
    log_summary: u64,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

impl From<LogLevel> for tracing::Level {
    fn from(l: LogLevel) -> Self {
        match l {
            LogLevel::Error => Self::ERROR,
            LogLevel::Warn => Self::WARN,
            LogLevel::Info => Self::INFO,
            LogLevel::Debug => Self::DEBUG,
        }
    }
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
        .with_max_level(tracing::Level::from(cli.log_level))
        .with_target(false)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();

    let proxies = if cli.trusted_proxies.trim().is_empty() {
        DEFAULT_TRUSTED_PROXIES
    } else {
        &cli.trusted_proxies
    };
    let trusted_proxies = match parse_trusted_proxies(proxies) {
        Ok(p) => p,
        Err(e) => {
            error!("STREMIOSYNC_TRUSTED_PROXIES: {e}");
            return ExitCode::FAILURE;
        }
    };

    let password = match (!cli.password.is_empty())
        .then(|| Verifier::generate(&cli.password))
        .transpose()
    {
        Ok(p) => p,
        Err(e) => {
            error!("STREMIOSYNC_PASSWORD: {e}");
            return ExitCode::FAILURE;
        }
    };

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
        "StremioSync server {VERSION} listening on http://{addr}, {}",
        if password.is_some() {
            "password required"
        } else {
            "open to anyone"
        }
    );
    let shown: Vec<String> = trusted_proxies.iter().map(ToString::to_string).collect();
    info!(
        "trusted proxies: {}",
        if shown.is_empty() {
            "none".into()
        } else {
            shown.join(", ")
        }
    );

    let config = Config {
        password,
        limits: Limits {
            rooms: cli.max_rooms,
            members: cli.max_members,
            messages: cli.max_messages,
            server_guesses: cli.server_guess_limit,
            address_members: cli.address_members,
            address_connections: cli.address_connections,
            address_rooms: cli.address_rooms,
        },
        state_file: cli.state_file.filter(|p| !p.as_os_str().is_empty()),
        invite: Invite::new(cli.invite_text.as_deref(), cli.invite_lines.as_deref()),
        log_summary: (cli.log_summary > 0).then(|| std::time::Duration::from_secs(cli.log_summary)),
        trusted_proxies,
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
