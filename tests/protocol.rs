// SPDX-License-Identifier: AGPL-3.0-or-later
//! Drives a real server over WebSocket the way the plugin does.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use stremiosync_server::hub::{PROTO_VERSION, now_ms};
use stremiosync_server::{Config, Verifier, auth, serve};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest, http::HeaderValue};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Test servers with a password use "pw" (few iterations, to keep the tests quick).
const PASSWORD: &str = "pw";
const ITER: u32 = 1000;

async fn start(password: &str) -> String {
    start_with(password, stremiosync_server::DEFAULT_TRUSTED_PROXIES).await
}

async fn start_with(password: &str, trusted_proxies: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let config = Config {
        password: (!password.is_empty()).then(|| Verifier::new(password, b"protocol-salt-01", ITER).unwrap()),
        limits: Default::default(),
        state_file: None,
        trusted_proxies: stremiosync_server::parse_trusted_proxies(trusted_proxies).unwrap(),
        extra_origins: vec![],
        invite: Default::default(),
        log_summary: None,
    };
    tokio::spawn(serve(listener, config, std::future::pending()));
    addr
}

async fn connect(addr: &str, origin: &str) -> Result<Ws, tokio_tungstenite::tungstenite::Error> {
    let mut req = format!("ws://{addr}/ws").into_client_request().unwrap();
    req.headers_mut()
        .insert("Origin", HeaderValue::from_str(origin).unwrap());
    connect_async(req).await.map(|(ws, _)| ws)
}

async fn send(ws: &mut Ws, v: Value) {
    ws.send(Message::Text(fill(v).to_string().into())).await.unwrap();
}

/// Adds the required fields a test leaves out: a new room's rules, and a status's delays (as if unmeasured).
fn fill(mut v: Value) -> Value {
    let defaults = match v["t"].as_str() {
        Some("hello") if v["create"] == true => json!({
            "mode": "shared", "pauseWhen": "anyone", "wait": "off", "maxDiff": 0,
            "catchupAt": 0.75, "aheadAt": 0.25, "rememberHost": false, "size": 24, "guard": true,
        }),
        Some("status") => json!({
            "key": "", "inPlayer": false, "paused": false, "buf": false, "pos": 0, "dur": 0,
            "d": 60, "sl": 0, "pl": 0, "hl": 0,
        }),
        _ => return v,
    };
    let m = v.as_object_mut().unwrap();
    for (k, d) in defaults.as_object().unwrap() {
        m.entry(k.clone()).or_insert_with(|| d.clone());
    }
    v
}

