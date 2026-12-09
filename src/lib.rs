// SPDX-License-Identifier: AGPL-3.0-or-later
//! StremioSync server: watch-together rooms for the Stremio Enhanced plugin, over plain
//! HTTP + WebSocket on one port. TLS belongs in front (Stremio only connects to trusted wss://).

pub mod auth;
pub mod clock;
pub mod hub;

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::ListenerExt;
use futures_util::{SinkExt, StreamExt};
use ipnet::IpNet;
use tokio::net::TcpListener;
use tokio::time::{Instant, sleep, timeout};
use tracing::{info, warn};

pub use auth::Verifier;
use hub::msg::{ClientMsg, pong};
use hub::{Hub, Outlet, now_ms};
pub use hub::{Invite, Limits};

/// Release builds set `STREMIOSYNC_VERSION` from the git tag.
pub const VERSION: &str = match option_env!("STREMIOSYNC_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};

pub const DEFAULT_ORIGINS: &[&str] = &[
    "https://web.stremio.com",
    "https://app.strem.io",
    "https://web.strem.io",
    "https://staging.strem.io",
];

/// Real messages stay under ~9 KB.
const MAX_MESSAGE: usize = 64 * 1024;
/// Per connection; the library's 128 KiB defaults cost ~130 KB a viewer.
const READ_BUFFER: usize = 4 * 1024;
const WRITE_BUFFER: usize = 4 * 1024;
/// A client this far behind on reading is dropped.
const MAX_WRITE_BUFFER: usize = 1024 * 1024;
const HELLO_TIMEOUT: Duration = Duration::from_secs(8);
/// Backstop for a silent connection; the hub closes silent members much sooner.
const READ_IDLE: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(500);
/// Ticks this far apart mean the server itself didn't run (stopped, or starved of CPU).
const STALL: Duration = Duration::from_millis(1500);
const BATCH: usize = 32;
/// Connections still waiting to say hello, at most.
const MAX_PENDING: usize = 256;

pub struct Config {
    /// None: open to anyone who can reach it.
    pub password: Option<Verifier>,
    pub limits: Limits,
    /// Rooms are saved here on shutdown (when anyone is connected) and loaded on start.
    pub state_file: Option<PathBuf>,
    /// Extra allowed browser origins, on top of [`DEFAULT_ORIGINS`]. `*` allows any.
    pub extra_origins: Vec<String>,
    /// Connections from these may say who the client is (`X-Forwarded-For`), for the guess limits.
    pub trusted_proxies: Vec<IpNet>,
    pub invite: Invite,
    /// How often to log the totals (rooms, people, watching) when they changed. None: never.
    pub log_summary: Option<Duration>,
}

/// This device only: itself, its Docker networks, and the usual Kubernetes pod networks (k3s and RKE2, Flannel,
/// Talos and k0s, MicroK8s, OpenShift, Weave).
pub const DEFAULT_TRUSTED_PROXIES: &str =
    "127.0.0.0/8, ::1, 172.16.0.0/12, 10.42.0.0/16, 10.244.0.0/16, 10.1.0.0/16, 10.128.0.0/14, 10.32.0.0/12";

/// Addresses and ranges, comma-separated; `none` for none.
pub fn parse_trusted_proxies(s: &str) -> Result<Vec<IpNet>, String> {
    if s.trim().eq_ignore_ascii_case("none") {
        return Ok(vec![]);
    }
    s.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            p.parse::<IpNet>()
                .or_else(|_| p.parse::<IpAddr>().map(IpNet::from))
                .map_err(|_| format!("{p:?} isn't an address or a range like 10.0.0.0/8"))
        })
        .collect()
}

struct App {
    hub: Hub,
    origins: Vec<String>,
    pending: AtomicUsize,
    trusted_proxies: Vec<IpNet>,
    /// Random per start: clients' addresses are kept only as hashes with it, in memory.
    address_key: [u8; 32],
}

