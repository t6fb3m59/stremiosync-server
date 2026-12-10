// SPDX-License-Identifier: AGPL-3.0-or-later
//! Room time: positions over time, and plays that start together (scheduled starts).

use super::*;
use crate::hub::{MAX_LEAD_MS, MAX_RATE_LEAD_MS, PlayState};

#[test]
fn expected_position() {
    let mut s = PlayState {
        paused: false,
        pos: 100.0,
        at: 1000,
        rate: 1.0,
        prev: None,
        seq: 0,
        hold: false,
        catchup: false,
        brief: false,
    };
    assert_eq!(s.expected(3000), 102.0);
    // a scheduled start: until then, it stays where it starts
    assert_eq!(s.expected(900), 100.0);
    // a scheduled speed change: until then, the old speed
    s.prev = Some(2.0);
    assert_eq!(s.expected(500), 99.0);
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
    // the pause comes MAX_LEAD_MS later too
    assert_eq!(last_of(&drain(&mut rg), "state")["state"]["at"], 2400 + MAX_LEAD_MS);
    send(&hub, &host, r#"{"t":"play","pos":20.5,"at":3000}"#, 3000);
    assert_eq!(last_of(&drain(&mut rg), "state")["state"]["at"], 3000 + MAX_LEAD_MS);
}

#[test]
fn alone_a_play_is_scheduled_by_the_players_own_start_time() {
    let hub = Hub::new(None);
    let (s, mut r) = join(&hub, r#"{"t":"hello","v":4,"create":true}"#, 0);
    send(
        &hub,
        &s,
        r#"{"t":"media","key":"tt1","pos":0,"paused":true,"at":100}"#,
        100,
    );
    send(
        &hub,
        &s,
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"pos":0,"at":150,"d":20,"pl":100}"#,
        150,
    );
    send(&hub, &s, r#"{"t":"play","pos":0,"at":200}"#, 200);
    // its delay, plus the time its player takes to start, plus the margin
    assert_eq!(last_of(&drain(&mut r), "state")["state"]["at"], 350);
}

#[test]
fn skips_and_pauses_keep_the_moment_they_were_made() {
    let (hub, host, _guest, mut rg) = watching_room("off");
    send(&hub, &host, r#"{"t":"pause","pos":40,"at":1800}"#, 1800);
    send(&hub, &host, r#"{"t":"seek","pos":50,"at":1900}"#, 2000);
    assert_eq!(last_of(&drain(&mut rg), "state")["state"]["at"], 1900);
    // a timestamp from the future (or too old) is replaced by the server's own
    send(&hub, &host, r#"{"t":"pause","pos":51,"at":9000}"#, 2100);
    assert_eq!(last_of(&drain(&mut rg), "state")["state"]["at"], 2100);
}

#[test]
fn a_speed_change_is_scheduled_like_a_start() {
    let (hub, host, guest, mut rg) = watching_room("off");
    // playing since 1000 at 10 s; at 3000 the host picks 1.5x. Nobody has reported a delay yet: 60 + 30 ms ahead
    send(&hub, &host, r#"{"t":"rate","pos":12.03,"at":3000,"rate":1.5}"#, 3000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["action"], "rate");
    assert_eq!(st["state"]["at"], 3090);
    assert_eq!(st["state"]["prev"], 1.0);
    let s = hub.lock().rooms[&host.code].state;
    assert!((s.pos - 12.09).abs() < 1e-9 && s.rate == 1.5 && !s.paused);
    // the old speed until then, the new one after
    assert!((s.expected(3000) - 12.0).abs() < 1e-9);
    assert!((s.expected(5090) - 15.09).abs() < 1e-9);
    // another change before it lands replaces it, from where the room will be
    send(&hub, &host, r#"{"t":"rate","at":3050,"rate":2}"#, 3050);
    let s = hub.lock().rooms[&host.code].state;
    assert_eq!((s.at, s.prev, s.rate), (3140, Some(1.5), 2.0));
    assert!((s.pos - (12.09 + 0.05 * 1.5)).abs() < 1e-9);
    // a pause ends it: no speed change left to come. It comes 90 ms later, at 2x by then
    send(&hub, &host, r#"{"t":"pause","pos":12.2,"at":3200}"#, 3200);
    let st = last_of(&drain(&mut rg), "state");
    assert!(st["state"].get("prev").is_none());
    // paused, the speed just changes
    send(&hub, &host, r#"{"t":"rate","at":3300,"rate":1}"#, 3300);
    drain(&mut rg);
    let s = hub.lock().rooms[&host.code].state;
    assert_eq!((s.at, s.prev, s.rate), (3290, None, 1.0));
    assert!((s.pos - 12.38).abs() < 1e-9);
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

#[test]
fn a_speed_change_before_a_start_starts_at_it() {
    let (hub, host, guest, mut rg) = watching_room("off");
    send(&hub, &host, r#"{"t":"pause","pos":20,"at":2000}"#, 2000);
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"pos":20,"at":2050}"#,
        2050,
    );
    send(&hub, &host, r#"{"t":"play","pos":20,"at":2100}"#, 2100);
    drain(&mut rg);
    send(&hub, &host, r#"{"t":"rate","at":2120,"rate":2}"#, 2120);
    let s = hub.lock().rooms[&host.code].state;
    assert_eq!((s.at, s.prev, s.rate, s.pos), (2190, None, 2.0, 20.0));
}

#[test]
fn a_speed_change_waits_for_the_slowest_player_to_apply_it() {
    let (hub, host, guest, mut rg) = watching_room("off");
    send(
        &hub,
        &host,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":11,"d":20,"sl":0}"#,
        2000,
    );
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":11,"d":40,"sl":250}"#,
        2000,
    );
    drain(&mut rg);
    send(&hub, &host, r#"{"t":"rate","at":3000,"rate":2}"#, 3000);
    assert_eq!(last_of(&drain(&mut rg), "state")["state"]["at"], 3000 + 40 + 250 + 30);
    // a play doesn't wait for it
    assert_eq!(hub.lock().rooms[&host.code].start_lead(), 40 + 30);
    // capped, like starts, but further
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":21,"d":300,"sl":400}"#,
        4200,
    );
    send(&hub, &host, r#"{"t":"rate","at":4300,"rate":1}"#, 4300);
    assert_eq!(
        last_of(&drain(&mut rg), "state")["state"]["at"],
        4300 + MAX_RATE_LEAD_MS
    );
}
