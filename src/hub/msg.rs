// SPDX-License-Identifier: AGPL-3.0-or-later
//! Messages both ways: JSON objects tagged by `t`. Missing fields take defaults,
//! unknown ones are ignored; a wrong type or unknown kind drops the message.

use axum::extract::ws::Utf8Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::room::{Cant, Media, Mode, PauseWhen, PlayState, Wait};

/// First message: joins (`room`) or creates (`create`) a room.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Hello {
    pub v: f64,
    pub name: String,
    /// Secret, 8-64 characters; others only see a hash of it.
    pub id: String,
    pub auth: Option<HelloAuth>,
    /// Joining: proof of the room's code (`room` is then its tag).
    #[serde(rename = "roomAuth")]
    pub room_auth: Option<HelloAuth>,
    /// Creating: the room's tag and keys, made from a code only the client knows.
    #[serde(rename = "roomKeys")]
    pub room_keys: Option<RoomKeys>,
    /// From the server's `hi`, never read from the client.
    #[serde(skip)]
    pub server_nonce: String,
    /// The client's address, hashed; set by the server for its guess limits.
    #[serde(skip)]
    pub client: Option<[u8; 16]>,
    /// The same, when it tells viewers apart (not a proxy we don't trust): for the per-address limits.
    #[serde(skip)]
    pub viewer: Option<[u8; 16]>,
    /// Its network (an IPv6 /56), likewise: for the rooms and connections one network may have.
    #[serde(skip)]
    pub site: Option<[u8; 16]>,
    pub room: String,
    pub create: bool,
    /// Creating: the room's rules, all of them required.
    pub mode: Option<String>,
    #[serde(rename = "pauseWhen")]
    pub pause_when: Option<String>,
    pub wait: Option<String>,
    #[serde(rename = "maxDiff")]
    pub max_diff: Option<f64>,
    #[serde(rename = "catchupAt")]
    pub catchup_at: Option<f64>,
    #[serde(rename = "aheadAt")]
    pub ahead_at: Option<f64>,
    #[serde(rename = "rememberHost")]
    pub remember_host: Option<bool>,
    pub size: Option<f64>,
    pub guard: Option<bool>,
    /// Any JSON value, so a bad avatar is ignored instead of dropping the message.
    pub avatar: Option<Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct RoomKeys {
    pub tag: String,
    pub stored: String,
    pub server: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct HelloAuth {
    pub nonce: String,
    pub proof: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Playback {
    pub pos: f64,
    /// Server ms.
    pub at: f64,
    pub rate: f64,
    /// The press's id, sent back with what it caused.
    #[serde(rename = "ref")]
    pub press: String,
}

impl Playback {
    pub const MAX_REF: usize = 16;

    pub fn valid(&self) -> bool {
        !self.press.is_empty() && self.press.len() <= Self::MAX_REF
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct MediaMsg {
    pub key: String,
    pub title: String,
    pub src: Vec<String>,
    pub pos: f64,
    pub paused: bool,
    pub at: f64,
}

/// What a member's player is doing, every second; carries a clock check.
#[derive(Debug, Deserialize)]
pub struct Status {
    pub key: String,
    #[serde(rename = "inPlayer")]
    pub in_player: bool,
    pub paused: bool,
    pub buf: bool,
    pub pos: f64,
    #[serde(default)]
    pub at: f64,
    /// Seconds; 0 = unknown.
    pub dur: f64,
    /// The state `seq` the player is loaded and in place for.
    #[serde(default)]
    pub rdy: Option<i64>,
    #[serde(default)]
    pub pick: bool,
    /// Can't follow the room's title: never waited for.
    #[serde(default)]
    pub cant: Option<Cant>,
    /// On their way to the room's titles: a new title waits for them.
    #[serde(default)]
    pub follow: bool,
    #[serde(default)]
    pub c: Option<f64>,
    /// One-way delay estimate in ms.
    pub d: f64,
    /// How long the player takes to apply a new speed (ms).
    pub sl: f64,
    /// How long the player takes to start playing (ms).
    pub pl: f64,
    /// How long the player takes to stop (ms).
    pub hl: f64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Ping {
    pub c: f64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ModeMsg {
    pub mode: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct PauseWhenMsg {
    #[serde(rename = "pauseWhen")]
    pub pause_when: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct WaitMsg {
    pub wait: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct MaxDiffMsg {
    #[serde(rename = "maxDiff")]
    pub max_diff: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct CatchupAtMsg {
    #[serde(rename = "catchupAt")]
    pub catchup_at: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct AheadAtMsg {
    #[serde(rename = "aheadAt")]
    pub ahead_at: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct RememberHostMsg {
    #[serde(rename = "rememberHost")]
    pub remember_host: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct SizeMsg {
    pub size: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct GuardMsg {
    pub guard: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub avatar: Option<Value>,
    pub name: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Promote {
    pub id: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct Empty {}

#[derive(Debug, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum ClientMsg {
    Hello(Box<Hello>),
    Ping(Ping),
    Status(Status),
    Play(Playback),
    Pause(Playback),
    Seek(Playback),
    Rate(Playback),
    Media(MediaMsg),
    Go(Empty),
    Mode(ModeMsg),
    PauseWhen(PauseWhenMsg),
    Wait(WaitMsg),
    MaxDiff(MaxDiffMsg),
    CatchupAt(CatchupAtMsg),
    AheadAt(AheadAtMsg),
    RememberHost(RememberHostMsg),
    Size(SizeMsg),
    Guard(GuardMsg),
    Profile(Profile),
    Promote(Promote),
    Resync(Empty),
    Bye(Empty),
}

impl ClientMsg {
    pub fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    pub fn clock_check(&self) -> Option<f64> {
        match self {
            ClientMsg::Ping(p) => Some(if p.c.is_finite() { p.c } else { 0.0 }),
            ClientMsg::Status(s) => s.c.filter(|c| c.is_finite()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberView {
    pub id: String,
    pub name: String,
    pub host: bool,
    pub in_player: bool,
    pub pick: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cant: Option<Cant>,
    pub paused: bool,
    pub buf: bool,
    /// On the room's title.
    pub same: bool,
    /// Seconds; 0 under 0.15 s, else tenths.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drift: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<Value>,
}

/// Sent only when it changed; `rv` counts versions.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomView {
    pub code: String,
    pub mode: Mode,
    pub pause_when: PauseWhen,
    pub wait: Wait,
    pub max_diff: f64,
    pub catchup_at: f64,
    pub ahead_at: f64,
    pub remember_host: bool,
    /// The room's own limits; the server's own may be stricter (`welcome.limits`).
    pub size: u32,
    pub guard: bool,
    /// Server ms: since when the host has been gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_gone: Option<i64>,
    /// Server ms: when the room drops its title unless the host is back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drop_at: Option<i64>,
    pub excused: Vec<String>,
    pub waiting: Vec<String>,
    pub host_id: String,
    pub media: Media,
    pub members: Vec<MemberView>,
    pub rv: u64,
}

#[derive(Debug, Serialize)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum ServerMsg<'a> {
    /// First message on every connection, before the client's hello.
    Hi {
        v: u32,
        nonce: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        auth: Option<HiAuth>,
    },
    Welcome {
        you: &'a str,
        room: &'a str,
        v: u32,
        srv: i64,
        /// Proof that the server knows the password too.
        #[serde(rename = "serverSig", skip_serializing_if = "Option::is_none")]
        server_sig: Option<String>,
        /// Proof that the server holds the room's keys.
        #[serde(rename = "roomSig", skip_serializing_if = "Option::is_none")]
        room_sig: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        invite: Option<&'a Invite>,
        limits: LimitsView,
    },
    /// With the room view when both changed, so they arrive together.
    State {
        state: &'a PlayState,
        action: &'a str,
        by: &'a str,
        /// Who `by` is, so a client can tell its own changes apart (names aren't unique).
        #[serde(rename = "byId", skip_serializing_if = "str::is_empty")]
        by_id: &'a str,
        /// The press that caused it.
        #[serde(rename = "ref", skip_serializing_if = "str::is_empty")]
        press: &'a str,
        srv: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        waiting: Option<&'a [String]>,
        #[serde(skip_serializing_if = "Option::is_none")]
        room: Option<&'a RoomView>,
    },
    Room(&'a RoomView),
    Denied {
        msg: &'a str,
        #[serde(rename = "ref", skip_serializing_if = "str::is_empty")]
        press: &'a str,
    },
    Error {
        code: &'a str,
        msg: &'a str,
    },
    /// The server is about to restart with its rooms saved: reconnect soon.
    Restart,
}

/// What this server's invites say; a part left unset keeps the plugin's own.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Invite {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<String>>,
}

impl Invite {
    pub const MAX_CHARS: usize = 100;
    pub const MAX_LINES: usize = 1000;

    /// From the settings as given: blank lines are dropped, long ones cut, an empty list means no line.
    pub fn new(text: Option<&str>, lines: Option<&str>) -> Self {
        let cut = |s: &str| s.trim().chars().take(Self::MAX_CHARS).collect::<String>();
        Self {
            text: text.map(cut),
            lines: lines.map(|l| {
                l.lines()
                    .map(cut)
                    .filter(|s| !s.is_empty())
                    .take(Self::MAX_LINES)
                    .collect()
            }),
        }
    }

    pub fn is_set(&self) -> bool {
        self.text.is_some() || self.lines.is_some()
    }
}

/// The server's own limits that rooms can only be stricter than; 0 = none.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitsView {
    pub members: usize,
    pub per_address: usize,
}

/// What a password proof needs, besides the nonce.
#[derive(Debug, Serialize)]
pub struct HiAuth {
    pub salt: String,
    pub iter: u32,
}

pub fn encode(msg: &ServerMsg) -> Utf8Bytes {
    Utf8Bytes::from(serde_json::to_string(msg).expect("server messages always serialize"))
}

/// Clock check answer: the client's `c`, and our receive (`r`) and send (`s`) times.
pub fn pong(c: f64, r: f64, s: f64) -> String {
    format!(r#"{{"t":"pong","c":{c},"r":{r},"s":{s}}}"#)
}
