// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hub tests, by topic. Times are server ms passed in by hand, so every test is deterministic.

mod host;
mod messages;
mod presence;
mod restart;
mod rooms;
mod rules;
mod timing;
mod views;

use serde_json::Value;
use tokio::sync::mpsc;

use super::msg::{ClientMsg, Hello, HelloAuth, RoomKeys};
use super::{Hub, Outlet, Session};
use crate::auth;
use axum::extract::ws::Utf8Bytes;

/// Parses a client message, as the connection does.
pub fn msg(json: &str) -> ClientMsg {
    let json = fill(json);
    ClientMsg::parse(&json).unwrap_or_else(|| panic!("not a valid message: {json}"))
}

/// Adds the required fields a test leaves out: a new room's rules, and a status's delays (as if unmeasured).
pub fn fill(json: &str) -> String {
    let Ok(Value::Object(mut m)) = serde_json::from_str::<Value>(json) else {
        return json.to_string();
    };
    let defaults = match m.get("t").and_then(Value::as_str) {
        Some("hello") if m.get("create") == Some(&Value::Bool(true)) => serde_json::json!({
            "mode": "shared", "pauseWhen": "anyone", "wait": "off", "maxDiff": 0,
            "catchupAt": 0.75, "aheadAt": 0.25, "rememberHost": false, "size": 24, "guard": true,
        }),
        Some("status") => serde_json::json!({
            "key": "", "inPlayer": false, "paused": false, "buf": false, "pos": 0, "dur": 0, "d": 60, "sl": 0, "pl": 0, "hl": 0,
        }),
        _ => return json.to_string(),
    };
    for (k, v) in defaults.as_object().unwrap() {
        m.entry(k.clone()).or_insert_with(|| v.clone());
    }
    Value::Object(m).to_string()
}

thread_local! {
    /// Room codes the tests made, by tag: only clients know codes.
    static CODES: std::cell::RefCell<std::collections::HashMap<String, String>> = Default::default();
}

pub const TEST_NONCE: &str = "test-server-nonce";

/// A room code as the plugin makes it.
pub fn new_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let mut b = [0u8; 16];
    rand::fill(&mut b);
    b.iter()
        .map(|x| ALPHABET[*x as usize % ALPHABET.len()] as char)
        .collect()
}

/// Parses a hello and, like the plugin, adds a new room's keys or the proof of a known room's code.
pub fn hello(json: &str) -> Hello {
    let mut h = match msg(json) {
        ClientMsg::Hello(h) => *h,
        other => panic!("not a hello: {other:?}"),
    };
    if h.server_nonce.is_empty() {
        h.server_nonce = TEST_NONCE.into();
    }
    if h.create && h.room_keys.is_none() {
        let code = new_code();
        let s = auth::room_secrets(&code);
        h.room_keys = Some(RoomKeys {
            tag: auth::encode(&s.tag),
            stored: auth::encode(&s.stored_key),
            server: auth::encode(&s.server_key),
        });
        CODES.with(|c| c.borrow_mut().insert(auth::encode(&s.tag), code));
    } else if !h.create
        && h.room_auth.is_none()
        && let Some(code) = CODES.with(|c| c.borrow().get(&h.room).cloned())
    {
        h.room_auth = Some(room_proof(&code, &h.server_nonce, "test-client-nonce"));
    }
    h
}

/// A proof of `code` on the connection with this nonce.
pub fn room_proof(code: &str, server_nonce: &str, client_nonce: &str) -> HelloAuth {
    let s = auth::room_secrets(code);
    let am = auth::room_auth_message(&s.tag, client_nonce, server_nonce);
    HelloAuth {
        nonce: client_nonce.into(),
        proof: auth::encode(&auth::client_proof(&s.client_key, &am)),
    }
}

/// Everything sent to a member since the last drain.
pub fn drain(rx: &mut mpsc::Receiver<Utf8Bytes>) -> Vec<Value> {
    let mut v = vec![];
    while let Ok(b) = rx.try_recv() {
        v.push(serde_json::from_str(b.as_str()).unwrap());
    }
    v
}

/// The last message of kind `t`, or null.
pub fn last_of(msgs: &[Value], t: &str) -> Value {
    msgs.iter().rev().find(|m| m["t"] == t).cloned().unwrap_or(Value::Null)
}

/// The last room view received: on its own, or carried by a state message.
pub fn last_room(msgs: &[Value]) -> Value {
    msgs.iter()
        .rev()
        .find_map(|m| match m["t"].as_str() {
            Some("room") => Some(m.clone()),
            Some("state") if m.get("room").is_some() => Some(m["room"].clone()),
            _ => None,
        })
        .unwrap_or(Value::Null)
}

pub fn no_state(msgs: &[Value]) -> bool {
    msgs.iter().all(|m| m["t"] != "state")
}

pub fn join(hub: &Hub, json: &str, now: i64) -> (Session, mpsc::Receiver<Utf8Bytes>) {
    let (o, r) = Outlet::new();
    (hub.join(&hello(json), o, now).unwrap(), r)
}

/// Presses get an id when the test leaves it out.
pub fn send(hub: &Hub, who: &Session, json: &str, now: i64) {
    let press = ["play", "pause", "seek", "rate"]
        .iter()
        .any(|t| json.contains(&format!(r#""t":"{t}""#)));
    if press && !json.contains(r#""ref""#) {
        hub.handle(who, msg(&json.replacen('{', r#"{"ref":"p1","#, 1)), now);
    } else {
        hub.handle(who, msg(json), now);
    }
}

/// The host plays "tt1" from 10 s (at 1000 ms) and a guest, Gus, watches along.
pub fn watching_room(rule: &str) -> (Hub, Session, Session, mpsc::Receiver<Utf8Bytes>) {
    let hub = Hub::new(None);
    let (host, _) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"create":true,"id":"hhhhhhhh","pauseWhen":"{rule}"}}"#),
        0,
    );
    let (guest, rg) = join(
        &hub,
        &format!(
            r#"{{"t":"hello","v":5,"room":"{}","id":"gggggggg","name":"Gus"}}"#,
            host.code
        ),
        0,
    );
    send(
        &hub,
        &host,
        r#"{"t":"media","key":"tt1","pos":10,"paused":false,"at":1000}"#,
        1000,
    );
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":10,"at":1000}"#,
        1000,
    );
    (hub, host, guest, rg)
}

/// A status from someone on "tt1".
pub fn status_at(hub: &Hub, who: &Session, pos: f64, paused: bool, rdy: Option<i64>, now: i64) {
    let rdy = rdy.map_or(String::new(), |r| format!(r#","rdy":{r}"#));
    send(
        hub,
        who,
        &format!(r#"{{"t":"status","key":"tt1","inPlayer":true,"pos":{pos},"paused":{paused},"at":{now}{rdy}}}"#),
        now,
    );
}

/// Start lead with two members who haven't reported a delay: 60 ms + 30 ms margin.
pub const DEFAULT_LEAD: i64 = 90;
