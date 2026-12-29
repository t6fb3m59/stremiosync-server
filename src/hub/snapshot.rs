// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rooms saved on shutdown: a compact binary form (postcard) of their own, so the file doesn't change with the
//! wire protocol, compressed with LZ4. Connections aren't saved: members reconnect and take back their slots.

use std::borrow::Cow;
use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::room::{Hold, Media, Member, Mode, PauseWhen, PlayState, Room, Wait};
use super::{Outlet, PROTO_VERSION};

/// "StremioSync snapshot", then the format version and the protocol version the rooms were made with.
const MAGIC: &[u8; 5] = b"SSNAP";
const VERSION: u8 = 1;

/// Saving borrows the rooms' text (no copies); loading owns it.
#[derive(Serialize, Deserialize)]
pub(super) struct Snapshot<'a> {
    pub at: i64,
    pub next_order: u64,
    pub rooms: Vec<SRoom<'a>>,
}

/// Member ids are 12 bytes (24 hex digits in the protocol).
type Id = [u8; 12];

#[derive(Serialize, Deserialize)]
pub(super) struct SRoom<'a> {
    code: Cow<'a, str>,
    stored_key: [u8; 32],
    server_key: [u8; 32],
    host: Id,
    host_mode: bool,
    pause_when: u8,
    wait: u8,
    max_diff: f64,
    catchup_at: f64,
    ahead_at: f64,
    remember_host: bool,
    size: u32,
    guard: bool,
    excused: Vec<Id>,
    hold: Option<SHold>,
    paused: bool,
    pos: f64,
    at: i64,
    rate: f64,
    seq: i64,
    held: bool,
    catchup: bool,
    key: Cow<'a, str>,
    title: Cow<'a, str>,
    src: Vec<Cow<'a, str>>,
    members: Vec<SMember<'a>>,
    empty_since: Option<i64>,
    host_gone_since: Option<i64>,
}

#[derive(Serialize, Deserialize)]
struct SHold {
    waiting: Vec<Id>,
    since: i64,
    catchup: bool,
    skipper: Option<Id>,
}

#[derive(Serialize, Deserialize)]
struct SMember<'a> {
    id: Id,
    name: Cow<'a, str>,
    order: u64,
    key: Cow<'a, str>,
    in_player: bool,
    paused: bool,
    buf: bool,
    drift: Option<f64>,
    /// 0-11, 12 = "default", 13 = "anonymous".
    avatar: Option<u8>,
    watching: bool,
    dur: f64,
    ready_seq: i64,
    picking: bool,
    delay: Option<f64>,
    last_press: Cow<'a, str>,
}

fn id(s: &str) -> Id {
    let mut b = [0; 12];
    let _ = hex::decode_to_slice(s, &mut b); // always valid: ids are made by public_id
    b
}

fn unid(b: &[u8]) -> String {
    hex::encode(b)
}

fn avatar_byte(a: &Option<Value>) -> Option<u8> {
    match a.as_ref()? {
        Value::String(s) if s == "default" => Some(12),
        Value::String(s) if s == "anonymous" => Some(13),
        v => v.as_u64().filter(|n| *n <= 11).map(|n| n as u8),
    }
}

fn avatar_value(b: Option<u8>) -> Option<Value> {
    match b? {
        12 => Some(json!("default")),
        13 => Some(json!("anonymous")),
        n if n <= 11 => Some(json!(n)),
        _ => None,
    }
}

pub(super) fn encode(at: i64, next_order: u64, rooms: &HashMap<String, Room>) -> Vec<u8> {
    let snap = Snapshot {
        at,
        next_order,
        rooms: rooms.values().map(save_room).collect(),
    };
    let raw = postcard::to_stdvec(&snap).expect("snapshots always encode");
    let mut out = MAGIC.to_vec();
    out.push(VERSION);
    out.push(PROTO_VERSION as u8);
    out.extend(lz4_flex::compress_prepend_size(&raw));
    out
}

pub(super) fn decode(bytes: &[u8]) -> Result<Snapshot<'static>, String> {
    let body = bytes
        .strip_prefix(MAGIC.as_slice())
        .ok_or("not a StremioSync snapshot")?;
    match body {
        [VERSION, proto, rest @ ..] if u32::from(*proto) == PROTO_VERSION => {
            let raw = lz4_flex::decompress_size_prepended(rest).map_err(|e| e.to_string())?;
            postcard::from_bytes(&raw).map_err(|e| e.to_string())
        }
        [VERSION, proto, ..] => Err(format!(
            "saved by a server speaking protocol {proto} (this one speaks {PROTO_VERSION}): its viewers couldn't rejoin"
        )),
        [v, ..] => Err(format!("snapshot format {v} (expected {VERSION})")),
        [] => Err("empty snapshot".into()),
    }
}

