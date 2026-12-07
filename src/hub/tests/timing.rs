// SPDX-License-Identifier: AGPL-3.0-or-later
//! Room time: positions over time, and plays that start together (scheduled starts).

use super::*;
use crate::hub::{MAX_LEAD_MS, PlayState};

#[test]
fn expected_position() {
    let mut s = PlayState {
        paused: false,
        pos: 100.0,
        at: 1000,
        rate: 1.0,
        seq: 0,
        hold: false,
        catchup: false,
    };
    assert_eq!(s.expected(3000), 102.0);
    // a scheduled start: until then, it stays where it starts
    assert_eq!(s.expected(900), 100.0);
    s.paused = true;
    assert_eq!(s.expected(3000), 100.0);
}

#[test]
fn a_play_starts_together_after_the_slowest_members_delay() {
    let (hub, host, guest, mut rg) = watching_room("off");
    send(&hub, &host, r#"{"t":"pause","pos":20,"at":2000}"#, 2000);
    // they report how long the room's messages take to reach them (one way plus jitter)
    send(
        &hub,
        &host,
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"pos":20,"d":12}"#,
        2100,
    );
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"pos":20,"d":85}"#,
        2100,
    );
    drain(&mut rg);
    send(&hub, &host, r#"{"t":"play","pos":20,"at":2200}"#, 2200);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["state"]["at"], 2200 + 85 + 30);
    // a very slow member doesn't hold everyone back by more than MAX_LEAD_MS
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":20,"d":900}"#,
        2300,
    );
    send(&hub, &host, r#"{"t":"pause","pos":20,"at":2400}"#, 2400);
    send(&hub, &host, r#"{"t":"play","pos":20,"at":2500}"#, 2500);
    assert_eq!(last_of(&drain(&mut rg), "state")["state"]["at"], 2500 + MAX_LEAD_MS);
}

#[test]
fn alone_a_play_starts_at_once() {
    let hub = Hub::new(None);
    let (s, mut r) = join(&hub, r#"{"t":"hello","v":1,"create":true}"#, 0);
    send(
        &hub,
        &s,
        r#"{"t":"media","key":"tt1","pos":0,"paused":true,"at":100}"#,
        100,
    );
    send(
        &hub,
        &s,
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"pos":0,"at":150}"#,
        150,
    );
    send(&hub, &s, r#"{"t":"play","pos":0,"at":200}"#, 200);
    assert_eq!(last_of(&drain(&mut r), "state")["state"]["at"], 200);
}

#[test]
fn skips_and_pauses_keep_the_moment_they_were_made() {
    let (hub, host, _guest, mut rg) = watching_room("off");
    send(&hub, &host, r#"{"t":"seek","pos":50,"at":1900}"#, 2000);
    assert_eq!(last_of(&drain(&mut rg), "state")["state"]["at"], 1900);
    // a timestamp from the future (or too old) is replaced by the server's own
    send(&hub, &host, r#"{"t":"pause","pos":51,"at":9000}"#, 2100);
    assert_eq!(last_of(&drain(&mut rg), "state")["state"]["at"], 2100);
}

#[test]
fn the_room_pace_changes_from_where_it_was() {
    let (hub, host, guest, mut rg) = watching_room("off");
    // playing since 1000 at 10 s; at 3000 the host picks 1.5x: from 12 s on, at 1.5x
    send(&hub, &host, r#"{"t":"rate","pos":12.03,"at":3000,"rate":1.5}"#, 3000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["action"], "rate");
    assert_eq!(
        (
            st["state"]["pos"].as_f64(),
            st["state"]["rate"].as_f64(),
            st["state"]["paused"].as_bool()
        ),
        (Some(12.0), Some(1.5), Some(false))
    );
    assert_eq!(hub.lock().rooms[&host.code].state.expected(5000), 15.0);
    // anything outside Stremio's range is ignored; 4x (its top speed) is fine
    send(&hub, &host, r#"{"t":"rate","pos":0,"at":5000,"rate":9}"#, 5000);
    assert!(no_state(&drain(&mut rg)));
    send(&hub, &host, r#"{"t":"rate","pos":0,"at":5000,"rate":4}"#, 5000);
    assert_eq!(last_of(&drain(&mut rg), "state")["state"]["rate"], 4.0);
    // a guest in a Host-only room is refused
    send(&hub, &host, r#"{"t":"mode","mode":"host"}"#, 5100);
    drain(&mut rg);
    send(&hub, &guest, r#"{"t":"rate","pos":0,"at":5200,"rate":2}"#, 5200);
    let msgs = drain(&mut rg);
    assert!(last_of(&msgs, "denied").is_object());
    assert_eq!(last_of(&msgs, "state")["state"]["rate"], 4.0);
}
