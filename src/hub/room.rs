// SPDX-License-Identifier: AGPL-3.0-or-later
//! One room: members, play state and rules.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::debug;

use super::msg::{MemberView, RoomView, ServerMsg, encode};
use super::{DEFAULT_AHEAD_S, DEFAULT_CATCHUP_S, DEFAULT_SIZE, Outlet, clamp_pos, short};
use crate::auth::Key;

/// Leaving this close to the end (seconds) is finishing, not dropping out.
pub const FINISHED_S: f64 = 10.0;
/// A wait starts without stragglers after this (ms).
pub const HOLD_MAX_MS: i64 = 30_000;
/// ... or this, while someone is still picking a source (ms).
pub const HOLD_PICK_MAX_MS: i64 = 5 * 60_000;
/// In a room that doesn't wait, a play starts at most this long after whoever pressed it has loaded (ms).
pub const SKIP_HOLD_MS: i64 = 500;
/// Statuses this soon after a state change aren't judged for "max time difference" (ms).
pub const DIFF_SETTLE_MS: i64 = 1_500;
/// With "remember the host", an Only-the-host room drops its title after the host has been gone this long (ms).
pub const HOST_GONE_DROP_MS: i64 = 5 * 60_000;
/// Seconds.
const SAME_SPOT_S: f64 = 1.0;
/// Margin added to the slowest member's delay for scheduled starts (ms).
const START_MARGIN_MS: f64 = 30.0;
pub const MAX_LEAD_MS: i64 = 500;
/// The same for speed changes, which also wait for the slowest player to apply them.
pub const MAX_RATE_LEAD_MS: i64 = 500;
/// Assumed delay of a member that hasn't reported one (ms).
const DEFAULT_DELAY_MS: f64 = 60.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PlayState {
    pub paused: bool,
    pub pos: f64,
    /// Server ms when `pos` was true; in the future while playing = a scheduled start.
    pub at: i64,
    pub rate: f64,
    /// The speed until `at`, for a speed change still to come.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prev: Option<f64>,
    pub seq: i64,
    /// Paused until everyone has loaded ("wait for everyone").
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hold: bool,
    /// Waiting for someone behind to catch up ("max time difference").
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub catchup: bool,
    /// A short hold in a room that doesn't wait: nobody is shown a wait.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub brief: bool,
}

impl PlayState {
    pub fn new(now: i64) -> Self {
        Self {
            paused: true,
            pos: 0.0,
            at: now,
            rate: 1.0,
            prev: None,
            seq: 0,
            hold: false,
            catchup: false,
            brief: false,
        }
    }

    pub fn expected(&self, now: i64) -> f64 {
        let rate = if self.rate > 0.0 { self.rate } else { 1.0 };
        if self.paused {
            // a pause still to come: playing until then
            return if now < self.at {
                self.pos - (self.at - now) as f64 / 1000.0 * rate
            } else {
                self.pos
            };
        }
        if now <= self.at {
            // a start stays put until then; a speed change runs at the old speed
            return self
                .prev
                .map_or(self.pos, |p| self.pos - (self.at - now) as f64 / 1000.0 * p);
        }
        self.pos + (now - self.at) as f64 / 1000.0 * rate
    }
}

/// Never a stream or addon URL: with debrid those carry API keys.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Media {
    pub key: String,
    pub title: String,
    pub src: Vec<String>,
}

/// Whose dropping out pauses the room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PauseWhen {
    Off,
    Host,
    Anyone,
}

impl PauseWhen {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(Self::Off),
            "host" => Some(Self::Host),
            "anyone" => Some(Self::Anyone),
            _ => None,
        }
    }
}

/// Whose loading the room waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Wait {
    Everyone,
    Host,
    Off,
}

impl Wait {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "everyone" => Some(Self::Everyone),
            "host" => Some(Self::Host),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// Why a member won't follow the room's title.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cant {
    /// None of their addons can open it.
    Open,
    /// Their player failed the stream.
    Play,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Shared,
    Host,
}