fn save_room(r: &Room) -> SRoom<'_> {
    SRoom {
        code: Cow::Borrowed(&r.code),
        stored_key: r.stored_key,
        server_key: r.server_key,
        host: id(&r.host),
        host_mode: r.mode == Mode::Host,
        pause_when: match r.pause_when {
            PauseWhen::Off => 0,
            PauseWhen::Host => 1,
            PauseWhen::Anyone => 2,
        },
        wait: match r.wait {
            Wait::Off => 0,
            Wait::Host => 1,
            Wait::Everyone => 2,
        },
        max_diff: r.max_diff,
        catchup_at: r.catchup_at,
        ahead_at: r.ahead_at,
        remember_host: r.remember_host,
        size: r.size,
        guard: r.guard,
        excused: r.excused.iter().map(|e| id(e)).collect(),
        hold: r.hold.as_ref().map(|h| SHold {
            waiting: h.waiting.iter().map(|w| id(w)).collect(),
            since: h.since,
            catchup: h.catchup,
            skipper: h.skipper.as_deref().map(id),
        }),
        paused: r.state.paused,
        pos: r.state.pos,
        at: r.state.at,
        rate: r.state.rate,
        seq: r.state.seq,
        held: r.state.hold,
        catchup: r.state.catchup,
        key: Cow::Borrowed(&r.media.key),
        title: Cow::Borrowed(&r.media.title),
        src: r.media.src.iter().map(|s| Cow::Borrowed(s.as_str())).collect(),
        members: r
            .members
            .values()
            .map(|m| SMember {
                id: id(&m.id),
                name: Cow::Borrowed(&m.name),
                order: m.order,
                key: Cow::Borrowed(&m.key),
                in_player: m.in_player,
                paused: m.paused,
                buf: m.buf,
                drift: m.drift,
                avatar: avatar_byte(&m.avatar),
                watching: m.watching,
                dur: m.dur,
                ready_seq: m.ready_seq,
                picking: m.picking,
                delay: m.delay,
                last_press: Cow::Borrowed(&m.last_press),
            })
            .collect(),
        empty_since: r.empty_since,
        host_gone_since: r.host_gone_since,
    }
}

/// A saved room, its members offline until they reconnect.
pub(super) fn load_room(s: SRoom, now: i64) -> Room {
    let brief = s.hold.as_ref().is_some_and(|h| h.skipper.is_some());
    Room {
        code: s.code.into_owned(),
        stored_key: s.stored_key,
        server_key: s.server_key,
        host: unid(&s.host),
        mode: if s.host_mode { Mode::Host } else { Mode::Shared },
        pause_when: match s.pause_when {
            1 => PauseWhen::Host,
            2 => PauseWhen::Anyone,
            _ => PauseWhen::Off,
        },
        wait: match s.wait {
            1 => Wait::Host,
            2 => Wait::Everyone,
            _ => Wait::Off,
        },
        max_diff: s.max_diff,
        catchup_at: s.catchup_at,
        ahead_at: s.ahead_at,
        remember_host: s.remember_host,
        size: s.size,
        guard: s.guard,
        site: None,
        excused: s.excused.iter().map(|e| unid(e)).collect(),
        hold: s.hold.map(|h| Hold {
            waiting: h.waiting.iter().map(|w| unid(w)).collect(),
            since: now, // nobody could load while the server was away
            catchup: h.catchup,
            skipper: h.skipper.as_ref().map(|s| unid(s)),
        }),
        state: PlayState {
            paused: s.paused,
            pos: s.pos,
            at: s.at,
            rate: s.rate,
            // a speed change still to come when saved has long come by the restart
            prev: None,
            seq: s.seq,
            hold: s.held,
            catchup: s.catchup,
            brief,
        },
        moved_seq: s.seq,
        media: Media {
            key: s.key.into_owned(),
            title: s.title.into_owned(),
            src: s.src.into_iter().map(Cow::into_owned).collect(),
        },
        members: s
            .members
            .into_iter()
            .map(|m| {
                let id = unid(&m.id);
                let member = Member {
                    id: id.clone(),
                    name: m.name.into_owned(),
                    order: m.order,
                    conn: 0,
                    out: Outlet::default(),
                    connected: false,
                    restored: true,
                    last_seen: now,
                    key: m.key.into_owned(),
                    in_player: m.in_player,
                    paused: m.paused,
                    buf: m.buf,
                    drift: m.drift,
                    drift_seq: -1,
                    avatar: avatar_value(m.avatar),
                    watching: m.watching,
                    dur: m.dur,
                    ready_seq: m.ready_seq,
                    picking: m.picking,
                    cant: None,
                    follow: false,
                    delay: m.delay,
                    // reported again with their next status
                    rate_lag: None,
                    start_lag: None,
                    stop_lag: None,
                    last_press: m.last_press.into_owned(),
                    viewer: None,
                };
                (id, member)
            })
            .collect(),
        dirty: true,
        last_view: None,
        empty_since: s.empty_since,
        host_gone_since: s.host_gone_since,
        restored: true,
        changed_at: now,
    }
}