/// The next message matching `pred`, skipping others.
async fn expect_where(ws: &mut Ws, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
    timeout(Duration::from_secs(3), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(s))) => {
                    let v: Value = serde_json::from_str(&s).unwrap();
                    if pred(&v) {
                        return v;
                    }
                }
                Some(Ok(_)) => {}
                other => panic!("connection ended waiting for {what}: {other:?}"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// The next message of kind `t`.
async fn expect(ws: &mut Ws, t: &str) -> Value {
    expect_where(ws, t, |v| v["t"] == t).await
}

/// The next state message with this action.
async fn expect_state(ws: &mut Ws, action: &str) -> Value {
    expect_where(ws, action, |v| v["t"] == "state" && v["action"] == action).await
}

/// The next room view (on its own or carried by a state message).
async fn expect_room(ws: &mut Ws) -> Value {
    let v = expect_where(ws, "a room view", |v| {
        v["t"] == "room" || (v["t"] == "state" && v.get("room").is_some())
    })
    .await;
    if v["t"] == "room" { v } else { v["room"].clone() }
}

/// Room codes the tests made, by tag: as with the plugin, the server never sees them.
static CODES: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

fn code_of(tag: &str) -> Option<String> {
    CODES
        .lock()
        .unwrap()
        .iter()
        .find(|(t, _)| t == tag)
        .map(|(_, c)| c.clone())
}

/// A new room's tag and keys, from a code only this client knows.
fn room_keys() -> Value {
    let mut b = [0u8; 16];
    rand::fill(&mut b);
    let code: String = b
        .iter()
        .map(|x| b"ABCDEFGHJKMNPQRSTUVWXYZ23456789"[*x as usize % 31] as char)
        .collect();
    let s = auth::room_secrets(&code);
    CODES.lock().unwrap().push((auth::encode(&s.tag), code));
    json!({"tag": auth::encode(&s.tag), "stored": auth::encode(&s.stored_key), "server": auth::encode(&s.server_key)})
}

/// Proof of a room's code on this connection, and the signature to expect back.
fn prove_room(hi: &Value, code: &str, client_nonce: &str) -> (Value, String) {
    let s = auth::room_secrets(code);
    let am = auth::room_auth_message(&s.tag, client_nonce, hi["nonce"].as_str().unwrap());
    (
        json!({"nonce": client_nonce, "proof": auth::encode(&auth::client_proof(&s.client_key, &am))}),
        auth::encode(&auth::server_signature(&s.server_key, &am)),
    )
}

/// The plugin's side of the login: the hello's `auth`, and the signature to expect back.
fn prove(hi: &Value, password: &str, client_nonce: &str) -> (Value, String) {
    let a = &hi["auth"];
    let salt = auth::decode(a["salt"].as_str().unwrap()).unwrap();
    let iter = a["iter"].as_u64().unwrap() as u32;
    let salted = auth::salted_password(&auth::prepare(password).unwrap(), &salt, iter);
    let am = auth::auth_message(
        auth::SERVER_USER,
        client_nonce,
        hi["nonce"].as_str().unwrap(),
        &salt,
        iter,
    );
    let proof = auth::client_proof(&auth::client_key(&salted), &am);
    let sig = auth::server_signature(&auth::server_key(&salted), &am);
    (
        json!({"nonce": client_nonce, "proof": auth::encode(&proof)}),
        auth::encode(&sig),
    )
}

/// Connects and reads the server's `hi`.
async fn open(addr: &str) -> (Ws, Value) {
    let mut ws = connect(addr, "https://web.stremio.com").await.unwrap();
    let hi = expect(&mut ws, "hi").await;
    (ws, hi)
}

/// Joins as the plugin does: the password and the room's code proven, the server's proofs checked.
async fn hello(addr: &str, mut v: Value) -> (Ws, Value) {
    let (mut ws, hi) = open(addr).await;
    let mut sig = None;
    if hi.get("auth").is_some() {
        let (a, s) = prove(&hi, PASSWORD, "client-nonce-01");
        v["auth"] = a;
        sig = Some(s);
    }
    let mut room_sig = None;
    if v["create"] == true {
        v["roomKeys"] = room_keys();
    } else if let Some(code) = v["room"].as_str().and_then(code_of) {
        let (a, s) = prove_room(&hi, &code, "client-nonce-02");
        v["roomAuth"] = a;
        room_sig = Some(s);
    }
    send(&mut ws, v).await;
    let welcome = expect(&mut ws, "welcome").await;
    assert_eq!(
        welcome.get("serverSig").and_then(Value::as_str),
        sig.as_deref(),
        "the server's proof"
    );
    assert_eq!(
        welcome.get("roomSig").and_then(Value::as_str),
        room_sig.as_deref(),
        "the room proof"
    );
    (ws, welcome)
}

fn now() -> f64 {
    now_ms() as f64
}

#[tokio::test]
async fn http_endpoints() {
    let addr = start("").await;
    let mut s = TcpStream::connect(&addr).await.unwrap();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    s.write_all(b"GET /health HTTP/1.0\r\n\r\n").await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    assert!(out.starts_with("HTTP/1.0 200"), "{out}");
    assert!(
        out.to_ascii_lowercase().contains("access-control-allow-origin: *"),
        "{out}"
    );
    let body: Value = serde_json::from_str(out.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["app"], "stremiosync");
    assert_eq!(body["password"], false);
    assert_eq!(body["rooms"], 0);

    let listen = addr.clone();
    let ok = tokio::task::spawn_blocking(move || stremiosync_server::healthcheck(&listen))
        .await
        .unwrap();
    assert_eq!(ok, Ok(()));
}

#[tokio::test]
async fn foreign_origin_rejected() {
    let addr = start("").await;
    let err = connect(&addr, "https://evil.example").await.unwrap_err();
    assert!(err.to_string().contains("403"), "{err}");
}

#[tokio::test]
async fn hi_comes_first_and_says_whether_a_password_is_needed() {
    let (_ws, hi) = open(&start("").await).await;
    assert_eq!(hi.as_object().unwrap().len(), 3, "t, v and nonce only: {hi}");
    assert_eq!(hi["v"], PROTO_VERSION);
    let addr = start("pw").await;
    let (_ws, hi) = open(&addr).await;
    assert_eq!(hi["auth"]["iter"], ITER);
    assert_eq!(
        auth::decode(hi["auth"]["salt"].as_str().unwrap()).unwrap(),
        b"protocol-salt-01"
    );
    // a fresh nonce on every connection
    let (_ws2, hi2) = open(&addr).await;
    assert_ne!(hi["nonce"], hi2["nonce"]);
    assert!(auth::decode(hi["nonce"].as_str().unwrap()).unwrap().len() >= 16);
    // and /health says so too
    let mut s = TcpStream::connect(&addr).await.unwrap();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    s.write_all(b"GET /health HTTP/1.0\r\n\r\n").await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    let body: Value = serde_json::from_str(out.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["password"], true);
}

#[tokio::test]
async fn join_errors() {
    let addr = start("pw").await;
    // no proof: told a password is needed
    let (mut ws, _) = open(&addr).await;
    send(&mut ws, json!({"t":"hello","v":5,"create":true})).await;
    assert_eq!(expect(&mut ws, "error").await["code"], "password");
    // a wrong password
    let (mut ws, hi) = open(&addr).await;
    send(
        &mut ws,
        json!({"t":"hello","v":5,"create":true,"auth":prove(&hi, "nope", "client-nonce-01").0}),
    )
    .await;
    assert_eq!(expect(&mut ws, "error").await["code"], "password");
    // a right proof from another connection, replayed
    let (_old, old_hi) = open(&addr).await;
    let (mut ws, _) = open(&addr).await;
    send(
        &mut ws,
        json!({"t":"hello","v":5,"create":true,"auth":prove(&old_hi, "pw", "client-nonce-01").0}),
    )
    .await;
    assert_eq!(expect(&mut ws, "error").await["code"], "password");
    // the right password, but no such room: what the plugin's settings check expects
    let (mut ws, hi) = open(&addr).await;
    send(
        &mut ws,
        json!({"t":"hello","v":5,"room":"","auth":prove(&hi, "pw", "client-nonce-01").0}),
    )
    .await;
    assert_eq!(expect(&mut ws, "error").await["code"], "noroom");
    // another protocol version is told so before anything else
    let (mut ws, _) = open(&addr).await;
    send(&mut ws, json!({"t":"hello","v":2,"create":true})).await;
    assert_eq!(expect(&mut ws, "error").await["code"], "version");
}

#[tokio::test]
async fn a_sniffed_join_gets_nobody_in() {
    let addr = start("").await;
    let (_host, w) = hello(&addr, json!({"t":"hello","v":5,"id":"host-0001","create":true})).await;
    let tag = w["room"].as_str().unwrap();
    let code = code_of(tag).unwrap();
    assert!(!w.to_string().contains(&code), "the server never says the code");
    // what someone watching a guest join would see: the tag and a proof for that connection
    let (mut guest, hi) = open(&addr).await;
    let seen =
        json!({"t":"hello","v":5,"id":"guest-0001","room":tag,"roomAuth":prove_room(&hi, &code, "client-nonce-03").0});
    assert!(!seen.to_string().contains(&code), "nor does the client");
    send(&mut guest, seen.clone()).await;
    expect(&mut guest, "welcome").await;
    // replayed on another connection, with another id: no
    let (mut thief, _) = open(&addr).await;
    let mut replay = seen;
    replay["id"] = json!("thief-0001");
    send(&mut thief, replay).await;
    assert_eq!(expect(&mut thief, "error").await["code"], "noroom");
}

#[tokio::test]
async fn behind_a_proxy_each_viewer_has_their_own_guess_limit() {
    let addr = start("").await;
    let (_host, w) = hello(&addr, json!({"t":"hello","v":5,"id":"host-0001","create":true})).await;
    let tag = w["room"].as_str().unwrap().to_string();
    let code = code_of(&tag).unwrap();
    // as a proxy forwards them: whatever a client wrote, then the address the proxy saw
    let via = |seen: &str| {
        let mut req = format!("ws://{addr}/ws").into_client_request().unwrap();
        req.headers_mut()
            .insert("Origin", HeaderValue::from_static("https://web.stremio.com"));
        req.headers_mut().insert(
            "X-Forwarded-For",
            HeaderValue::from_str(&format!("1.1.1.1, {seen}")).unwrap(),
        );
        req
    };
    let join = |seen: &'static str, tag: String, code: Option<String>| {
        let req = via(seen);
        async move {
            let (mut ws, _) = connect_async(req).await.unwrap();
            let hi = expect(&mut ws, "hi").await;
            let mut v = json!({"t":"hello","v":5,"room":tag});
            if let Some(c) = code {
                v["roomAuth"] = prove_room(&hi, &c, "client-nonce-04").0;
            }
            send(&mut ws, v).await;
            expect_where(&mut ws, "an answer", |v| v["t"] == "welcome" || v["t"] == "error").await
        }
    };
    for i in 0..20 {
        let e = join("203.0.113.1", format!("wrong-tag-{i}"), None).await;
        assert_eq!(e["code"], "noroom");
    }
    let held = join("203.0.113.1", tag.clone(), Some(code.clone())).await;
    assert_eq!(held["code"], "busy", "that viewer is held up, even with the right code");
    let other = join("203.0.113.2", tag, Some(code)).await;
    assert_eq!(other["t"], "welcome", "another viewer behind the same proxy isn't");
}

