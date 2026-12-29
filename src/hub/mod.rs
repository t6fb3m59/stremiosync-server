// SPDX-License-Identifier: AGPL-3.0-or-later
//! Rooms, by code. All state is behind one mutex; nothing awaits while holding it,
//! and a member whose outbound queue fills up is disconnected.

pub mod msg;
pub mod room;
mod snapshot;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::ws::Utf8Bytes;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, mpsc};
use tracing::debug;

use crate::auth::{self, Verifier};
pub use crate::clock::now_ms;
pub use msg::Invite;
use msg::{ClientMsg, Hello, HiAuth, LimitsView, ServerMsg, encode};
pub use room::{
    Cant, HOLD_MAX_MS, HOLD_PICK_MAX_MS, HOST_GONE_DROP_MS, MAX_LEAD_MS, MAX_RATE_LEAD_MS, Media, Mode, PauseWhen,
    PlayState, Wait,
};
use room::{FINISHED_S, Member, Room};

pub const PROTO_VERSION: u32 = 5;

/// Server limits; 0 means no limit.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub rooms: usize,
    pub members: usize,
    /// Messages a second per connection, with bursts of three seconds' worth.
    pub messages: u32,
    /// Wrong passwords, and wrong room codes, a minute for the whole server, on top of the per-address limits.
    pub server_guesses: u32,
    /// Members of one room from one address; rooms can't turn this off.
    pub address_members: usize,
    /// Open connections from one address.
    pub address_connections: usize,
    /// Rooms one address may open at once, then one a minute.
    pub address_rooms: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            rooms: 10_000,
            members: 24,
            messages: 20,
            server_guesses: 0,
            address_members: GUARD_MEMBERS,
            address_connections: 64,
            address_rooms: 10,
        }
    }
}

/// A new room's size, and the most a room takes from one address when it limits them itself.
pub const DEFAULT_SIZE: u32 = 24;
pub const GUARD_MEMBERS: usize = 8;
const MAX_SIZE: f64 = 10_000.0;

/// A member silent this long is offline; a closed connection keeps its slot this long.
pub const OFFLINE_MS: i64 = 3_000;
/// A host who drops may come back within this and stay host (unless the room remembers its host).
pub const HOST_GRACE_MS: i64 = 20_000;
pub const EMPTY_ROOM_MS: i64 = 10 * 60_000;
/// After a restart, members keep their slots this long, so a slow update doesn't cost them the room.
pub const RESTORE_GRACE_MS: i64 = 60_000;
/// An older snapshot is stale: the rooms have moved on without the server.
pub const SNAPSHOT_MAX_AGE_MS: i64 = 5 * 60_000;
/// Queued messages per member before it counts as a slow consumer.
pub const OUTBOX: usize = 256;

const MAX_NAME_CHARS: usize = 24;
const MAX_KEY_BYTES: usize = 512;
const MAX_TITLE_BYTES: usize = 200;
/// Seconds (~11 days); anything larger is garbage.
const MAX_POS: f64 = 1e6;
/// Seconds; 0 = off.
const MAX_DIFF_S: f64 = 300.0;
pub(crate) const DEFAULT_CATCHUP_S: f64 = 0.75;
pub(crate) const DEFAULT_AHEAD_S: f64 = 0.25;
const MAX_REPORTED_DELAY_MS: f64 = 2_000.0;

#[derive(Clone)]
pub struct Outlet {
    pub tx: mpsc::Sender<Utf8Bytes>,
    pub kill: Arc<Notify>,
}

/// Goes nowhere: a restored member's until they reconnect.
impl Default for Outlet {
    fn default() -> Self {
        Self::new().0
    }
}

impl Outlet {
    pub fn new() -> (Self, mpsc::Receiver<Utf8Bytes>) {
        let (tx, rx) = mpsc::channel(OUTBOX);
        (
            Self {
                tx,
                kill: Arc::new(Notify::new()),
            },
            rx,
        )
    }

    fn send(&self, msg: &Utf8Bytes) {
        if self.tx.try_send(msg.clone()).is_err() {
            // slow consumer or gone
            self.kill.notify_one();
        }
    }
}