pub(crate) struct Member {
    /// Derived from the secret id, safe to show.
    pub id: String,
    pub name: String,
    /// Join order, kept across reconnects.
    pub order: u64,
    pub conn: u64,
    pub out: Outlet,
    /// A closed connection keeps its slot for a moment.
    pub connected: bool,
    /// Loaded from a snapshot and not back yet: keeps the slot for RESTORE_GRACE_MS.
    pub restored: bool,
    pub last_seen: i64,
    pub key: String,
    pub in_player: bool,
    pub paused: bool,
    pub buf: bool,
    pub drift: Option<f64>,
    /// The room's `seq` when `drift` was measured. Not saved: -1 after a restore.
    pub drift_seq: i64,
    pub avatar: Option<Value>,
    /// In the player on the room's title.
    pub watching: bool,
    /// Seconds; 0 = unknown.
    pub dur: f64,
    /// -1: none.
    pub ready_seq: i64,
    /// On the title page, picking a source.
    pub picking: bool,
    /// Can't follow the room's title: never waited for.
    pub cant: Option<Cant>,
    /// On their way to the room's titles: a new title waits for them.
    pub follow: bool,
    /// Reported one-way delay (ms).
    pub delay: Option<f64>,
    /// Reported time their player takes to apply a new speed (ms).
    pub rate_lag: Option<f64>,
    pub start_lag: Option<f64>,
    pub stop_lag: Option<f64>,
    /// The id of their last press, told back in their `sync`, so after a reconnect they know whether it arrived.
    pub last_press: String,
    /// Their address, hashed, when it tells viewers apart. Not saved.
    pub viewer: Option<[u8; 16]>,
}

/// Members the room waits for before it plays.
pub(crate) struct Hold {
    pub waiting: Vec<String>,
    pub since: i64,
    /// A catch-up wait: no time limit, nobody else joins it.
    pub catchup: bool,
    /// In a room that doesn't wait: held only until shortly after this member (who pressed) has loaded.
    pub skipper: Option<String>,
}

pub(crate) struct Room {
    /// The room's tag: the server never learns its code.
    pub code: String,
    /// For checking members' proofs of the code.
    pub stored_key: Key,
    pub server_key: Key,
    pub host: String,
    pub mode: Mode,
    pub pause_when: PauseWhen,
    pub wait: Wait,
    /// Seconds; 0 = off.
    pub max_diff: f64,
    /// Seconds behind before members catch up.
    pub catchup_at: f64,
    /// Seconds ahead before members slow down.
    pub ahead_at: f64,
    /// Nobody takes over from a host who's gone.
    pub remember_host: bool,
    /// The most members the room takes (the server's limit may be lower).
    pub size: u32,
    /// Limits how many members may join from one address, when the server doesn't already.
    pub guard: bool,
    /// The network that opened it, hashed, when it tells networks apart. Not saved.
    pub site: Option<[u8; 16]>,
    /// Members the room went on without; not waited for again until back within the max or re-aligned.
    pub excused: Vec<String>,
    pub hold: Option<Hold>,
    pub state: PlayState,
    /// The `seq` of the room's last jump (a skip or a new title). Not saved.
    pub moved_seq: i64,
    pub media: Media,
    pub members: HashMap<String, Member>,
    pub dirty: bool,
    pub last_view: Option<RoomView>,
    pub empty_since: Option<i64>,
    pub host_gone_since: Option<i64>,
    /// Loaded from a snapshot, nobody back yet: closes as soon as the saved slots expire.
    pub restored: bool,
    /// When the play state last changed (a scheduled start's `at` is later).
    pub changed_at: i64,
}

impl Member {
    /// Their last status, sent since the room's last jump, shows them loaded within a second of its position.
    fn loaded_at_spot(&self, moved_seq: i64) -> bool {
        self.drift_seq >= moved_seq && self.drift.is_some_and(|d| d.abs() < SAME_SPOT_S) && !self.buf
    }
}

/// 0 under 0.15 s, else tenths, so tiny changes don't churn the view.
fn shown_drift(d: f64) -> f64 {
    if d.abs() < 0.15 { 0.0 } else { (d * 10.0).round() / 10.0 }
}

impl Room {
    /// With the default rules; the creator's are set after.
    pub fn new(code: String, (stored_key, server_key): (Key, Key), host: String, now: i64) -> Self {
        Self {
            code,
            stored_key,
            server_key,
            host,
            mode: Mode::Shared,
            pause_when: PauseWhen::Anyone,
            wait: Wait::Off,
            max_diff: 0.0,
            catchup_at: DEFAULT_CATCHUP_S,
            ahead_at: DEFAULT_AHEAD_S,
            remember_host: false,
            size: DEFAULT_SIZE,
            guard: true,
            site: None,
            excused: Vec::new(),
            hold: None,
            state: PlayState::new(now),
            moved_seq: 0,
            media: Media::default(),
            members: HashMap::new(),
            dirty: true,
            last_view: None,
            empty_since: None,
            host_gone_since: None,
            restored: false,
            changed_at: now,
        }
    }