#[tokio::test]
async fn create_join_and_sync() {
    let addr = start("pw").await;
    let (mut host, w) = hello(
        &addr,
        json!({"t":"hello","v":5,"name":"Host","id":"host-0001","create":true,"mode":"host"}),
    )
    .await;
    let code = w["room"].as_str().unwrap().to_string();
    let host_id = w["you"].clone();
    assert_eq!(w["v"], PROTO_VERSION);
    let sync = expect_state(&mut host, "sync").await;
    assert_eq!(sync["room"]["hostId"], host_id);
    assert_eq!(sync["room"]["mode"], "host");

    let (mut guest, gw) = hello(
        &addr,
        json!({"t":"hello","v":5,"name":"Guest","id":"guest-001","room":code}),
    )
    .await;
    assert_eq!(gw["room"], code.as_str());
    assert_eq!(expect_room(&mut host).await["members"].as_array().unwrap().len(), 2);

    // host-only: the guest is denied and reverted
    send(&mut guest, json!({"t":"seek","pos":10,"ref":"g1"})).await;
    expect(&mut guest, "denied").await;
    expect_state(&mut guest, "revert").await;

    // the host's play reaches the guest
    send(
        &mut host,
        json!({"t":"play","pos":42.5,"at":now() - 0.5,"rate":1,"ref":"h1"}),
    )
    .await;
    let st = expect_state(&mut guest, "play").await;
    assert_eq!(st["by"], "Host");
    assert_eq!(st["state"]["pos"], 42.5);
    assert_eq!(st["state"]["paused"], false);

    // shared mode lets the guest control
    send(&mut host, json!({"t":"mode","mode":"shared"})).await;
    assert_eq!(expect_room(&mut guest).await["mode"], "shared");
    send(&mut guest, json!({"t":"pause","pos":50,"ref":"g2"})).await;
    let st = expect_state(&mut host, "pause").await;
    assert_eq!(st["by"], "Guest");
    assert_eq!(st["byId"], gw["you"], "names aren't unique, so the id says who");
    assert_eq!(st["ref"], "g2", "the press's id comes back with it");
    assert_eq!(st["state"]["seq"], 2);
}