/// A joined connection: its room and slot.
#[derive(Debug, Clone)]
pub struct Session {
    pub code: String,
    pub id: String,
    conn: u64,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinError {
    Password,
    NoRoom,
    ServerFull,
    RoomFull,
    Version,
    /// Too many wrong passwords lately: checks pause for everyone.
    Busy,
    /// Too many wrong room codes lately: joining by code pauses for newcomers.
    CodeBusy,
    /// A new room's code is already in use (the client makes codes; it should make another).
    Taken,
    /// Too many rooms opened from this network lately.
    RoomsBusy,
    /// This network has as many rooms open as it may.
    RoomsOpen,
    /// Too many members from this address in the room.
    AddressFull,
}

impl JoinError {
    pub fn message(self) -> Utf8Bytes {
        let (c, msg) = match self {
            JoinError::Password => (
                "password",
                "This server needs its password: wrong or not given".to_string(),
            ),
            JoinError::NoRoom => ("noroom", "No such room on this server: check the code".to_string()),
            JoinError::Taken => (
                "taken",
                "That room code is already in use: create the room again".to_string(),
            ),
            JoinError::ServerFull => ("full", "This server has too many rooms open".to_string()),
            JoinError::RoomFull => ("full", "This room is full".to_string()),
            JoinError::AddressFull => (
                "full",
                "This room already has as many people from your network as it allows".to_string(),
            ),
            JoinError::RoomsOpen => (
                "busy",
                "Your network already has as many rooms open on this server as it allows: leave one first".to_string(),
            ),
            JoinError::RoomsBusy => (
                "busy",
                "Many rooms were opened from your network lately: try again in a minute".to_string(),
            ),
            JoinError::Busy => (
                "busy",
                "Too many wrong passwords were tried on this server: try again in a minute".to_string(),
            ),
            JoinError::CodeBusy => (
                "busy",
                "Too many wrong room codes were tried on this server: try again in a moment".to_string(),
            ),
            JoinError::Version => (
                "version",
                format!(
                    "This server runs StremioSync protocol {PROTO_VERSION}: update the plugin (or the server) so both are the same release"
                ),
            ),
        };
        encode(&ServerMsg::Error { code: c, msg: &msg })
    }
}

#[derive(Default)]
struct State {
    rooms: HashMap<String, Room>,
    next_conn: u64,
    next_order: u64,
}

pub struct Hub {
    limits: Limits,
    invite: Invite,
    password: Option<Verifier>,
    state: Mutex<State>,
    password_guesses: Mutex<Limiter>,
    code_guesses: Mutex<Limiter>,
    room_opens: Mutex<Limiter>,
}

/// Wrong passwords per address: 10 at once, then one every 3 s.
pub const PASSWORD_LIMIT: Limit = Limit {
    burst: 10.0,
    refill_ms: 3000.0,
};
/// Wrong room codes per address: 20 at once, then one a second.
pub const CODE_LIMIT: Limit = Limit {
    burst: 20.0,
    refill_ms: 1000.0,
};

#[derive(Clone, Copy)]
pub struct Limit {
    pub burst: f64,
    pub refill_ms: f64,
}

/// Per hashed address (in memory, dropped once full again), plus an optional limit for the whole server.
struct Limiter {
    limit: Limit,
    total: Option<Allowance>,
    by_address: HashMap<[u8; 16], Allowance>,
}

impl Limiter {
    /// `per_minute`: the whole server's limit; 0 = none.
    fn new(limit: Limit, per_minute: u32) -> Mutex<Self> {
        let total = (per_minute > 0).then(|| Allowance::new(f64::from(per_minute), 60_000.0 / f64::from(per_minute)));
        Mutex::new(Self {
            limit,
            total,
            by_address: HashMap::new(),
        })
    }

    fn open(&mut self, address: Option<[u8; 16]>, now: i64) -> bool {
        let Limit { burst, refill_ms } = self.limit;
        let total = self.total.as_mut().is_none_or(|t| t.open(now));
        let mine = address.is_none_or(|a| {
            self.by_address
                .entry(a)
                .or_insert_with(|| Allowance::new(burst, refill_ms))
                .open(now)
        });
        total && mine
    }

    fn spend(&mut self, address: Option<[u8; 16]>) {
        if let Some(t) = self.total.as_mut() {
            t.spend();
        }
        if let Some(a) = address.and_then(|a| self.by_address.get_mut(&a)) {
            a.spend();
        }
    }

    fn sweep(&mut self, now: i64) {
        self.by_address.retain(|_, a| {
            a.open(now);
            a.left < a.burst
        });
    }
}

/// Wrong guesses allowed now, refilling over time.
struct Allowance {
    left: f64,
    at: i64,
    burst: f64,
    refill_ms: f64,
}

impl Allowance {
    fn new(burst: f64, refill_ms: f64) -> Self {
        Self {
            left: burst,
            at: 0,
            burst,
            refill_ms,
        }
    }

    /// False when used up: then even a right guess is refused, or guessing would go on.
    fn open(&mut self, now: i64) -> bool {
        self.left = (self.left + (now - self.at).max(0) as f64 / self.refill_ms).min(self.burst);
        self.at = now;
        self.left >= 1.0
    }

    fn spend(&mut self) {
        self.left -= 1.0;
    }
}

/// Public member id: a hash of the client's secret id.
pub fn public_id(secret: &str) -> String {
    let h = Sha256::digest(format!("stremiosync-member:{secret}").as_bytes());
    hex::encode(&h[..12])
}

fn random_secret() -> String {
    let mut b = [0u8; 16];
    rand::fill(&mut b);
    hex::encode(b)
}

/// A proof's bytes and the client's nonce, if well-formed for this connection.
fn proof<'a>(a: Option<&'a msg::HelloAuth>, server_nonce: &str) -> Option<(Vec<u8>, &'a str)> {
    let a = a?;
    if server_nonce.is_empty() || !(8..=64).contains(&a.nonce.len()) || !auth::nonce_ok(&a.nonce) {
        return None;
    }
    Some((auth::decode(&a.proof)?, a.nonce.as_str()))
}

/// Enough of a room's tag to tell rooms apart in the logs.
pub(crate) fn short(tag: &str) -> &str {
    &tag[..tag.len().min(8)]
}