    // --- what everyone sees

    fn build_view(&self) -> RoomView {
        let mut ms: Vec<&Member> = self.members.values().collect();
        ms.sort_by_key(|m| m.order);
        RoomView {
            code: self.code.clone(),
            mode: self.mode,
            pause_when: self.pause_when,
            wait: self.wait,
            max_diff: self.max_diff,
            catchup_at: self.catchup_at,
            ahead_at: self.ahead_at,
            remember_host: self.remember_host,
            size: self.size,
            guard: self.guard,
            host_gone: self.host_gone_since,
            drop_at: self.drop_at(),
            excused: self.excused.clone(),
            waiting: self.hold.as_ref().map(|h| h.waiting.clone()).unwrap_or_default(),
            host_id: self.host.clone(),
            media: self.media.clone(),
            members: ms
                .iter()
                .map(|m| MemberView {
                    id: m.id.clone(),
                    name: m.name.clone(),
                    host: m.id == self.host,
                    in_player: m.in_player,
                    pick: m.picking,
                    cant: m.cant,
                    paused: m.paused,
                    buf: m.buf,
                    same: !m.key.is_empty() && m.key == self.media.key,
                    drift: m.drift.map(shown_drift),
                    avatar: m.avatar.clone(),
                })
                .collect(),
            rv: 0,
        }
    }