#[tokio::test]
async fn clock_checks_are_answered_at_once_with_the_servers_times() {
    let addr = start("").await;
    let (mut ws, _) = hello(&addr, json!({"t":"hello","v":5,"id":"clock-001","create":true})).await;
    for kind in ["ping", "status"] {
        let before = now();
        send(&mut ws, json!({"t":kind,"c":12.5})).await;
        let p = expect(&mut ws, "pong").await;
        let after = now() + 1.0;
        assert_eq!(p["c"], 12.5, "{kind}");
        let (r, s) = (p["r"].as_f64().unwrap(), p["s"].as_f64().unwrap());
        assert!(
            before <= r && r <= s && s <= after,
            "{kind}: {before} <= {r} <= {s} <= {after}"
        );
    }
    // a status without a clock check gets no answer, and doesn't disturb the next one
    send(&mut ws, json!({"t":"status","key":""})).await;
    send(&mut ws, json!({"t":"ping","c":1})).await;
    assert_eq!(expect(&mut ws, "pong").await["c"], 1.0);
}

#[tokio::test]
async fn a_reconnect_keeps_the_slot_and_bye_leaves_at_once() {
    let addr = start("").await;
    let (mut host, w) = hello(
        &addr,
        json!({"t":"hello","v":5,"name":"H","id":"secret-host","create":true}),
    )
    .await;
    let code = w["room"].as_str().unwrap().to_string();
    let host_id = w["you"].as_str().unwrap().to_string();

    // a guest who copies the host's public id gets their own slot
    let (mut imp, iw) = hello(&addr, json!({"t":"hello","v":5,"name":"I","id":host_id,"room":code})).await;
    assert_ne!(iw["you"], host_id.as_str());
    assert_eq!(expect_room(&mut host).await["hostId"], host_id.as_str());

    // the real host reconnecting with its secret takes over its slot; the old socket closes
    let (_host2, w2) = hello(
        &addr,
        json!({"t":"hello","v":5,"name":"H","id":"secret-host","room":code}),
    )
    .await;
    assert_eq!(w2["you"], host_id.as_str());
    let closed = timeout(Duration::from_secs(3), async {
        loop {
            match host.next().await {
                Some(Ok(Message::Text(_))) => continue,
                _ => return,
            }
        }
    })
    .await;
    assert!(closed.is_ok(), "old connection was not closed");

    // leaving on purpose: gone from the room at once
    send(&mut imp, json!({"t":"bye"})).await;
    let (mut watcher, _) = hello(
        &addr,
        json!({"t":"hello","v":5,"name":"W","id":"watcher-01","room":code}),
    )
    .await;
    let view = expect_room(&mut watcher).await;
    let names: Vec<&str> = view["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert!(!names.contains(&"I"), "{names:?}");
}

#[tokio::test]
async fn max_time_difference_over_the_wire() {
    let addr = start("").await;
    let (mut host, w) = hello(
        &addr,
        json!({"t":"hello","v":5,"name":"H","id":"host-maxdiff","create":true,"maxDiff":5,"catchupAt":2}),
    )
    .await;
    let code = w["room"].as_str().unwrap().to_string();
    let room = expect_room(&mut host).await;
    assert_eq!(
        (room["maxDiff"].as_f64(), room["catchupAt"].as_f64()),
        (Some(5.0), Some(2.0))
    );
    let (mut guest, _) = hello(
        &addr,
        json!({"t":"hello","v":5,"name":"G","id":"guest-maxdiff","room":code}),
    )
    .await;
    send(
        &mut host,
        json!({"t":"media","key":"tt1","title":"T","pos":100,"paused":false,"at":now()}),
    )
    .await;
    expect_state(&mut guest, "media").await;
    // statuses right after a change aren't judged: wait, then report 8 s behind
    for _ in 0..2 {
        tokio::time::sleep(Duration::from_millis(900)).await;
        send(
            &mut host,
            json!({"t":"status","key":"tt1","inPlayer":true,"pos":100,"at":now()}),
        )
        .await;
        send(
            &mut guest,
            json!({"t":"status","key":"tt1","inPlayer":true,"pos":100,"at":now()}),
        )
        .await;
    }
    send(
        &mut guest,
        json!({"t":"status","key":"tt1","inPlayer":true,"pos":93.7,"at":now()}),
    )
    .await;
    let st = expect_state(&mut host, "catchup").await;
    assert_eq!(st["state"]["paused"], true);
    assert_eq!(st["state"]["catchup"], true);
    assert_eq!(st["waiting"].as_array().unwrap().len(), 1);
    let (seq, pos) = (st["state"]["seq"].clone(), st["state"]["pos"].as_f64().unwrap());
    // the guest catches up to the held spot: everyone plays on from there, starting together
    send(
        &mut guest,
        json!({"t":"status","key":"tt1","inPlayer":true,"pos":pos,"paused":true,"rdy":seq,"at":now()}),
    )
    .await;
    let st = expect_state(&mut host, "resume").await;
    assert_eq!(st["state"]["paused"], false);
    assert_eq!(st["state"]["pos"].as_f64().unwrap(), pos);
    assert!(
        st["state"]["at"].as_i64().unwrap() > st["srv"].as_i64().unwrap(),
        "a scheduled start"
    );
}

#[tokio::test]
async fn a_flood_of_messages_closes_the_connection_but_normal_traffic_does_not() {
    let addr = start("").await;
    let (mut calm, _) = hello(
        &addr,
        json!({"t":"hello","v":5,"name":"C","id":"calm-0001","create":true}),
    )
    .await;
    // a status a second and a burst of clock checks: well within the limit
    for i in 0..8 {
        send(&mut calm, json!({"t":"ping","c":i as f64})).await;
    }
    for _ in 0..3 {
        send(&mut calm, json!({"t":"status","key":"","at":now()})).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    expect(&mut calm, "pong").await;

    let (mut flood, _) = hello(
        &addr,
        json!({"t":"hello","v":5,"name":"F","id":"flood-001","create":true}),
    )
    .await;
    for _ in 0..200 {
        if flood
            .send(Message::Text(
                json!({"t":"status","key":"","at":now()}).to_string().into(),
            ))
            .await
            .is_err()
        {
            break;
        }
    }
    let closed = timeout(Duration::from_secs(3), async {
        loop {
            match flood.next().await {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return true,
                _ => {}
            }
        }
    })
    .await;
    assert_eq!(closed, Ok(true), "the flooding connection is closed");
    // the calm one is still there
    send(&mut calm, json!({"t":"ping","c":99.0})).await;
    expect(&mut calm, "pong").await;
}

#[tokio::test]
async fn messages_up_to_64_kib_get_through_and_bigger_ones_close_the_connection() {
    let addr = start("").await;
    let (mut ws, _) = hello(
        &addr,
        json!({"t":"hello","v":5,"name":"B","id":"big-00001","create":true}),
    )
    .await;
    // unknown fields are ignored: padding makes a ~60 KiB ping
    send(&mut ws, json!({"t":"ping","c":1.0,"pad":"x".repeat(60 * 1024)})).await;
    assert_eq!(expect(&mut ws, "pong").await["c"], 1.0);

    let _ = ws
        .send(Message::Text(
            json!({"t":"ping","c":2.0,"pad":"x".repeat(70 * 1024)})
                .to_string()
                .into(),
        ))
        .await;
    let closed = timeout(Duration::from_secs(3), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return true,
                _ => {}
            }
        }
    })
    .await;
    assert_eq!(closed, Ok(true));
}