/// Drops control characters (never in a real title or key) and truncates to `max` bytes on a char boundary.
pub fn clamp_str(s: &str, max: usize) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).collect();
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

pub fn clamp_name(s: &str) -> String {
    let cleaned: String = s.chars().filter(|c| !c.is_control()).collect();
    let t = cleaned.trim();
    if t.is_empty() {
        return "Guest".to_string();
    }
    t.chars()
        .take(MAX_NAME_CHARS)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// A built-in avatar (0-11), "default" or "anonymous".
pub fn avatar_index(a: Option<&Value>) -> Option<Value> {
    match a? {
        Value::String(s) if s == "default" || s == "anonymous" => Some(json!(s)),
        v => v
            .as_f64()
            .filter(|a| a.fract() == 0.0 && (0.0..=11.0).contains(a))
            .map(|a| json!(a as u8)),
    }
}

/// At most 4 fingerprints of 16 lowercase hex digits.
pub fn clean_src(src: &[String]) -> Vec<String> {
    src.iter()
        .filter(|f| f.len() == 16 && f.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .take(4)
        .cloned()
        .collect()
}

/// A whole number of members, at least 2; None otherwise.
fn clean_size(s: Option<f64>) -> Option<u32> {
    s.filter(|s| s.fract() == 0.0 && (2.0..=MAX_SIZE).contains(s))
        .map(|s| s as u32)
}

/// Seconds, 0 = off; None if not a number.
fn clean_diff(d: Option<f64>) -> Option<f64> {
    d.filter(|d| d.is_finite()).map(|d| d.clamp(0.0, MAX_DIFF_S))
}

/// Seconds above 0; None otherwise.
fn clean_tolerance(d: Option<f64>) -> Option<f64> {
    d.filter(|d| d.is_finite() && *d > 0.0).map(|d| d.min(MAX_DIFF_S))
}

pub(crate) fn clamp_pos(p: f64) -> f64 {
    if p.is_finite() { p.clamp(0.0, MAX_POS) } else { 0.0 }
}

/// A client timestamp if plausible (not in the future, at most 10 s old), else `now`.
fn client_time(at: f64, now: i64) -> i64 {
    let at = if at.is_finite() { at as i64 } else { 0 };
    if at <= 0 || at > now || now - at > 10_000 {
        now
    } else {
        at
    }
}

impl Hub {
    pub fn new(password: Option<Verifier>) -> Self {
        Self::with_limits(password, Limits::default())
    }

    pub fn with_limits(password: Option<Verifier>, limits: Limits) -> Self {
        Self {
            limits,
            invite: Invite::default(),
            password,
            state: Mutex::new(State::default()),
            password_guesses: Limiter::new(PASSWORD_LIMIT, limits.server_guesses),
            code_guesses: Limiter::new(CODE_LIMIT, limits.server_guesses),
            room_opens: Limiter::new(
                Limit {
                    burst: f64::from(limits.address_rooms),
                    refill_ms: 60_000.0,
                },
                0,
            ),
        }
    }

    pub fn with_invite(mut self, invite: Invite) -> Self {
        self.invite = invite;
        self
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // a panic while locked leaves the state usable
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// The room's own size, within the server's.
    fn room_size(&self, room: &Room) -> usize {
        let own = room.size as usize;
        if self.limits.members > 0 {
            own.min(self.limits.members)
        } else {
            own
        }
    }

    /// The server's limit always applies; without one, the room's own if it has it on.
    fn per_address(&self, room: &Room) -> Option<usize> {
        if self.limits.address_members > 0 {
            Some(self.limits.address_members)
        } else {
            room.guard.then_some(GUARD_MEMBERS)
        }
    }

    /// The rooms, saved compactly, or None when nobody is connected (nothing worth keeping).
    pub fn snapshot(&self, now: i64) -> Option<Vec<u8>> {
        let st = self.lock();
        if !st.rooms.values().any(|r| r.members.values().any(|m| m.connected)) {
            return None;
        }
        Some(snapshot::encode(now, st.next_order, &st.rooms))
    }

    /// Loads a snapshot's rooms; returns how many.
    pub fn restore(&self, bytes: &[u8], now: i64) -> Result<usize, String> {
        let snap = snapshot::decode(bytes)?;
        if now - snap.at > SNAPSHOT_MAX_AGE_MS {
            return Err(format!("snapshot is {} s old", (now - snap.at) / 1000));
        }
        if snap.at - now > 60_000 {
            return Err("snapshot is from the future (the clock changed)".into());
        }
        let mut st = self.lock();
        st.next_order = st.next_order.max(snap.next_order);
        let n = snap.rooms.len();
        for room in snap.rooms {
            let room = snapshot::load_room(room, now);
            st.rooms.insert(room.code.clone(), room);
        }
        Ok(n)
    }

    /// Tells everyone the server is restarting, so they reconnect quickly.
    pub fn restarting(&self) {
        let msg = encode(&ServerMsg::Restart);
        for room in self.lock().rooms.values() {
            for m in room.members.values().filter(|m| m.connected) {
                m.out.send(&msg);
            }
        }
    }

    /// Closes every connection (shutting down).
    pub fn close_all(&self) {
        for room in self.lock().rooms.values() {
            for m in room.members.values().filter(|m| m.connected) {
                m.out.kill.notify_one();
            }
        }
    }

    pub fn has_password(&self) -> bool {
        self.password.is_some()
    }

    /// The first message on a new connection.
    pub fn hi(&self, nonce: &str) -> Utf8Bytes {
        let auth = self.password.as_ref().map(|v| HiAuth {
            salt: auth::encode(&v.salt),
            iter: v.iterations,
        });
        encode(&ServerMsg::Hi {
            v: PROTO_VERSION,
            nonce,
            auth,
        })
    }

    pub fn room_count(&self) -> usize {
        self.lock().rooms.len()
    }

    /// Rooms, people in them, and people watching the room's title.
    pub fn totals(&self) -> (usize, usize, usize) {
        let st = self.lock();
        let members = || st.rooms.values().flat_map(|r| r.members.values());
        (
            st.rooms.len(),
            members().count(),
            members().filter(|m| m.watching).count(),
        )
    }

    /// Creates or joins a room (or takes back the member's slot).
    pub fn join(&self, hello: &Hello, out: Outlet, now: i64) -> Result<Session, JoinError> {
        if hello.v != f64::from(PROTO_VERSION) {
            return Err(JoinError::Version);
        }
        let secret = if (8..=64).contains(&hello.id.len()) {
            hello.id.clone()
        } else {
            random_secret()
        };
        let id = public_id(&secret);
        let name = clamp_name(&hello.name);
        let avatar = avatar_index(hello.avatar.as_ref());

        let mut st = self.lock();
        let st = &mut *st;
        let tag = hello.room.trim();
        // someone coming back to their own slot isn't guessing (their id is a secret), so isn't held up by the limits
        let returning = !hello.create && st.rooms.get(tag).is_some_and(|r| r.members.contains_key(&id));

        let mut server_sig = None;
        if let Some(v) = &self.password {
            // no proof: the client is asking whether a password is needed, which isn't a guess
            if hello.auth.as_ref().is_none_or(|a| a.proof.is_empty()) {
                return Err(JoinError::Password);
            }
            let mut g = self.password_guesses.lock().unwrap_or_else(|e| e.into_inner());
            if !returning && !g.open(hello.client, now) {
                return Err(JoinError::Busy);
            }
            let sig = proof(hello.auth.as_ref(), &hello.server_nonce)
                .and_then(|(p, cn)| v.check(cn, &hello.server_nonce, &p));
            let Some(sig) = sig else {
                if !returning {
                    g.spend(hello.client);
                }
                return Err(JoinError::Password);
            };
            server_sig = Some(auth::encode(&sig));
        }
        st.next_conn += 1;
        let conn = st.next_conn;

        let (code, room_sig) = if hello.create {
            // made by the client from a code it keeps
            let keys = hello.room_keys.as_ref().ok_or(JoinError::Version)?;
            let key = |s: &str| auth::decode(s).and_then(|b| auth::Key::try_from(b.as_slice()).ok());
            let (Some(t), Some(stored), Some(server)) = (key(&keys.tag), key(&keys.stored), key(&keys.server)) else {
                return Err(JoinError::Version);
            };
            let code = auth::encode(&t);
            if st.rooms.contains_key(&code) {
                return Err(JoinError::Taken);
            }
            if self.limits.address_rooms > 0 {
                // empty rooms don't count: a full server closes them to make way
                let held = hello.site.map_or(0, |s| {
                    st.rooms
                        .values()
                        .filter(|r| r.site == Some(s) && !r.members.is_empty())
                        .count()
                });
                if held >= self.limits.address_rooms as usize {
                    return Err(JoinError::RoomsOpen);
                }
                let mut g = self.room_opens.lock().unwrap_or_else(|e| e.into_inner());
                if !g.open(hello.site, now) {
                    return Err(JoinError::RoomsBusy);
                }
                g.spend(hello.site);
            }
            if self.limits.rooms > 0 && st.rooms.len() >= self.limits.rooms {
                // full: close the longest-empty room
                let oldest = st
                    .rooms
                    .values()
                    .filter_map(|r| r.empty_since.map(|t| (t, r.code.clone())))
                    .min();
                match oldest {
                    Some((_, c)) => {
                        st.rooms.remove(&c);
                        debug!("room {} closed (empty, server full)", short(&c));
                    }
                    None => return Err(JoinError::ServerFull),
                }
            }
            // every rule is given: a client that leaves one out speaks another protocol
            let mode = match hello.mode.as_deref() {
                Some("shared") => Some(Mode::Shared),
                Some("host") => Some(Mode::Host),
                _ => None,
            };
            let (
                Some(mode),
                Some(pause_when),
                Some(wait),
                Some(max_diff),
                Some(catchup_at),
                Some(ahead_at),
                Some(remember_host),
                Some(size),
                Some(guard),
            ) = (
                mode,
                hello.pause_when.as_deref().and_then(PauseWhen::parse),
                hello.wait.as_deref().and_then(Wait::parse),
                clean_diff(hello.max_diff),
                clean_tolerance(hello.catchup_at),
                clean_tolerance(hello.ahead_at),
                hello.remember_host,
                clean_size(hello.size),
                hello.guard,
            )
            else {
                return Err(JoinError::Version);
            };
            let mut room = Room::new(code.clone(), (stored, server), id.clone(), now);
            room.mode = mode;
            room.pause_when = pause_when;
            room.wait = wait;
            room.max_diff = max_diff;
            room.catchup_at = catchup_at;
            room.ahead_at = ahead_at;
            room.remember_host = remember_host;
            room.size = size;
            room.guard = guard;
            room.site = hello.site;
            st.rooms.insert(code.clone(), room);
            debug!("room {} opened", short(&code));
            (code, None)
        } else {
            // an empty tag is the plugin's settings check, not a guess
            if tag.is_empty() {
                return Err(JoinError::NoRoom);
            }
            let mut g = self.code_guesses.lock().unwrap_or_else(|e| e.into_inner());
            if !returning && !g.open(hello.client, now) {
                return Err(JoinError::CodeBusy);
            }
            // no such room, or the wrong code: the same answer, so neither gives anything away
            let sig = st
                .rooms
                .get(tag)
                .zip(proof(hello.room_auth.as_ref(), &hello.server_nonce))
                .and_then(|(r, (p, cn))| {
                    let am = auth::room_auth_message(&auth::decode(tag)?, cn, &hello.server_nonce);
                    auth::verify(&r.stored_key, &r.server_key, &am, &p)
                });
            let Some(sig) = sig else {
                if !returning {
                    g.spend(hello.client);
                }
                return Err(JoinError::NoRoom);
            };
            let room = &st.rooms[tag];
            if !room.members.contains_key(&id) {
                if room.members.len() >= self.room_size(room) {
                    return Err(JoinError::RoomFull);
                }
                let same = |m: &&Member| hello.viewer.is_some() && m.viewer == hello.viewer;
                if self
                    .per_address(room)
                    .is_some_and(|cap| room.members.values().filter(same).count() >= cap)
                {
                    return Err(JoinError::AddressFull);
                }
            }
            (tag.to_string(), Some(auth::encode(&sig)))
        };

        let room = st.rooms.get_mut(&code).expect("room exists");
        match room.members.get_mut(&id) {
            // a reconnect takes back its slot
            Some(m) => {
                if m.connected {
                    m.out.kill.notify_one();
                }
                m.conn = conn;
                m.out = out.clone();
                m.connected = true;
                m.restored = false;
                m.last_seen = now;
                m.name = name.clone();
                m.avatar = avatar;
                m.viewer = hello.viewer;
            }
            None => {
                st.next_order += 1;
                room.members.insert(
                    id.clone(),
                    Member {
                        id: id.clone(),
                        name: name.clone(),
                        order: st.next_order,
                        conn,
                        out: out.clone(),
                        connected: true,
                        restored: false,
                        last_seen: now,
                        key: String::new(),
                        in_player: false,
                        paused: false,
                        buf: false,
                        drift: None,
                        drift_seq: -1,
                        avatar,
                        watching: false,
                        dur: 0.0,
                        ready_seq: -1,
                        picking: false,
                        cant: None,
                        follow: false,
                        delay: None,
                        rate_lag: None,
                        start_lag: None,
                        stop_lag: None,
                        last_press: String::new(),
                        viewer: hello.viewer,
                    },
                );
            }
        }
        room.empty_since = None;
        room.restored = false;
        if room.host == id {
            room.host_gone_since = None;
        }
        room.fix_host(now, HOST_GRACE_MS);
        debug!(
            "room {}: a member joined ({} in the room)",
            short(&code),
            room.members.len()
        );

        out.send(&encode(&ServerMsg::Welcome {
            you: &id,
            room: &code,
            v: PROTO_VERSION,
            srv: now,
            server_sig,
            room_sig,
            invite: self.invite.is_set().then_some(&self.invite),
            limits: LimitsView {
                members: self.limits.members,
                per_address: self.limits.address_members,
            },
        }));
        room.dirty = true;
        room.flush_view();
        room.sync_member(&id, "sync", now);
        Ok(Session { code, id, conn, name })
    }

    /// One message from a joined connection (clock checks are answered by the connection).
    pub fn handle(&self, s: &Session, msg: ClientMsg, now: i64) {
        let mut st = self.lock();
        let Some(room) = st.rooms.get_mut(&s.code) else { return };
        let Some(m) = room.members.get_mut(&s.id).filter(|m| m.conn == s.conn) else {
            return; // slot taken over by a newer connection
        };
        m.last_seen = now;
        if let ClientMsg::Play(p) | ClientMsg::Pause(p) | ClientMsg::Seek(p) | ClientMsg::Rate(p) = &msg
            && p.valid()
        {
            m.last_press.clone_from(&p.press);
        }
        let who = m.name.clone();
        let is_host = s.id == room.host;
        let can_control = is_host || room.mode == Mode::Shared;

        match msg {
            ClientMsg::Play(ref p) | ClientMsg::Pause(ref p) | ClientMsg::Seek(ref p) | ClientMsg::Rate(ref p)
                if !p.valid() => {}
            ClientMsg::Play(p) | ClientMsg::Pause(p) | ClientMsg::Seek(p) | ClientMsg::Rate(p) if !can_control => {
                m.out.send(&encode(&ServerMsg::Denied {
                    msg: "Only the host controls playback",
                    press: &p.press,
                }));
                room.sync_member(&s.id, "revert", now);
            }
            ClientMsg::Play(p) => playback(room, "play", p, &s.id, &who, now),
            ClientMsg::Pause(p) => playback(room, "pause", p, &s.id, &who, now),
            ClientMsg::Seek(p) => playback(room, "seek", p, &s.id, &who, now),
            ClientMsg::Rate(p) => set_rate(room, p, &s.id, &who, now),
            // "Start now" during a wait
            ClientMsg::Go(_) => {
                if can_control && room.hold.is_some() {
                    if let Some(h) = room.hold.as_ref().filter(|h| h.catchup) {
                        room.excused = h.waiting.clone(); // went on without them: see Room::check_diff
                    }
                    room.release(now);
                    room.flush_view();
                }
            }
            ClientMsg::CatchupAt(c) => {
                if let Some(c) = clean_tolerance(c.catchup_at)
                    && is_host
                {
                    room.catchup_at = c;
                    room.view_changed();
                }
            }
            ClientMsg::AheadAt(a) => {
                if let Some(a) = clean_tolerance(a.ahead_at)
                    && is_host
                {
                    room.ahead_at = a;
                    room.view_changed();
                }
            }
            ClientMsg::Size(z) => {
                if let Some(size) = clean_size(z.size)
                    && is_host
                {
                    room.size = size;
                    room.view_changed();
                }
            }
            ClientMsg::Guard(g) => {
                if let Some(on) = g.guard
                    && is_host
                {
                    room.guard = on;
                    room.view_changed();
                }
            }
            ClientMsg::RememberHost(r) => {
                if let Some(on) = r.remember_host
                    && is_host
                {
                    room.remember_host = on;
                    room.view_changed();
                }
            }
            ClientMsg::MaxDiff(d) => {
                if let Some(max_diff) = clean_diff(d.max_diff)
                    && is_host
                {
                    room.max_diff = max_diff;
                    if room.max_diff == 0.0 {
                        room.excused.clear();
                        if room.hold.as_ref().is_some_and(|h| h.catchup) {
                            room.release(now);
                        }
                    }
                    room.view_changed();
                }
            }
            ClientMsg::Media(md) => {
                let at = client_time(md.at, now);
                m.key = clamp_str(&md.key, MAX_KEY_BYTES);
                m.in_player = !md.key.is_empty();
                let key = m.key.clone();
                if is_host && !key.is_empty() && key != room.media.key {
                    let old = room.state;
                    room.hold = None;
                    room.excused.clear();
                    room.media = Media {
                        key,
                        title: clamp_str(&md.title, MAX_TITLE_BYTES),
                        src: clean_src(&md.src),
                    };
                    room.state = PlayState {
                        paused: md.paused,
                        pos: clamp_pos(md.pos),
                        at,
                        rate: 1.0,
                        prev: None,
                        seq: room.state.seq + 1,
                        hold: false,
                        catchup: false,
                        brief: false,
                    };
                    room.moved_seq = room.state.seq;
                    // whoever is on the new title is watching
                    let new_key = room.media.key.clone();
                    for x in room.members.values_mut() {
                        x.watching = x.in_player && x.key == new_key;
                        x.dur = 0.0;
                    }
                    room.begin_hold(&old, true, Some(&s.id), now);
                    room.dirty = true;
                    room.broadcast_state("media", (&who, &s.id), now);
                    return;
                }
                if is_host && key == room.media.key {
                    if !md.title.is_empty() {
                        room.media.title = clamp_str(&md.title, MAX_TITLE_BYTES);
                    }
                    // the host's file became known or changed
                    let src = clean_src(&md.src);
                    if !src.is_empty() && src != room.media.src {
                        room.media.src = src;
                    }
                }
                let watching = m.in_player && !m.key.is_empty() && m.key == room.media.key;
                let (dropped, arrived) = (m.watching && !watching, !m.watching && watching);
                m.watching = watching;
                if arrived && !room.state.paused {
                    m.drift_seq = -1;
                }
                let dur = m.dur;
                if dropped {
                    room.dropout(&s.id, &who, now, now, dur);
                }
                if arrived {
                    room.hold_for_newcomer((&who, &s.id), now);
                }
                room.check_hold(now);
                room.dirty = true;
            }
            ClientMsg::Status(st_msg) => {
                let at = client_time(st_msg.at, now);
                m.key = clamp_str(&st_msg.key, MAX_KEY_BYTES);
                m.in_player = st_msg.in_player;
                m.picking = st_msg.pick && !st_msg.in_player;
                m.cant = st_msg.cant;
                m.follow = st_msg.follow;
                m.paused = st_msg.paused;
                m.buf = st_msg.buf;
                let lag = |l: f64| (l.is_finite() && (0.0..=MAX_REPORTED_DELAY_MS).contains(&l)).then_some(l);
                m.delay = lag(st_msg.d).or(m.delay);
                m.rate_lag = lag(st_msg.sl).or(m.rate_lag);
                m.start_lag = lag(st_msg.pl).or(m.start_lag);
                m.stop_lag = lag(st_msg.hl).or(m.stop_lag);
                // at the end of their title a player may report 0: finished isn't behind
                let finished = m.dur > 0.0 && room.state.expected(at) >= m.dur - FINISHED_S;
                m.drift = (st_msg.in_player
                    && !m.key.is_empty()
                    && m.key == room.media.key
                    && st_msg.pos.is_finite()
                    && !finished)
                    .then(|| clamp_pos(st_msg.pos) - room.state.expected(at));
                m.drift_seq = room.state.seq;
                let watching = m.in_player && !m.key.is_empty() && m.key == room.media.key;
                if watching && st_msg.dur.is_finite() && st_msg.dur > 0.0 {
                    m.dur = clamp_pos(st_msg.dur);
                }
                m.ready_seq = if watching { st_msg.rdy.unwrap_or(-1) } else { -1 };
                let ready_now = m.ready_seq == room.state.seq;
                let (dropped, arrived) = (m.watching && !watching, !m.watching && watching);
                m.watching = watching;
                if arrived && !ready_now && !room.state.paused {
                    m.drift_seq = -1; // just opened the title mid-play: not loaded here, whatever the player says yet
                }
                let (dur, eligible, ready_seq) = (m.dur, (m.picking || watching) && m.cant.is_none(), m.ready_seq);
                if dropped {
                    room.dropout(&s.id, &who, now, now, dur);
                }
                if arrived && !ready_now {
                    room.hold_for_newcomer((&who, &s.id), now);
                }
                room.join_hold(&s.id, eligible, ready_seq);
                room.check_hold(now);
                room.check_diff(&s.id, &who, at, now);
                room.dirty = true;
            }
            ClientMsg::Mode(md) => {
                let mode = match md.mode.as_str() {
                    "shared" => Some(Mode::Shared),
                    "host" => Some(Mode::Host),
                    _ => None,
                };
                if let Some(mode) = mode
                    && is_host
                {
                    room.mode = mode;
                    room.view_changed();
                }
            }
            ClientMsg::PauseWhen(p) => {
                if let Some(rule) = PauseWhen::parse(&p.pause_when)
                    && is_host
                {
                    room.pause_when = rule;
                    room.view_changed();
                }
            }
            ClientMsg::Wait(w) => {
                if let Some(wait) = Wait::parse(&w.wait)
                    && is_host
                {
                    room.wait = wait;
                    // a wait the rule no longer makes ends now
                    if room.hold.as_ref().is_some_and(|h| !h.catchup && h.skipper.is_none()) && wait != Wait::Everyone {
                        let host = room.host.clone();
                        if let Some(h) = &mut room.hold {
                            h.waiting.retain(|w| wait == Wait::Host && *w == host);
                        }
                        room.check_hold(now);
                    }
                    room.view_changed();
                }
            }
            ClientMsg::Profile(p) => {
                m.avatar = avatar_index(p.avatar.as_ref());
                if !p.name.trim().is_empty() {
                    m.name = clamp_name(&p.name);
                }
                room.dirty = true;
            }
            ClientMsg::Promote(p) => {
                if is_host && room.members.contains_key(&p.id) {
                    room.host = p.id;
                    room.host_gone_since = None;
                    room.view_changed();
                }
            }
            ClientMsg::Resync(_) => room.sync_member(&s.id, "sync", now),
            ClientMsg::Bye(_) => {
                room.remove_member(&s.id, now);
                // a host leaving on purpose hands over the host role now, unless the room remembers its host
                if room.fix_host(now, -1) {
                    room.view_changed();
                }
            }
            ClientMsg::Ping(_) | ClientMsg::Hello(_) => {}
        }
    }

    /// The slot stays for OFFLINE_MS, so a quick reconnect takes it back.
    pub fn disconnected(&self, s: &Session, now: i64) {
        let mut st = self.lock();
        let Some(room) = st.rooms.get_mut(&s.code) else { return };
        if let Some(m) = room.members.get_mut(&s.id).filter(|m| m.conn == s.conn) {
            m.connected = false;
        }
        let _ = now;
    }

    /// Frees a slot at once (leaving on purpose), unless a newer connection holds it.
    pub fn leave(&self, s: &Session, now: i64) {
        let mut st = self.lock();
        let Some(room) = st.rooms.get_mut(&s.code) else { return };
        if room.members.get(&s.id).is_none_or(|m| m.conn != s.conn) {
            return;
        }
        room.remove_member(&s.id, now);
    }

    /// The server didn't run for `ms`: nobody was heard from meanwhile, but that's not their silence.
    pub fn stalled(&self, ms: i64, now: i64) {
        debug!("the server didn't run for {ms} ms: that time doesn't count as anyone's silence");
        let mut st = self.lock();
        for room in st.rooms.values_mut() {
            for m in room.members.values_mut() {
                m.last_seen = (m.last_seen + ms).min(now);
            }
        }
    }

    /// Housekeeping, twice a second: offline members, the host role, room views, empty rooms, idle guess limits.
    pub fn tick(&self, now: i64) {
        for l in [&self.password_guesses, &self.code_guesses, &self.room_opens] {
            l.lock().unwrap_or_else(|e| e.into_inner()).sweep(now);
        }
        let mut st = self.lock();
        st.rooms.retain(|code, room| {
            let mut silent = vec![];
            let mut gone = vec![];
            for m in room.members.values_mut() {
                let grace = if m.restored { RESTORE_GRACE_MS } else { OFFLINE_MS };
                if now - m.last_seen <= grace {
                    continue;
                }
                if m.connected {
                    m.out.kill.notify_one(); // a live client reconnects at once
                }
                if m.restored {
                    m.watching = false; // left during the restart: gone quietly, not a dropout
                } else if m.watching {
                    m.watching = false; // crashed, frozen or offline: dropped out
                    silent.push((m.id.clone(), m.name.clone(), m.last_seen, m.dur));
                }
                if !m.connected {
                    gone.push(m.id.clone());
                }
            }
            for (id, name, heard, dur) in silent {
                room.dropout(&id, &name, heard, now, dur);
            }
            for id in gone {
                room.remove_member(&id, now);
            }
            room.check_hold(now);
            room.drop_title(now);
            if room.fix_host(now, HOST_GRACE_MS) {
                room.dirty = true;
            }
            room.flush_view();
            let gone = room.members.is_empty() && room.restored;
            let expired = room.members.is_empty() && room.empty_since.is_some_and(|t| now - t > EMPTY_ROOM_MS);
            if gone {
                debug!("room {} closed (nobody came back after the restart)", short(code));
            } else if expired {
                debug!("room {} closed (empty)", short(code));
            }
            let expired = gone || expired;
            !expired
        });
    }
}

fn playback(room: &mut Room, t: &str, p: msg::Playback, id: &str, who: &str, now: i64) {
    let old = room.state;
    // a play before a pause has come: it never happens
    if t == "play" && old.paused && old.at > now && room.hold.is_none() {
        room.state.pos = clamp_pos(old.expected(now));
        room.state.paused = false;
        room.state.at = now;
        room.state.seq += 1;
        room.broadcast_press(t, (who, id), &p.press, now);
        return;
    }
    // a pause before a start has come (not a speed change, which is already moving): it never starts
    if t == "pause" && !old.paused && old.at > now && old.prev.is_none() && room.hold.is_none() {
        room.state.pos = old.pos;
        room.state.paused = true;
        room.state.at = now;
        room.state.seq += 1;
        room.broadcast_press(t, (who, id), &p.press, now);
        return;
    }
    // during a hold: a skip moves it, a play starts now, a pause ends it
    let prev = room.hold.take();
    let held = prev.is_some();
    // play during a catch-up wait goes on without them (excused); anything else clears that
    match prev {
        Some(h) if h.catchup && t == "play" => room.excused = h.waiting,
        _ => room.excused.clear(),
    }
    room.state.catchup = false;
    room.state.hold = false;
    room.state.brief = false;
    room.state.paused = match t {
        "play" => false,
        "pause" => true,
        _ => old.paused && !held,
    };
    if let Some(r) = valid_rate(p.rate) {
        room.state.rate = r;
    }
    room.state.pos = clamp_pos(p.pos);
    // plays and pauses are scheduled a moment ahead so everyone starts or stops together
    room.state.at = if t == "play" {
        now + room.start_lead()
    } else {
        client_time(p.at, now)
    };
    // from where it was paused, on to that moment
    if t == "pause" && !old.paused && !held {
        let from = room.state.at;
        room.state.at = now + room.stop_lead();
        room.state.pos = clamp_pos(room.state.pos + old.expected(room.state.at) - old.expected(from));
    }
    room.state.prev = None;
    room.state.seq += 1;
    room.note_jump(&old, now);
    // their last status may predate a skip
    if t == "play"
        && let Some(m) = room.members.get_mut(id)
    {
        m.drift = Some(0.0);
        m.drift_seq = room.state.seq;
    }
    if !(t == "play" && held) {
        room.begin_hold(&old, false, Some(id), now);
    }
    if held || room.hold.is_some() {
        room.dirty = true;
    }
    room.broadcast_press(t, (who, id), &p.press, now);
}

pub const RATE_MIN: f64 = 0.25;
pub const RATE_MAX: f64 = 4.0;

fn valid_rate(r: f64) -> Option<f64> {
    (r.is_finite() && (RATE_MIN..=RATE_MAX).contains(&r)).then_some(r)
}

/// A new speed. Playing, it's scheduled like a start, so everyone changes together: the room runs at the old speed
/// until then and goes on from there at the new one.
fn set_rate(room: &mut Room, p: msg::Playback, id: &str, who: &str, now: i64) {
    let Some(rate) = valid_rate(p.rate) else {
        if let Some(m) = room.members.get(id) {
            m.out.send(&encode(&ServerMsg::Denied {
                msg: "That speed isn't possible",
                press: &p.press,
            }));
        }
        return;
    };
    let old = room.state;
    let start_to_come = now < old.at && old.prev.is_none();
    if !old.paused && !start_to_come {
        let at = now + room.rate_lead();
        // a change still to come is replaced: until it would have come, its old speed
        let before = if at <= old.at {
            old.prev.unwrap_or(old.rate)
        } else {
            old.rate
        };
        room.state.pos = clamp_pos(old.expected(at));
        room.state.at = at;
        room.state.prev = (at > now).then_some(before);
    }
    // paused, or a start still to come: it starts at the new speed
    room.state.rate = rate;
    room.state.seq += 1;
    room.broadcast_press("rate", (who, id), &p.press, now);
}

#[cfg(test)]
mod tests;