/// Counts a connection as waiting for its hello until dropped.
struct Pending<'a>(&'a AtomicUsize);
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl App {
    fn trusted(&self, ip: &IpAddr) -> bool {
        self.trusted_proxies.iter().any(|n| n.contains(ip))
    }

    /// Only a trusted proxy may say who the client is. Proxies append what they saw, so the header is read from the
    /// right, past any trusted proxies, to the first address that isn't one.
    fn client_hash(&self, peer: SocketAddr, headers: &HeaderMap) -> [u8; 16] {
        let mut client = peer.ip().to_canonical();
        let forwarded = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok());
        if let Some(list) = forwarded.filter(|_| self.trusted(&client)) {
            for entry in list.rsplit(',') {
                match entry.trim().parse::<IpAddr>().map(|ip| ip.to_canonical()) {
                    Ok(ip) => {
                        client = ip;
                        if !self.trusted(&ip) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        let h = auth::hmac(&self.address_key, client.to_string().as_bytes());
        std::array::from_fn(|i| h[i])
    }

    fn origin_ok(&self, origin: Option<&str>) -> bool {
        match origin {
            None | Some("") => true, // non-browser clients
            Some(o) => self.origins.iter().any(|a| a == "*" || a.eq_ignore_ascii_case(o)),
        }
    }
}

/// Serves until `shutdown` completes.
pub async fn serve(
    listener: TcpListener,
    config: Config,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let mut origins: Vec<String> = DEFAULT_ORIGINS.iter().map(|s| s.to_string()).collect();
    origins.extend(config.extra_origins);
    let app = Arc::new(App {
        hub: Hub::with_limits(config.password, config.limits).with_invite(config.invite),
        origins,
        pending: AtomicUsize::new(0),
        trusted_proxies: config.trusted_proxies,
        address_key: {
            let mut k = [0u8; 32];
            rand::fill(&mut k);
            k
        },
    });
    if let Some(path) = &config.state_file {
        load_rooms(&app.hub, path);
    }
    let shutdown = {
        let app = app.clone();
        async move {
            shutdown.await;
            // with the rooms saved, tell everyone to come back soon; let the notice go out before closing
            if config.state_file.as_deref().is_some_and(|p| save_rooms(&app.hub, p)) {
                app.hub.restarting();
                sleep(Duration::from_millis(200)).await;
            }
            app.hub.close_all();
        }
    };

    let ticker = {
        let (app, log_summary) = (app.clone(), config.log_summary);
        tokio::spawn(async move {
            let mut t = tokio::time::interval(TICK);
            let (mut logged, mut last, mut ticked) = (Instant::now(), (0, 0, 0), Instant::now());
            loop {
                t.tick().await;
                let gap = ticked.elapsed();
                ticked = Instant::now();
                if gap > STALL {
                    app.hub.stalled(gap.as_millis() as i64, now_ms());
                }
                app.hub.tick(now_ms());
                if let Some(every) = log_summary
                    && logged.elapsed() >= every
                {
                    logged = Instant::now();
                    let totals = app.hub.totals();
                    if totals != last {
                        let (rooms, people, watching) = totals;
                        info!("{rooms} rooms, {people} people connected, {watching} watching");
                        last = totals;
                    }
                }
            }
        })
    };

    let router = Router::new()
        .route("/", get(root))
        .route("/health", get(health))
        .route("/ws", get(ws))
        .with_state(app);
    // no Nagle: small messages go out at once
    let listener = listener.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    let res = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown)
        .await;
    ticker.abort();
    res
}

fn load_rooms(hub: &Hub, path: &Path) {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            warn!("can't read the saved rooms in {}: {e}", path.display());
            return;
        }
    };
    let started = Instant::now();
    match hub.restore(&bytes, now_ms()) {
        Ok(n) => info!("restored {n} rooms in {} ms", started.elapsed().as_millis()),
        Err(e) => warn!("saved rooms not restored: {e}"),
    }
    // used once: rooms change from here on, and nothing stays on disk longer than needed
    if let Err(e) = std::fs::remove_file(path) {
        warn!("can't remove {}: {e}", path.display());
    }
}