    /// The view if it changed since last sent, with the next version number.
    fn take_view_update(&mut self) -> Option<RoomView> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        let mut view = self.build_view();
        match &self.last_view {
            Some(last) => {
                view.rv = last.rv;
                if *last == view {
                    return None;
                }
                view.rv += 1;
            }
            None => view.rv = 1,
        }
        self.last_view = Some(view.clone());
        Some(view)
    }

    pub fn current_view(&mut self) -> RoomView {
        if let Some(v) = self.take_view_update() {
            self.broadcast(&ServerMsg::Room(&v));
        }
        self.last_view.clone().expect("a view exists once taken")
    }

    pub fn broadcast(&self, msg: &ServerMsg) {
        let b = encode(msg);
        for m in self.members.values() {
            m.out.send(&b);
        }
    }

    pub fn flush_view(&mut self) {
        if let Some(v) = self.take_view_update() {
            self.broadcast(&ServerMsg::Room(&v));
        }
    }

    pub fn view_changed(&mut self) {
        self.dirty = true;
        self.flush_view();
    }

    /// The play state to everyone, with the view if it changed too.
    pub fn broadcast_state(&mut self, action: &str, by: (&str, &str), now: i64) {
        self.broadcast_press(action, by, "", now);
    }

    /// A state a member's press caused, carrying its id.
    pub fn broadcast_press(&mut self, action: &str, (by, by_id): (&str, &str), press: &str, now: i64) {
        self.changed_at = now;
        let view = self.take_view_update();
        let waiting = self.hold.as_ref().map(|h| h.waiting.clone());
        let msg = ServerMsg::State {
            state: &self.state,
            action,
            by,
            by_id,
            press,
            srv: now,
            waiting: waiting.as_deref(),
            room: view.as_ref(),
        };
        self.broadcast(&msg);
    }

    /// State and full view for one member (`sync`, or `revert` after a refused change).
    pub fn sync_member(&mut self, id: &str, action: &str, now: i64) {
        let view = self.current_view();
        let press = self.members.get(id).map(|m| m.last_press.clone()).unwrap_or_default();
        let waiting = self.hold.as_ref().map(|h| h.waiting.clone());
        let msg = ServerMsg::State {
            state: &self.state,
            action,
            by: "",
            by_id: "",
            press: &press,
            srv: now,
            waiting: waiting.as_deref(),
            room: Some(&view),
        };
        if let Some(m) = self.members.get(id) {
            m.out.send(&encode(&msg));
        }
    }

    // --- scheduled starts

    /// How far ahead a play starts: the slowest member's delay and start time, plus a margin, capped.
    pub fn start_lead(&self) -> i64 {
        self.lead(|m| m.start_lag.unwrap_or(0.0), MAX_LEAD_MS)
    }

    /// How far ahead a pause comes: as a start, with the time each player takes to stop.
    pub fn stop_lead(&self) -> i64 {
        self.lead(|m| m.stop_lag.unwrap_or(0.0), MAX_LEAD_MS)
    }

    /// How far ahead a speed change comes: as a start, plus the time each player takes to apply it.
    pub fn rate_lead(&self) -> i64 {
        self.lead(|m| m.rate_lag.unwrap_or(0.0), MAX_RATE_LEAD_MS)
    }

    fn lead(&self, extra: impl Fn(&Member) -> f64, max: i64) -> i64 {
        let watching: Vec<&Member> = self
            .members
            .values()
            .filter(|m| m.connected && (m.watching || m.in_player))
            .collect();
        if watching.is_empty() {
            return 0;
        }
        let worst = watching
            .iter()
            .map(|m| m.delay.unwrap_or(DEFAULT_DELAY_MS) + extra(m))
            .fold(0.0_f64, f64::max);
        ((worst + START_MARGIN_MS).ceil() as i64).min(max)
    }

    // --- rules

    /// A member stopped watching. If covered by the rule, pause at the position they were last heard
    /// at (unless someone changed playback since). Leaving near the end is finishing.
    pub fn dropout(&mut self, id: &str, name: &str, heard: i64, now: i64, dur: f64) {
        let covered = match self.pause_when {
            PauseWhen::Off => false,
            PauseWhen::Host => id == self.host,
            PauseWhen::Anyone => true,
        } || (id == self.host && self.host_kept());
        // picking another source during a wait: still waited for
        let coming = !self.state.brief && self.members.get(id).is_some_and(|m| m.picking);
        if !covered || (self.state.paused && (self.hold.is_none() || coming)) || self.media.key.is_empty() {
            return;
        }
        let at = if self.changed_at <= heard { heard.min(now) } else { now };
        if dur > 0.0 && self.state.expected(at) >= dur - FINISHED_S {
            debug!("room {}: a member finished the title", short(&self.code));
            return;
        }
        // a wait becomes a pause
        if self.hold.take().is_some() {
            self.state.hold = false;
            self.state.catchup = false;
            self.state.brief = false;
            self.dirty = true;
        }
        self.state.pos = clamp_pos(self.state.expected(at));
        self.state.paused = true;
        self.state.at = now;
        self.state.prev = None;
        self.state.seq += 1;
        debug!("room {}: a member dropped out, room paused", short(&self.code));
        self.broadcast_state("away", (name, id), now);
    }

    /// After a change from `old`: a jump makes everyone's last status stale for "loaded here".
    pub fn note_jump(&mut self, old: &PlayState, now: i64) {
        if (self.state.pos - old.expected(now)).abs() >= SAME_SPOT_S {
            self.moved_seq = self.state.seq;
        }
    }

    /// Holds a new play until those it waits for have loaded. `fresh`: a new title, announced by `presser` once their
    /// player had started it (so they've loaded it). `presser`: who started the play.
    /// "Everyone" waits for everyone, "Only the host" for the host; otherwise the room holds briefly for the presser,
    /// so those who load in time start together. Alone, the room always waits for your own player.
    /// Returns whether the room holds.
    pub fn begin_hold(&mut self, old: &PlayState, fresh: bool, presser: Option<&str>, now: i64) -> bool {
        if self.state.paused {
            return false;
        }
        let full = self.wait == Wait::Everyone || self.members.len() <= 1;
        let pos = clamp_pos(self.state.expected(now));
        let same_spot = !fresh && (pos - old.expected(now)).abs() < SAME_SPOT_S;
        let mut waiting: Vec<(u64, String)> = self
            .members
            .values()
            // a new title waits for everyone in a player or following; otherwise those watching. Pickers too.
            .filter(|m| (m.picking || if fresh { m.in_player || m.follow } else { m.watching }) && m.cant.is_none())
            // a play where the room already was doesn't wait for those loaded there
            .filter(|m| !(same_spot && (m.ready_seq == old.seq || m.loaded_at_spot(self.moved_seq))))
            .filter(|m| !(fresh && presser == Some(m.id.as_str())))
            .map(|m| (m.order, m.id.clone()))
            .collect();
        let host_only = !full && self.wait == Wait::Host && waiting.iter().any(|(_, id)| *id == self.host);
        if host_only {
            waiting.retain(|(_, id)| *id == self.host);
        }
        let brief = !full && !host_only;
        // a brief hold is only for someone who pressed and hasn't loaded yet
        if waiting.is_empty() || (brief && !presser.is_some_and(|p| waiting.iter().any(|(_, id)| id == p))) {
            return false;
        }
        waiting.sort();
        self.state.pos = pos;
        self.state.at = now;
        self.state.prev = None;
        self.state.paused = true;
        self.state.hold = true;
        self.state.brief = brief;
        self.hold = Some(Hold {
            waiting: waiting.into_iter().map(|(_, id)| id).collect(),
            since: now,
            catchup: false,
            skipper: if brief { presser.map(str::to_string) } else { None },
        });
        self.dirty = true;
        true
    }

    /// Ends a hold: everyone starts together from the held position.
    pub fn release(&mut self, now: i64) {
        self.release_at(now, now + self.start_lead());
    }

    fn release_at(&mut self, now: i64, at: i64) {
        if self.hold.take().is_none() {
            return;
        }
        self.state.paused = false;
        self.state.hold = false;
        self.state.catchup = false;
        self.state.brief = false;
        self.state.at = at;
        self.state.prev = None;
        self.state.seq += 1;
        self.dirty = true;
        self.broadcast_state("resume", ("", ""), now);
    }

    /// Drops whoever has loaded or left, and releases once nobody is left or time is up.
    pub fn check_hold(&mut self, now: i64) {
        let Some(h) = &mut self.hold else { return };
        let before = h.waiting.len();
        let (members, seq, catchup, brief) = (&self.members, self.state.seq, h.catchup, h.skipper.is_some());
        h.waiting.retain(|id| {
            members.get(id).is_some_and(|m| {
                // no time limit on catching up: only while they still watch the title
                let here = if catchup || brief {
                    m.watching
                } else {
                    m.in_player || m.picking || m.follow
                };
                here && m.cant.is_none() && m.ready_seq != seq
            })
        });
        if h.waiting.len() != before {
            self.dirty = true;
        }
        let picking = h.waiting.iter().any(|id| members.get(id).is_some_and(|m| m.picking));
        let limit = if h.catchup {
            i64::MAX // waits until they've caught up, or someone presses Start now / play
        } else if picking {
            HOLD_PICK_MAX_MS
        } else {
            HOLD_MAX_MS
        };
        if h.waiting.is_empty() || now - h.since > limit {
            self.release(now);
        } else if let Some(s) = &h.skipper
            && !h.waiting.contains(s)
        {
            // the presser has loaded: start shortly, with whoever has loaded by then
            let at = now + self.start_lead().max(SKIP_HOLD_MS);
            self.release_at(now, at);
        }
    }

    /// "Max time difference": someone too far behind makes the room wait for them.
    pub fn check_diff(&mut self, id: &str, name: &str, at: i64, now: i64) {
        // alone: never waits
        if self.max_diff <= 0.0 || self.members.len() <= 1 {
            return;
        }
        let Some(d) = self
            .members
            .get(id)
            .filter(|m| m.watching && m.cant.is_none())
            .and_then(|m| m.drift)
        else {
            return;
        };
        if let Some(i) = self.excused.iter().position(|e| e == id) {
            if d >= -self.max_diff {
                self.excused.remove(i);
            }
            return;
        }
        if d >= -self.max_diff || self.hold.is_some() || self.state.paused || at - self.state.at < DIFF_SETTLE_MS {
            return;
        }
        let max = self.max_diff;
        let excused = &self.excused;
        let mut behind: Vec<(u64, String)> = self
            .members
            .values()
            .filter(|m| m.watching && m.cant.is_none() && m.drift.is_some_and(|x| x < -max) && !excused.contains(&m.id))
            .map(|m| (m.order, m.id.clone()))
            .collect();
        behind.sort();
        // a pause, scheduled like one
        let at = now + self.stop_lead();
        self.state.pos = clamp_pos(self.state.expected(at));
        self.state.at = at;
        self.state.prev = None;
        self.state.paused = true;
        self.state.hold = true;
        self.state.catchup = true;
        self.state.brief = false;
        self.state.seq += 1;
        self.hold = Some(Hold {
            waiting: behind.into_iter().map(|(_, id)| id).collect(),
            since: now,
            catchup: true,
            skipper: None,
        });
        self.dirty = true;
        debug!("room {}: waiting for a member to catch up", short(&self.code));
        self.broadcast_state("catchup", (name, id), now);
    }

    /// During a wait, a latecomer (picking a source, or arriving unloaded) is waited for too, if the rule covers them.
    pub fn join_hold(&mut self, id: &str, eligible: bool, ready_seq: i64) {
        let seq = self.state.seq;
        let covered = match self.wait {
            Wait::Everyone => true,
            Wait::Host => id == self.host,
            Wait::Off => false,
        };
        if let Some(h) = &mut self.hold
            && !h.catchup
            && (covered || h.skipper.is_some() || self.members.len() <= 1)
            && eligible
            && ready_seq != seq
            && !h.waiting.iter().any(|w| w == id)
        {
            h.waiting.push(id.to_string());
            self.dirty = true;
        }
    }

    /// Someone started watching mid-play: wait for them to load, if the rule covers them.
    pub fn hold_for_newcomer(&mut self, (name, id): (&str, &str), now: i64) {
        let covered = match self.wait {
            Wait::Everyone => true,
            Wait::Host => id == self.host,
            Wait::Off => false,
        };
        if !covered || self.state.paused || self.hold.is_some() {
            return;
        }
        let old = self.state;
        self.state.seq += 1;
        if self.begin_hold(&old, false, None, now) {
            // a pause, scheduled like one
            self.state.at = now + self.stop_lead();
            self.state.pos = clamp_pos(old.expected(self.state.at));
            self.broadcast_state("wait", (name, id), now);
        } else {
            self.state = old;
        }
    }

    /// Makes host the longest-present member after the grace period (or at once if there's no host),
    /// unless the room remembers its host.
    pub fn fix_host(&mut self, now: i64, grace: i64) -> bool {
        if self.members.is_empty() || self.members.contains_key(&self.host) || self.remember_host {
            return false;
        }
        if let Some(since) = self.host_gone_since
            && now - since <= grace
        {
            return false;
        }
        let best = self.members.values().min_by_key(|m| m.order).map(|m| m.id.clone());
        if let Some(id) = best {
            self.host = id;
            self.host_gone_since = None;
            return true;
        }
        false
    }

    /// Removes a member: a dropout if watching, and the host role moves on after the grace period.
    pub fn remove_member(&mut self, id: &str, now: i64) {
        let Some(gone) = self.members.remove(id) else { return };
        self.excused.retain(|e| e != id);
        debug!(
            "room {}: a member left ({} in the room)",
            short(&self.code),
            self.members.len()
        );
        // a remembered host nobody else can stand in for pauses the room, wherever they were
        if gone.watching || (id == self.host && self.host_kept()) {
            self.dropout(id, &gone.name, gone.last_seen, now, gone.dur);
        }
        self.check_hold(now);
        if self.host == id {
            self.host_gone_since = Some(now);
        }
        if self.members.is_empty() {
            self.empty_since = Some(now);
        }
        self.view_changed();
    }

    /// "Remember the host" in an Only-the-host room: without the host, nobody can control playback.
    pub fn host_kept(&self) -> bool {
        self.remember_host && self.mode == Mode::Host
    }

    /// When the room drops its title if the host stays gone.
    pub fn drop_at(&self) -> Option<i64> {
        let since = self.host_gone_since?;
        (self.host_kept() && !self.media.key.is_empty() && !self.members.contains_key(&self.host))
            .then_some(since + HOST_GONE_DROP_MS)
    }

    /// The host has been gone too long: the room no longer has a title, and everyone's player is their own.
    pub fn drop_title(&mut self, now: i64) {
        if self.drop_at().is_none_or(|at| now < at) {
            return;
        }
        self.media = Media::default();
        self.hold = None;
        self.excused.clear();
        self.state = PlayState {
            seq: self.state.seq + 1,
            ..PlayState::new(now)
        };
        self.moved_seq = self.state.seq;
        for m in self.members.values_mut() {
            m.watching = false;
            m.dur = 0.0;
        }
        self.dirty = true;
        debug!(
            "room {}: the host stayed away, the room dropped its title",
            short(&self.code)
        );
        self.broadcast_state("end", ("", ""), now);
    }
}