/// True when saved.
fn save_rooms(hub: &Hub, path: &Path) -> bool {
    let started = Instant::now();
    let Some(bytes) = hub.snapshot(now_ms()) else {
        info!("nobody connected: rooms not saved");
        return false;
    };
    let tmp = path.with_extension("tmp");
    let written = write_private(&tmp, &bytes).and_then(|()| std::fs::rename(&tmp, path));
    match written {
        Ok(()) => {
            info!(
                "saved {} rooms ({} KB) in {} ms",
                hub.room_count(),
                bytes.len() / 1024,
                started.elapsed().as_millis()
            );
            true
        }
        Err(e) => {
            warn!("can't save the rooms to {}: {e}", path.display());
            false
        }
    }
}

/// Readable by the server's user only: it holds room codes and names.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

async fn root() -> String {
    format!(
        "StremioSync server {VERSION} is running.\nIn Stremio Enhanced, add this server's address under Servers in the StremioSync plugin's settings.\nFree software under the GNU AGPL v3 or later; source: https://github.com/t6fb3m59/stremiosync-server\n"
    )
}

async fn health(State(app): State<Arc<App>>) -> Response {
    let body = serde_json::json!({
        "app": "stremiosync",
        "version": VERSION,
        "password": app.hub.has_password(),
        "rooms": app.hub.room_count(),
    });
    // readable from any page: the plugin uses it to recognise a StremioSync server
    (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        ],
        body.to_string(),
    )
        .into_response()
}

async fn ws(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    if !app.origin_ok(origin) {
        warn!("rejected origin {origin:?}");
        return (StatusCode::FORBIDDEN, "origin not allowed\n").into_response();
    }
    upgrade
        .read_buffer_size(READ_BUFFER)
        .write_buffer_size(WRITE_BUFFER)
        .max_write_buffer_size(MAX_WRITE_BUFFER)
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |socket| {
            let client = app.client_hash(peer, &headers);
            connection(app, socket, client)
        })
}

/// Runs one client connection until it closes.
async fn connection(app: Arc<App>, socket: WebSocket, client: [u8; 16]) {
    let (mut sink, mut stream) = socket.split();

    let waiting = Pending(&app.pending);
    if app.pending.fetch_add(1, Ordering::Relaxed) >= MAX_PENDING {
        return; // too many connections waiting to say hello
    }
    // a fresh nonce per connection: a password proof can't be replayed on another
    let nonce = auth::nonce();
    if !matches!(
        timeout(WRITE_TIMEOUT, sink.send(Message::Text(app.hub.hi(&nonce)))).await,
        Ok(Ok(()))
    ) {
        return;
    }
    let mut hello = match timeout(HELLO_TIMEOUT, async {
        while let Some(Ok(msg)) = stream.next().await {
            match msg {
                Message::Text(t) => return ClientMsg::parse(&t),
                Message::Binary(b) => return std::str::from_utf8(&b).ok().and_then(ClientMsg::parse),
                Message::Close(_) => return None,
                _ => {}
            }
        }
        None
    })
    .await
    {
        Ok(Some(ClientMsg::Hello(h))) => *h,
        _ => return,
    };
    hello.server_nonce = nonce;
    hello.client = Some(client);
    drop(waiting);

    let (outlet, mut outbox) = Outlet::new();
    let kill = outlet.kill.clone();
    let session = match app.hub.join(&hello, outlet, now_ms()) {
        Ok(s) => s,
        Err(e) => {
            let msg = e.message();
            let _ = timeout(WRITE_TIMEOUT, async {
                let _ = sink.send(Message::Text(msg)).await;
                let _ = sink.close().await;
            })
            .await;
            return;
        }
    };

    let mut left = false;
    // a burst of three seconds' worth, then the rate; faster is closed
    let rate = f64::from(app.hub.limits().messages);
    let burst = rate * 3.0;
    let (mut allowance, mut refilled) = (burst, Instant::now());
    let idle = sleep(READ_IDLE);
    tokio::pin!(idle);
    loop {
        tokio::select! {
            biased;
            _ = kill.notified() => break,
            out = outbox.recv() => match out {
                Some(first) => {
                    let write = async {
                        sink.feed(Message::Text(first)).await?;
                        for _ in 0..BATCH {
                            match outbox.try_recv() {
                                Ok(more) => sink.feed(Message::Text(more)).await?,
                                Err(_) => break,
                            }
                        }
                        sink.flush().await
                    };
                    if !matches!(timeout(WRITE_TIMEOUT, write).await, Ok(Ok(()))) {
                        break;
                    }
                }
                None => break,
            },
            incoming = stream.next() => {
                // arrival time, for the clock check's answer
                let received = clock::now_precise();
                let t = Instant::now();
                allowance = (allowance + t.duration_since(refilled).as_secs_f64() * rate).min(burst) - 1.0;
                refilled = t;
                if rate > 0.0 && allowance < 0.0 {
                    warn!("a client sent messages faster than allowed: disconnected");
                    break;
                }
                let parsed = match incoming {
                    Some(Ok(Message::Text(t))) => ClientMsg::parse(&t),
                    Some(Ok(Message::Binary(b))) => std::str::from_utf8(&b).ok().and_then(ClientMsg::parse),
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    _ => break, // close, error or end of stream
                };
                idle.as_mut().reset(Instant::now() + READ_IDLE);
                let Some(msg) = parsed else { continue };
                // clock checks are answered at once, stamped as they're sent
                if let Some(c) = msg.clock_check() {
                    let answer = pong(c, received, clock::now_precise());
                    if !matches!(timeout(WRITE_TIMEOUT, sink.send(Message::Text(answer.into()))).await, Ok(Ok(()))) {
                        break;
                    }
                }
                left = matches!(msg, ClientMsg::Bye(_));
                app.hub.handle(&session, msg, now_ms());
                if left {
                    break;
                }
            }
            _ = &mut idle => break,
        }
    }
    if !left {
        app.hub.disconnected(&session, now_ms());
    }
    let _ = timeout(Duration::from_secs(1), sink.close()).await;
}

/// `:47801` means every interface (IPv6 first).
pub fn listen_candidates(listen: &str) -> Vec<String> {
    match listen.strip_prefix(':') {
        Some(port) => vec![format!("[::]:{port}"), format!("0.0.0.0:{port}")],
        None => vec![listen.to_string()],
    }
}

pub async fn bind(listen: &str) -> std::io::Result<TcpListener> {
    let mut last = None;
    for addr in listen_candidates(listen) {
        match TcpListener::bind(&addr).await {
            Ok(l) => return Ok(l),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no listen address")))
}

/// Logs and returns once SIGINT or SIGTERM arrives.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
    info!("shutting down");
}

/// For the container HEALTHCHECK: asks the local server for `/health`.
pub fn healthcheck(listen: &str) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};

    let (host, port) = listen.rsplit_once(':').ok_or("bad listen address")?;
    let host = match host.trim_start_matches('[').trim_end_matches(']') {
        "" | "0.0.0.0" | "::" => "127.0.0.1",
        h => h,
    };
    let target = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let addr = target
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .next()
        .ok_or("listen address did not resolve")?;
    let t = Duration::from_secs(3);
    let mut c = TcpStream::connect_timeout(&addr, t).map_err(|e| format!("{addr}: {e}"))?;
    c.set_read_timeout(Some(t)).map_err(|e| e.to_string())?;
    c.set_write_timeout(Some(t)).map_err(|e| e.to_string())?;
    c.write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .map_err(|e| e.to_string())?;
    let mut buf = [0u8; 64];
    let n = c.read(&mut buf).map_err(|e| e.to_string())?;
    let line = String::from_utf8_lossy(&buf[..n]);
    if line.starts_with("HTTP/1.") && line.split_whitespace().nth(1) == Some("200") {
        Ok(())
    } else {
        Err(format!("unexpected answer: {}", line.lines().next().unwrap_or("")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listen_addresses() {
        assert_eq!(listen_candidates(":47801"), ["[::]:47801", "0.0.0.0:47801"]);
        assert_eq!(listen_candidates("127.0.0.1:1"), ["127.0.0.1:1"]);
    }

    #[test]
    fn trusted_proxy_lists() {
        let default = parse_trusted_proxies(DEFAULT_TRUSTED_PROXIES).unwrap();
        assert_eq!(default.len(), 8);
        assert_eq!(parse_trusted_proxies(" none ").unwrap(), vec![]);
        assert_eq!(
            parse_trusted_proxies("192.168.1.5, fd00::/8").unwrap(),
            ["192.168.1.5/32".parse::<IpNet>().unwrap(), "fd00::/8".parse().unwrap()]
        );
        assert!(parse_trusted_proxies("10.0.0.0/33").is_err());
        assert!(parse_trusted_proxies("proxy.lan").is_err());
    }

    #[test]
    fn client_addresses_for_the_limits() {
        let app = |proxies: &str| App {
            hub: Hub::new(None),
            origins: vec![],
            pending: AtomicUsize::new(0),
            trusted_proxies: parse_trusted_proxies(proxies).unwrap(),
            address_key: [7; 32],
        };
        let default = app(DEFAULT_TRUSTED_PROXIES);
        let headers = |xff: &str| {
            let mut h = HeaderMap::new();
            h.insert("x-forwarded-for", xff.parse().unwrap());
            h
        };
        let hash = |a: &App, peer: &str, xff: Option<&str>| {
            a.client_hash(peer.parse().unwrap(), &xff.map(headers).unwrap_or_default())
        };
        let direct = |ip: &str| hash(&default, &format!("{ip}:1"), None);

        // a client can write anything first; the proxy appends what it saw
        let xff = Some("1.2.3.4, 203.0.113.9");
        assert_eq!(hash(&default, "127.0.0.1:5000", xff), direct("203.0.113.9"));
        assert_eq!(
            hash(&default, "10.42.0.7:5000", xff),
            direct("203.0.113.9"),
            "a k3s ingress"
        );
        assert_eq!(hash(&default, "[::1]:5000", xff), direct("203.0.113.9"));
        assert_eq!(hash(&default, "[::ffff:127.0.0.1]:5000", xff), direct("203.0.113.9"));
        // anyone else's header is ignored
        assert_eq!(hash(&default, "198.51.100.1:5000", xff), direct("198.51.100.1"));
        assert_eq!(
            hash(&default, "10.0.0.1:5000", xff),
            direct("10.0.0.1"),
            "the LAN isn't trusted"
        );
        assert_eq!(hash(&app("none"), "127.0.0.1:5000", xff), direct("127.0.0.1"));
        // past a chain of trusted proxies to the first address that isn't one
        let chained = Some("6.6.6.6, 203.0.113.9, 172.17.0.2");
        assert_eq!(hash(&default, "127.0.0.1:5000", chained), direct("203.0.113.9"));
        // all trusted: the leftmost; garbage stops at the last good one
        assert_eq!(
            hash(&default, "127.0.0.1:5000", Some("172.17.0.2")),
            direct("172.17.0.2")
        );
        assert_eq!(
            hash(&default, "127.0.0.1:5000", Some("junk, 172.17.0.2")),
            direct("172.17.0.2")
        );
        assert_eq!(
            hash(&default, "127.0.0.1:5000", None),
            direct("127.0.0.1"),
            "no header: the peer"
        );
        // hashed with a key of this run only
        let mut other = app(DEFAULT_TRUSTED_PROXIES);
        other.address_key = [8; 32];
        assert_ne!(hash(&other, "198.51.100.1:1", None), direct("198.51.100.1"));
    }

    #[test]
    fn origins() {
        let app = App {
            hub: Hub::new(None),
            origins: vec!["https://web.stremio.com".into()],
            pending: AtomicUsize::new(0),
            trusted_proxies: vec![],
            address_key: [0; 32],
        };
        assert!(app.origin_ok(None));
        assert!(app.origin_ok(Some("https://WEB.stremio.com")));
        assert!(!app.origin_ok(Some("https://evil.example")));
    }
}
