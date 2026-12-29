// SPDX-License-Identifier: AGPL-3.0-or-later
//! The room rules: pause when someone drops out, wait for everyone to load, max time difference.

use serde_json::{Value, json};

use super::*;
use crate::hub::msg::ClientMsg;
use crate::hub::{HOLD_MAX_MS, Hub, JoinError, OFFLINE_MS, Outlet};

// ---------------------------------------------------------------- pause when someone drops out

#[test]
fn host_leaving_the_player_pauses_the_room() {
    let (hub, host, _guest, mut rg) = watching_room("anyone");
    drain(&mut rg);
    send(&hub, &host, r#"{"t":"media","key":""}"#, 4000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["action"], "away");
    assert_eq!(st["state"]["paused"], true);
    assert_eq!(st["state"]["pos"], 13.0); // where playback had got to
}

#[test]
fn pause_when_someone_drops_out() {
    // anyone: a guest leaving the player pauses everyone, where playback had got to
    let (hub, _host, guest, mut rg) = watching_room("anyone");
    drain(&mut rg);
    send(&hub, &guest, r#"{"t":"status","key":"","inPlayer":false}"#, 4000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["action"].as_str(), st["by"].as_str(), st["state"]["pos"].as_f64()),
        (Some("away"), Some("Gus"), Some(13.0))
    );
    // host: only the host counts
    let (hub, host, guest, mut rg) = watching_room("host");
    drain(&mut rg);
    send(&hub, &guest, r#"{"t":"status","key":"","inPlayer":false}"#, 4000);
    assert!(no_state(&drain(&mut rg)));
    send(&hub, &host, r#"{"t":"media","key":""}"#, 5000);
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "away");
    // off: nobody does
    let (hub, host, _guest, mut rg) = watching_room("off");
    drain(&mut rg);
    send(&hub, &host, r#"{"t":"media","key":""}"#, 4000);
    assert!(no_state(&drain(&mut rg)));
}

#[test]
fn dropping_out_by_going_silent_or_leaving() {
    // gone silent while watching (crash, frozen app, lost network): paused after OFFLINE_MS
    let (hub, host, _guest, mut rg) = watching_room("anyone");
    send(&hub, &host, r#"{"t":"ping"}"#, 1000 + OFFLINE_MS);
    drain(&mut rg);
    hub.tick(1000 + OFFLINE_MS);
    assert!(no_state(&drain(&mut rg)));
    hub.tick(1001 + OFFLINE_MS);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["action"], "away");
    // paused where the room was when the guest was last heard from (at 1 s: 10 s in), not 3 s later
    assert_eq!(st["state"]["pos"], 10.0);

    // leaving on purpose while watching
    let (hub, host, guest, _rg) = watching_room("anyone");
    let (_o, mut ro) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"oooooooo"}}"#, host.code),
        2000,
    );
    drain(&mut ro);
    send(&hub, &guest, r#"{"t":"bye"}"#, 3000);
    assert_eq!(last_of(&drain(&mut ro), "state")["action"], "away");
}

#[test]
fn no_rewind_past_someone_elses_change() {
    let (hub, host, _guest, mut rg) = watching_room("anyone");
    // the guest goes silent at 1 s; at 2 s the host seeks to 100 s, loads there, and the room plays on 0.5 s later
    send(&hub, &host, r#"{"t":"seek","pos":100,"at":2000}"#, 2000);
    let seq = last_of(&drain(&mut rg), "state")["state"]["seq"].as_i64();
    status_at(&hub, &host, 100.0, true, seq, 2000);
    send(&hub, &host, r#"{"t":"ping"}"#, 1000 + OFFLINE_MS);
    drain(&mut rg);
    hub.tick(1001 + OFFLINE_MS);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["action"], "away");
    // paused where it is (100 s + 1.501 s since the start), not rewound to before the host's seek
    assert_eq!(st["state"]["pos"], 101.501);
}

#[test]
fn finishing_the_title_is_not_dropping_out() {
    // the guest's player reports a 60 s title; at 13 s in, leaving is still a dropout
    let (hub, _host, guest, mut rg) = watching_room("anyone");
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":11,"dur":60,"at":2000}"#,
        2000,
    );
    drain(&mut rg);
    send(&hub, &guest, r#"{"t":"status","key":"","inPlayer":false}"#, 4000);
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "away");
    // a 20 s title: leaving at 13 s (the last 10 s) is finishing it
    let (hub, _host, guest, mut rg) = watching_room("anyone");
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":11,"dur":20,"at":2000}"#,
        2000,
    );
    drain(&mut rg);
    send(&hub, &guest, r#"{"t":"status","key":"tt2","inPlayer":true}"#, 4000);
    assert!(no_state(&drain(&mut rg)), "the room was paused");
}

#[test]
fn people_who_never_watched_dont_pause_anything() {
    let (hub, host, _guest, mut rg) = watching_room("anyone");
    // someone joins and leaves without ever opening the stream
    let (late, _) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"nnnnnnnn"}}"#, host.code),
        2000,
    );
    send(&hub, &late, r#"{"t":"status","key":"","inPlayer":false}"#, 2500);
    drain(&mut rg);
    hub.leave(&late, 3000);
    // and the host starting a new title isn't everyone else "dropping out" of the old one
    send(
        &hub,
        &host,
        r#"{"t":"media","key":"tt2","pos":0,"paused":false,"at":3500}"#,
        3500,
    );
    let states: Vec<Value> = drain(&mut rg).into_iter().filter(|m| m["t"] == "state").collect();
    assert!(states.iter().all(|m| m["action"] != "away"), "{states:?}");
    assert_eq!(last_of(&states, "state")["action"], "media");
}

// ---------------------------------------------------------------- wait for everyone to load

#[test]
fn waiting_for_everyone_to_load() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    assert_eq!(last_room(&drain(&mut rg))["wait"], "everyone");
    // a skip while playing: held at the new spot until both players have loaded it
    send(&hub, &host, r#"{"t":"seek","pos":300,"at":2000}"#, 2000);
    let msgs = drain(&mut rg);
    let st = last_of(&msgs, "state");
    assert_eq!(
        (
            st["action"].as_str(),
            st["state"]["paused"].as_bool(),
            st["state"]["hold"].as_bool()
        ),
        (Some("seek"), Some(true), Some(true))
    );
    assert_eq!(st["state"]["pos"], 300.0);
    assert_eq!(st["waiting"].as_array().unwrap().len(), 2);
    assert_eq!(last_room(&msgs)["waiting"].as_array().unwrap().len(), 2);
    let seq = st["state"]["seq"].as_i64().unwrap();
    status_at(&hub, &host, 300.0, true, Some(seq), 2500);
    status_at(&hub, &guest, 290.0, true, None, 2900); // still loading
    assert!(no_state(&drain(&mut rg)));
    status_at(&hub, &guest, 300.0, true, Some(seq), 2950);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["paused"].as_bool()),
        (Some("resume"), Some(false))
    );
    assert_eq!(st["state"]["pos"], 300.0); // from where it was held
    assert_eq!(st["state"]["at"], 2950 + DEFAULT_LEAD); // starting together, a moment ahead
    assert!(st["state"].get("hold").is_none());
}

#[test]
fn waiting_only_for_who_needs_to_load() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    send(&hub, &host, r#"{"t":"pause","pos":12,"at":2000}"#, 2000);
    let seq = last_of(&drain(&mut rg), "state")["state"]["seq"].as_i64().unwrap();
    for who in [&host, &guest] {
        status_at(&hub, who, 12.0, true, Some(seq), 2500);
    }
    // play where everyone is already loaded: plays at once
    send(&hub, &host, r#"{"t":"play","pos":12,"at":2600}"#, 2600);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["paused"].as_bool()),
        (Some("play"), Some(false))
    );
    let started = st["state"]["at"].as_i64().unwrap();
    // someone opening the title mid-play is waited for; "go" starts without them
    let (late, mut rn) = join(
        &hub,
        &format!(
            r#"{{"t":"hello","v":5,"room":"{}","id":"nnnnnnnn","name":"Nia"}}"#,
            host.code
        ),
        3600,
    );
    status_at(&hub, &late, 0.0, false, None, 3600);
    let st = last_of(&drain(&mut rn), "state");
    assert_eq!(
        (
            st["action"].as_str(),
            st["by"].as_str(),
            st["state"]["paused"].as_bool()
        ),
        (Some("wait"), Some("Nia"), Some(true))
    );
    // a pause, scheduled like one: where the room will be then
    let at = st["state"]["at"].as_i64().unwrap();
    assert_eq!(at, 3600 + 90);
    let held = 12.0 + (at - started) as f64 / 1000.0;
    assert!((st["state"]["pos"].as_f64().unwrap() - held).abs() < 1e-9);
    send(&hub, &guest, r#"{"t":"go"}"#, 4000);
    let st = last_of(&drain(&mut rn), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["paused"].as_bool()),
        (Some("resume"), Some(false))
    );
    assert!((st["state"]["pos"].as_f64().unwrap() - held).abs() < 1e-9);
}

#[test]
fn a_skip_holds_briefly_in_a_room_that_doesnt_wait() {
    let (hub, host, guest, mut rg) = watching_room("off");
    status_at(&hub, &host, 11.0, false, None, 2000);
    send(&hub, &guest, r#"{"t":"seek","pos":100,"at":2000}"#, 2000);
    let st = last_of(&drain(&mut rg), "state")["state"].clone();
    assert_eq!(
        (st["paused"].as_bool(), st["hold"].as_bool(), st["brief"].as_bool()),
        (Some(true), Some(true), Some(true))
    );
    let seq = st["seq"].as_i64();
    // the host loads first: still held for the one who skipped
    status_at(&hub, &host, 100.0, true, seq, 2300);
    assert!(no_state(&drain(&mut rg)));
    // the skipper loads: everyone starts 0.5 s later, whoever has loaded by then
    hub.tick(2400);
    drain(&mut rg);
    let (o, mut r3) = Outlet::new();
    let late = hub
        .join(
            &hello(&format!(
                r#"{{"t":"hello","v":5,"room":"{}","id":"llllllll","name":"Lu"}}"#,
                host.code
            )),
            o,
            2450,
        )
        .unwrap();
    status_at(&hub, &late, 100.0, true, None, 2450);
    drain(&mut r3);
    status_at(&hub, &guest, 100.0, true, seq, 2500);
    let msgs = drain(&mut rg);
    let st = last_of(&msgs, "state");
    assert_eq!(st["action"], "resume");
    assert_eq!(
        (
            st["state"]["paused"].as_bool(),
            st["state"]["at"].as_i64(),
            st["state"]["brief"].as_bool()
        ),
        (Some(false), Some(3000), None)
    );
}

#[test]
fn a_brief_hold_ends_at_once_when_everyone_has_loaded_and_a_dropout_pauses_it() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    status_at(&hub, &host, 11.0, false, None, 2000);
    send(&hub, &host, r#"{"t":"seek","pos":100,"at":2000}"#, 2000);
    let seq = last_of(&drain(&mut rg), "state")["state"]["seq"].as_i64();
    status_at(&hub, &guest, 100.0, true, seq, 2100);
    status_at(&hub, &host, 100.0, true, seq, 2200);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["action"], "resume");
    assert!(
        st["state"]["at"].as_i64().unwrap() < 2700,
        "started without the extra 0.5 s"
    );

    // someone dropping out during a brief hold pauses the room there
    let (_o, mut ro) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"oooooooo"}}"#, host.code),
        2900,
    );
    send(&hub, &host, r#"{"t":"seek","pos":200,"at":3000}"#, 3000);
    drain(&mut ro);
    send(&hub, &guest, r#"{"t":"bye"}"#, 3100);
    let st = last_of(&drain(&mut ro), "state");
    assert_eq!(st["action"], "away");
    assert_eq!(
        (
            st["state"]["paused"].as_bool(),
            st["state"]["pos"].as_f64(),
            st["state"]["hold"].as_bool()
        ),
        (Some(true), Some(200.0), None)
    );
}

#[test]
fn a_skip_in_a_room_that_waits_is_not_brief() {
    let (hub, host, guest, mut rg) = watching_room("off");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    status_at(&hub, &guest, 11.0, false, None, 2000);
    send(&hub, &host, r#"{"t":"seek","pos":100,"at":2000}"#, 2000);
    let st = last_of(&drain(&mut rg), "state")["state"].clone();
    assert_eq!((st["hold"].as_bool(), st["brief"].as_bool()), (Some(true), None));
    // the skipper loading doesn't start it: everyone is waited for
    status_at(&hub, &host, 100.0, true, st["seq"].as_i64(), 2300);
    hub.tick(3000);
    assert!(no_state(&drain(&mut rg)));
}

#[test]
fn someone_opening_the_title_is_waited_for_even_if_their_first_status_looks_loaded() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    send(&hub, &host, r#"{"t":"pause","pos":12,"at":2000}"#, 2000);
    let seq = last_of(&drain(&mut rg), "state")["state"]["seq"].as_i64().unwrap();
    for who in [&host, &guest] {
        status_at(&hub, who, 12.0, true, Some(seq), 2500);
    }
    send(&hub, &host, r#"{"t":"play","pos":12,"at":2600}"#, 2600);
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "play");
    let (late, _) = join(
        &hub,
        &format!(
            r#"{{"t":"hello","v":5,"room":"{}","id":"nnnnnnnn","name":"Nia"}}"#,
            host.code
        ),
        3000,
    );
    // a player that hasn't said it's loading yet: at the room's spot, playing, not buffering
    status_at(&hub, &late, 13.0, false, None, 3000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["hold"].as_bool()),
        (Some("wait"), Some(true))
    );
    assert_eq!(st["waiting"], json!([late.id.clone()]));
}

#[test]
fn waiting_gives_up_and_follows_new_titles() {
    let (hub, host, _guest, mut rg) = watching_room("anyone");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    // a new title: everyone in a player is waited for, following the host there (the host has loaded it)
    send(
        &hub,
        &host,
        r#"{"t":"media","key":"tt2","pos":0,"paused":false,"at":2000}"#,
        2000,
    );
    let msgs = drain(&mut rg);
    assert_eq!(last_of(&msgs, "state")["state"]["hold"], true);
    assert_eq!(last_room(&msgs)["waiting"], json!([_guest.id.clone()]));
    // nobody reports in: after HOLD_MAX_MS the room plays anyway (both keep talking meanwhile)
    for who in [&host, &_guest] {
        send(&hub, who, r#"{"t":"ping"}"#, 2000 + HOLD_MAX_MS - 1);
    }
    hub.tick(2000 + HOLD_MAX_MS - 1);
    assert!(no_state(&drain(&mut rg)));
    hub.tick(2000 + HOLD_MAX_MS + 1);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["paused"].as_bool()),
        (Some("resume"), Some(false))
    );
}

#[test]
fn waiting_for_someone_picking_a_source() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    // the guest was browsing when the host started the title, following; they go to its page and pick a source
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"","inPlayer":false,"follow":true}"#,
        1800,
    );
    send(
        &hub,
        &host,
        r#"{"t":"media","key":"tt2","pos":0,"paused":false,"at":2000}"#,
        2000,
    );
    let msgs = drain(&mut rg);
    let st = last_of(&msgs, "state");
    assert_eq!(st["state"]["hold"], true);
    assert_eq!(last_room(&msgs)["waiting"], json!([guest.id.clone()]));
    let seq = st["state"]["seq"].as_i64().unwrap();
    // now on the title's page, picking: waited for too
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"","inPlayer":false,"pick":true}"#,
        2200,
    );
    hub.tick(2300);
    assert_eq!(last_of(&drain(&mut rg), "state"), Value::Null, "still waiting");
    send(
        &hub,
        &host,
        &format!(r#"{{"t":"status","key":"tt2","inPlayer":true,"rdy":{seq}}}"#),
        2500,
    );
    // still picking after the usual 30 s: still waited for (both keep reporting)
    let later = 2000 + HOLD_MAX_MS + 5000;
    send(
        &hub,
        &host,
        &format!(r#"{{"t":"status","key":"tt2","inPlayer":true,"rdy":{seq}}}"#),
        later,
    );
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"","inPlayer":false,"pick":true}"#,
        later,
    );
    hub.tick(later);
    assert!(no_state(&drain(&mut rg)), "started without the guest");
    // picked, loaded: everyone starts
    send(
        &hub,
        &guest,
        &format!(r#"{{"t":"status","key":"tt2","inPlayer":true,"rdy":{seq}}}"#),
        later + 500,
    );
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "resume");
}

#[test]
fn someone_who_cant_open_the_new_title_is_not_waited_for() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    send(
        &hub,
        &host,
        r#"{"t":"media","key":"tt2","pos":0,"paused":false,"at":2000}"#,
        2000,
    );
    let msgs = drain(&mut rg);
    let seq = last_of(&msgs, "state")["state"]["seq"].as_i64().unwrap();
    assert_eq!(last_room(&msgs)["waiting"], json!([guest.id.clone()]));
    send(
        &hub,
        &host,
        &format!(r#"{{"t":"status","key":"tt2","inPlayer":true,"rdy":{seq}}}"#),
        2500,
    );
    // none of the guest's addons knows tt2: they stay on what they were watching and say so
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"cant":"open"}"#,
        2600,
    );
    let msgs = drain(&mut rg);
    let room = last_room(&msgs);
    assert_eq!(room["waiting"].as_array().unwrap().len(), 0);
    let me = room["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == guest.id)
        .unwrap()
        .clone();
    assert_eq!(me["cant"], "open");
    // nobody else to wait for: the room starts
    assert_eq!(last_of(&msgs, "state")["action"], "resume");
}

#[test]
fn a_new_title_starts_as_soon_as_everyone_has_loaded() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    send(
        &hub,
        &host,
        r#"{"t":"media","key":"tt2","pos":0,"paused":false,"at":2000}"#,
        2000,
    );
    let seq = last_of(&drain(&mut rg), "state")["state"]["seq"].as_i64().unwrap();
    let loaded = format!(r#"{{"t":"status","key":"tt2","inPlayer":true,"rdy":{seq}}}"#);
    send(&hub, &host, &loaded, 2300);
    assert!(no_state(&drain(&mut rg)));
    send(&hub, &guest, &loaded, 2600);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["action"], "resume");
    assert_eq!(st["state"]["at"], 2600 + DEFAULT_LEAD);
}

#[test]
fn a_new_title_waits_for_someone_following_from_elsewhere() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    // the guest is browsing, and opens whatever the host plays
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"","inPlayer":false,"follow":true}"#,
        1800,
    );
    send(
        &hub,
        &host,
        r#"{"t":"media","key":"tt2","pos":0,"paused":false,"at":2000}"#,
        2000,
    );
    let msgs = drain(&mut rg);
    let seq = last_of(&msgs, "state")["state"]["seq"].as_i64().unwrap();
    assert_eq!(last_room(&msgs)["waiting"], json!([guest.id.clone()]));
    send(
        &hub,
        &host,
        &format!(r#"{{"t":"status","key":"tt2","inPlayer":true,"rdy":{seq}}}"#),
        2300,
    );
    // on the way: the title's page, then loading
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"","inPlayer":false,"pick":true,"follow":true}"#,
        5000,
    );
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt2","inPlayer":true,"follow":true}"#,
        8000,
    );
    assert!(no_state(&drain(&mut rg)), "started without the guest");
    send(
        &hub,
        &guest,
        &format!(r#"{{"t":"status","key":"tt2","inPlayer":true,"rdy":{seq},"follow":true}}"#),
        9000,
    );
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "resume");
}

#[test]
fn someone_who_stops_following_is_not_waited_for() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"","inPlayer":false,"follow":true}"#,
        1800,
    );
    send(
        &hub,
        &host,
        r#"{"t":"media","key":"tt2","pos":0,"paused":false,"at":2000}"#,
        2000,
    );
    let seq = last_of(&drain(&mut rg), "state")["state"]["seq"].as_i64().unwrap();
    send(
        &hub,
        &host,
        &format!(r#"{{"t":"status","key":"tt2","inPlayer":true,"rdy":{seq}}}"#),
        2300,
    );
    assert!(no_state(&drain(&mut rg)));
    // they turn "Open what the host plays" off
    send(&hub, &guest, r#"{"t":"status","key":"","inPlayer":false}"#, 3000);
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "resume");
}

// ---------------------------------------------------------------- max time difference

/// watching_room with "max time difference" 5 s.
fn diff_room() -> (
    Hub,
    Session,
    Session,
    tokio::sync::mpsc::Receiver<axum::extract::ws::Utf8Bytes>,
) {
    let (hub, host, guest, rg) = watching_room("off");
    send(&hub, &host, r#"{"t":"maxDiff","maxDiff":5}"#, 1000);
    (hub, host, guest, rg)
}

#[test]
fn max_time_difference_waits_for_someone_behind() {
    let (hub, host, guest, mut rg) = diff_room();
    drain(&mut rg);
    // 3 s behind: within the max, nothing happens
    status_at(&hub, &guest, 13.0, false, None, 6_000);
    assert!(no_state(&drain(&mut rg)));
    // 7 s behind: the room waits where it will be 90 ms on (a pause, scheduled); the guest is the one waited for and keeps going
    status_at(&hub, &guest, 10.0, false, None, 8_000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (
            st["action"].as_str(),
            st["state"]["paused"].as_bool(),
            st["state"]["hold"].as_bool(),
            st["state"]["catchup"].as_bool()
        ),
        (Some("catchup"), Some(true), Some(true), Some(true))
    );
    assert_eq!(
        (st["state"]["pos"].as_f64(), st["state"]["at"].as_i64()),
        (Some(17.09), Some(8_090))
    );
    assert_eq!(st["waiting"], json!([guest.id.clone()]));
    let seq = st["state"]["seq"].as_i64().unwrap();
    // no time limit: still waiting a minute later (both keep reporting)
    status_at(&hub, &host, 17.0, true, Some(seq), 68_000);
    status_at(&hub, &guest, 16.0, false, None, 68_000);
    hub.tick(68_000);
    assert!(no_state(&drain(&mut rg)));
    // the guest arriving at 17 s ends it
    status_at(&hub, &guest, 17.0, true, Some(seq), 69_000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (
            st["action"].as_str(),
            st["state"]["paused"].as_bool(),
            st["state"]["pos"].as_f64()
        ),
        (Some("resume"), Some(false), Some(17.09))
    );
    assert!(st["state"].get("catchup").is_none());
}

#[test]
fn catching_up_ends_when_they_leave_for_the_home_page() {
    let (hub, _host, guest, mut rg) = diff_room();
    status_at(&hub, &guest, 10.0, false, None, 8_000);
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "catchup");
    // "Open what the host plays" is on: they could come back, but nobody knows when
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"","inPlayer":false,"follow":true}"#,
        9_000,
    );
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "resume");
}

#[test]
fn a_player_reporting_0_at_the_end_of_the_title_is_not_behind() {
    let (hub, host, guest, mut rg) = diff_room();
    // both players know the title is 40 s long
    for who in [&host, &guest] {
        send(
            &hub,
            who,
            r#"{"t":"status","key":"tt1","inPlayer":true,"pos":15,"at":6000,"dur":40}"#,
            6000,
        );
    }
    drain(&mut rg);
    // past the end, their player says 0 (Stremio's mpv does): finished, not 40 s behind
    status_at(&hub, &host, 0.0, false, None, 45_000);
    status_at(&hub, &guest, 0.0, false, None, 45_000);
    assert!(no_state(&drain(&mut rg)), "waited for someone who finished the title");
}

#[test]
fn max_time_difference_not_right_after_a_change_and_off() {
    let (hub, host, guest, mut rg) = diff_room();
    send(&hub, &host, r#"{"t":"seek","pos":100,"at":2000}"#, 2000);
    let seq = last_of(&drain(&mut rg), "state")["state"]["seq"].as_i64();
    status_at(&hub, &host, 100.0, true, seq, 2000);
    status_at(&hub, &guest, 100.0, true, seq, 2000);
    drain(&mut rg);
    // a status from just after the skip (the player may not have moved yet) isn't judged
    status_at(&hub, &guest, 13.0, false, None, 3_000);
    assert!(no_state(&drain(&mut rg)));
    // only the host sets the rule; off means never
    send(&hub, &guest, r#"{"t":"maxDiff","maxDiff":0}"#, 3_100);
    status_at(&hub, &guest, 95.0, false, None, 4_000);
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "catchup");
    let (hub, host, guest, mut rg) = diff_room();
    send(&hub, &host, r#"{"t":"maxDiff","maxDiff":0}"#, 2000);
    drain(&mut rg);
    status_at(&hub, &guest, 0.0, false, None, 4_000);
    assert!(no_state(&drain(&mut rg)));
}

#[test]
fn start_now_or_play_goes_on_without_them_until_they_are_back() {
    for how in ["go", "play"] {
        let (hub, host, guest, mut rg) = diff_room();
        status_at(&hub, &guest, 10.0, false, None, 8_000); // 7 s behind: waits at 17 s
        drain(&mut rg);
        let m = if how == "go" {
            r#"{"t":"go"}"#.to_string()
        } else {
            r#"{"t":"play","pos":17,"at":9000}"#.to_string()
        };
        send(&hub, &host, &m, 9_000);
        let st = last_of(&drain(&mut rg), "state");
        assert_eq!(st["state"]["paused"], false, "{how}");
        let start = st["state"]["at"].as_i64().unwrap();
        let room_at = |now: i64| 17.0 + (now - start) as f64 / 1000.0;
        // still 7 s behind: excused, so the room doesn't stop again
        status_at(&hub, &guest, room_at(12_000) - 7.0, false, None, 12_000);
        assert!(no_state(&drain(&mut rg)), "{how}: stopped again right away");
        // back within the max, then behind again: waited for again
        status_at(&hub, &guest, room_at(14_000) - 1.0, false, None, 14_000);
        status_at(&hub, &guest, room_at(16_000) - 8.0, false, None, 16_000);
        assert_eq!(last_of(&drain(&mut rg), "state")["action"], "catchup", "{how}");
    }
}

#[test]
fn pausing_during_a_catch_up_wait_ends_it() {
    let (hub, host, guest, mut rg) = diff_room();
    status_at(&hub, &guest, 10.0, false, None, 8_000);
    drain(&mut rg);
    send(&hub, &host, r#"{"t":"pause","pos":17,"at":9000}"#, 9_000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["paused"].as_bool()),
        (Some("pause"), Some(true))
    );
    assert!(st["state"].get("hold").is_none() && st["state"].get("catchup").is_none());
    // play again: nobody excused. The room doesn't wait for loading, so it plays at once
    send(&hub, &host, r#"{"t":"play","pos":17,"at":10000}"#, 10_000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["state"]["paused"], false);
    assert!(st["state"].get("hold").is_none());
    // falling behind again later: waited for again
    status_at(&hub, &guest, 10.0, false, None, 20_000);
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "catchup");
}

#[test]
fn a_play_where_the_room_already_is_waits_only_for_whoever_is_not_there() {
    // alone, "wait for everyone" on: skip while paused, load there, then play: it plays at once
    let hub = Hub::new(None);
    let (s, mut r) = join(&hub, r#"{"t":"hello","v":5,"create":true,"wait":"everyone"}"#, 0);
    send(
        &hub,
        &s,
        r#"{"t":"media","key":"tt1","pos":0,"paused":true,"at":100}"#,
        100,
    );
    send(
        &hub,
        &s,
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"pos":0,"at":200}"#,
        200,
    );
    send(&hub, &s, r#"{"t":"seek","pos":382,"at":300}"#, 300);
    send(
        &hub,
        &s,
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"pos":382,"at":350}"#,
        350,
    );
    send(&hub, &s, r#"{"t":"play","pos":382,"at":400}"#, 400);
    let st = last_of(&drain(&mut r), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["paused"].as_bool()),
        (Some("play"), Some(false))
    );
    assert!(st["state"].get("hold").is_none_or(|h| h == false), "{st}");

    // with a guest: one who is at the spot with it loaded isn't waited for; one still loading it is
    let (g, _) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"gggggggg"}}"#, s.code),
        500,
    );
    send(&hub, &s, r#"{"t":"pause","pos":390,"at":1000}"#, 1000);
    send(
        &hub,
        &g,
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"pos":390,"at":1100}"#,
        1100,
    );
    drain(&mut r);
    send(&hub, &s, r#"{"t":"play","pos":390,"at":1200}"#, 1200);
    assert_eq!(last_of(&drain(&mut r), "state")["state"]["paused"], false);
    send(&hub, &s, r#"{"t":"pause","pos":391,"at":1300}"#, 1300);
    send(
        &hub,
        &g,
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"buf":true,"pos":391,"at":1400}"#,
        1400,
    );
    drain(&mut r);
    send(&hub, &s, r#"{"t":"play","pos":391,"at":1500}"#, 1500);
    let st = last_of(&drain(&mut r), "state");
    assert_eq!(st["state"]["hold"], true);
    assert_eq!(st["waiting"], serde_json::json!([g.id]));
}

/// "Wait for everyone" off: paused, the host skips to 300 s and has loaded there; the guest is still loading.
fn skipped_while_paused() -> (
    Hub,
    Session,
    Session,
    tokio::sync::mpsc::Receiver<axum::extract::ws::Utf8Bytes>,
    i64,
) {
    let (hub, host, guest, mut rg) = watching_room("off");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    send(&hub, &host, r#"{"t":"pause","pos":12,"at":2000}"#, 2000);
    send(&hub, &host, r#"{"t":"seek","pos":300,"at":2100}"#, 2100);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["state"]["paused"].as_bool(), st["state"].get("hold")),
        (Some(true), None),
        "a skip while paused doesn't wait by itself"
    );
    let seq = st["state"]["seq"].as_i64().unwrap();
    status_at(&hub, &host, 300.0, true, Some(seq), 2200);
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"buf":true,"pos":300,"at":2200}"#,
        2200,
    );
    drain(&mut rg);
    (hub, host, guest, rg, seq)
}

#[test]
fn a_play_from_a_pause_waits_for_whoever_is_still_loading() {
    let (hub, host, guest, mut rg, _) = skipped_while_paused();
    send(&hub, &host, r#"{"t":"play","pos":300,"at":2500}"#, 2500);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (
            st["state"]["paused"].as_bool(),
            st["state"]["hold"].as_bool(),
            st["state"]["pos"].as_f64()
        ),
        (Some(true), Some(true), Some(300.0))
    );
    assert_eq!(
        st["waiting"],
        json!([guest.id.clone()]),
        "only the guest, not the host who has loaded"
    );
    let seq = st["state"]["seq"].as_i64().unwrap();
    // still loading: still waiting
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"buf":true,"pos":300,"at":3500}"#,
        3500,
    );
    assert!(no_state(&drain(&mut rg)));
    // loaded: everyone starts together from 300 s
    status_at(&hub, &guest, 300.0, true, Some(seq), 4000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (
            st["action"].as_str(),
            st["state"]["paused"].as_bool(),
            st["state"]["pos"].as_f64()
        ),
        (Some("resume"), Some(false), Some(300.0))
    );
    assert_eq!(st["state"]["at"], 4000 + DEFAULT_LEAD);
}

#[test]
fn a_play_from_a_pause_with_everyone_loaded_starts_at_once() {
    let (hub, host, guest, mut rg, seq) = skipped_while_paused();
    status_at(&hub, &guest, 300.0, true, Some(seq), 2400);
    drain(&mut rg);
    send(&hub, &host, r#"{"t":"play","pos":300,"at":2500}"#, 2500);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["paused"].as_bool()),
        (Some("play"), Some(false))
    );
    assert!(st["state"].get("hold").is_none());
    // a plain pause and play, nobody skipping: no wait either
    send(&hub, &host, r#"{"t":"pause","pos":303,"at":5500}"#, 5500);
    status_at(&hub, &guest, 303.1, true, None, 5600);
    status_at(&hub, &host, 303.0, true, None, 5600);
    drain(&mut rg);
    send(&hub, &host, r#"{"t":"play","pos":303,"at":6000}"#, 6000);
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "play");
}

#[test]
fn a_wait_after_a_paused_skip_moves_with_another_skip_and_can_be_skipped() {
    let (hub, host, guest, mut rg, _) = skipped_while_paused();
    send(&hub, &host, r#"{"t":"play","pos":300,"at":2500}"#, 2500);
    drain(&mut rg);
    // skipping again while waiting: waits at the new spot, for everyone who has to load it
    send(&hub, &guest, r#"{"t":"seek","pos":500,"at":3000}"#, 3000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["state"]["pos"].as_f64(), st["state"]["hold"].as_bool()),
        (Some(500.0), Some(true))
    );
    // Start now: plays without them
    send(&hub, &host, r#"{"t":"go"}"#, 3200);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (
            st["action"].as_str(),
            st["state"]["paused"].as_bool(),
            st["state"]["pos"].as_f64()
        ),
        (Some("resume"), Some(false), Some(500.0))
    );
}

#[test]
fn a_wait_after_a_paused_skip_has_a_time_limit() {
    let (hub, host, _guest, mut rg, _) = skipped_while_paused();
    send(&hub, &host, r#"{"t":"play","pos":300,"at":2500}"#, 2500);
    drain(&mut rg);
    hub.tick(2500 + HOLD_MAX_MS - 100);
    assert!(no_state(&drain(&mut rg)));
    hub.tick(2500 + HOLD_MAX_MS + 100);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["paused"].as_bool()),
        (Some("resume"), Some(false))
    );
}

#[test]
fn alone_the_room_waits_only_for_your_own_loading() {
    let hub = Hub::new(None);
    let (s, mut r) = join(
        &hub,
        r#"{"t":"hello","v":5,"create":true,"wait":"everyone","maxDiff":5}"#,
        0,
    );
    send(
        &hub,
        &s,
        r#"{"t":"media","key":"tt1","pos":0,"paused":false,"at":100}"#,
        100,
    );
    send(
        &hub,
        &s,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":0,"at":200}"#,
        200,
    );
    // a skip while playing: the room waits for your player to load there, then plays
    send(&hub, &s, r#"{"t":"seek","pos":400,"at":300}"#, 300);
    let st = last_of(&drain(&mut r), "state");
    assert_eq!(st["state"]["hold"], true);
    assert_eq!(st["waiting"], serde_json::json!([s.id]));
    let seq = st["state"]["seq"].as_i64().unwrap();
    send(
        &hub,
        &s,
        &format!(r#"{{"t":"status","key":"tt1","inPlayer":true,"paused":true,"pos":400,"rdy":{seq},"at":900}}"#),
        900,
    );
    let st = last_of(&drain(&mut r), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["paused"].as_bool()),
        (Some("resume"), Some(false))
    );
    // far behind the room: no catch-up wait alone
    send(
        &hub,
        &s,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":400,"at":9000}"#,
        9000,
    );
    assert!(no_state(&drain(&mut r)));
}

#[test]
fn a_skip_during_a_wait_keeps_waiting_for_whoever_is_picking_a_source() {
    let hub = Hub::new(None);
    let (h, mut rh) = join(&hub, r#"{"t":"hello","v":5,"create":true,"wait":"everyone"}"#, 0);
    let (g, _) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"gggggggg"}}"#, h.code),
        0,
    );
    send(
        &hub,
        &h,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":10,"at":100}"#,
        100,
    );
    send(
        &hub,
        &g,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":10,"at":100}"#,
        100,
    );
    // a new title: both waited for; the guest leaves the player for the title page and picks a source
    send(
        &hub,
        &h,
        r#"{"t":"media","key":"tt2","pos":600,"paused":false,"at":200}"#,
        200,
    );
    send(
        &hub,
        &g,
        r#"{"t":"status","key":"","inPlayer":false,"pick":true,"at":300}"#,
        300,
    );
    drain(&mut rh);
    // the host skips during the wait: the guest, still picking, is still waited for
    send(&hub, &h, r#"{"t":"seek","pos":900,"at":400}"#, 400);
    let st = last_of(&drain(&mut rh), "state");
    assert_eq!(st["state"]["hold"], true, "{st}");
    assert!(
        st["waiting"].as_array().unwrap().iter().any(|x| x == g.id.as_str()),
        "{st}"
    );
    // the host loads the new spot: still waiting for the guest
    send(
        &hub,
        &h,
        &format!(
            r#"{{"t":"status","key":"tt2","inPlayer":true,"paused":true,"pos":900,"rdy":{},"at":500}}"#,
            st["state"]["seq"]
        ),
        500,
    );
    hub.tick(3000);
    assert!(no_state(&drain(&mut rh)) || hub.lock().rooms[&h.code].hold.is_some());
}

#[test]
fn a_status_from_before_a_skip_doesnt_count_as_loaded_there() {
    let (hub, host, guest, mut rg) = watching_room("off");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    send(&hub, &host, r#"{"t":"pause","pos":12,"at":2000}"#, 2000);
    // the guest reports in, paused and loaded at 12 s
    status_at(&hub, &guest, 12.0, true, None, 2050);
    send(&hub, &host, r#"{"t":"seek","pos":300,"at":2100}"#, 2100);
    let seq = last_of(&drain(&mut rg), "state")["state"]["seq"].as_i64().unwrap();
    status_at(&hub, &host, 300.0, true, Some(seq), 2200);
    // the host plays before the guest's next status
    send(&hub, &host, r#"{"t":"play","pos":300,"at":2300}"#, 2300);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["state"]["hold"].as_bool(), Some(true));
    assert_eq!(st["waiting"], json!([guest.id.clone()]));
}

#[test]
fn a_quick_pause_and_play_doesnt_wait_for_statuses_from_before_the_pause() {
    let (hub, host, guest, mut rg) = watching_room("off");
    status_at(&hub, &guest, 11.0, false, None, 2000);
    status_at(&hub, &host, 11.0, false, None, 2000);
    send(&hub, &host, r#"{"t":"pause","pos":11.3,"at":2300}"#, 2300);
    send(&hub, &host, r#"{"t":"play","pos":11.3,"at":2600}"#, 2600);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["paused"].as_bool()),
        (Some("play"), Some(false))
    );
}

#[test]
fn a_pause_is_scheduled_like_a_start_and_a_play_before_it_cancels_it() {
    let (hub, host, guest, mut rg) = watching_room("off");
    // the guest takes 100 ms to stop, and the room's messages reach it in 40
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":11,"at":2000,"d":40,"hl":100}"#,
        2000,
    );
    send(&hub, &host, r#"{"t":"pause","pos":12,"at":3000}"#, 3000);
    let st = last_of(&drain(&mut rg), "state")["state"].clone();
    assert_eq!((st["paused"].as_bool(), st["at"].as_i64()), (Some(true), Some(3170)));
    assert!((st["pos"].as_f64().unwrap() - 12.17).abs() < 1e-9);
    let s = hub.lock().rooms[&host.code].state;
    // still playing until then
    assert!((s.expected(3070) - 12.07).abs() < 1e-9 && (s.expected(4000) - 12.17).abs() < 1e-9);
    // a play before it comes: it never happens, the room plays on from where it is
    send(&hub, &host, r#"{"t":"play","pos":12.1,"at":3100}"#, 3100);
    let st = last_of(&drain(&mut rg), "state")["state"].clone();
    assert_eq!(
        (st["paused"].as_bool(), st["at"].as_i64(), st["hold"].as_bool()),
        (Some(false), Some(3100), None)
    );
    assert!((st["pos"].as_f64().unwrap() - 12.1).abs() < 1e-9);
}

#[test]
fn a_pause_before_a_start_has_come_cancels_it() {
    let (hub, host, guest, mut rg) = watching_room("off");
    send(&hub, &host, r#"{"t":"pause","pos":12,"at":2000}"#, 2000);
    status_at(&hub, &host, 12.09, true, None, 2500);
    status_at(&hub, &guest, 12.09, true, None, 2500);
    send(&hub, &host, r#"{"t":"play","pos":12.09,"at":3000}"#, 3000);
    let start = last_of(&drain(&mut rg), "state")["state"]["at"].as_i64().unwrap();
    assert!(start > 3010);
    // paused 10 ms after the play: nobody starts, the room stays where the start would have been
    send(&hub, &host, r#"{"t":"pause","pos":12.5,"at":3010}"#, 3010);
    let st = last_of(&drain(&mut rg), "state")["state"].clone();
    assert_eq!((st["paused"].as_bool(), st["at"].as_i64()), (Some(true), Some(3010)));
    assert!((st["pos"].as_f64().unwrap() - 12.09).abs() < 1e-9, "{st}");
}

#[test]
fn a_pause_before_a_speed_change_lands_is_scheduled_as_usual() {
    let (hub, host, _guest, mut rg) = watching_room("off");
    // playing since 1000 at 10 s; 1.5x from 3090
    send(&hub, &host, r#"{"t":"rate","pos":12.03,"at":3000,"rate":1.5}"#, 3000);
    drain(&mut rg);
    // the room is moving: the pause is scheduled ahead, from where it will be
    send(&hub, &host, r#"{"t":"pause","pos":12.04,"at":3040}"#, 3040);
    let st = last_of(&drain(&mut rg), "state")["state"].clone();
    assert_eq!(st["paused"].as_bool(), Some(true));
    assert!(st["at"].as_i64().unwrap() > 3040);
    assert!(st["pos"].as_f64().unwrap() > 12.04, "{st}");
}

#[test]
fn a_pause_during_a_skips_hold_pauses_at_the_spot() {
    let (hub, host, guest, mut rg) = watching_room("off");
    status_at(&hub, &host, 11.0, false, None, 2000);
    send(&hub, &guest, r#"{"t":"seek","pos":100,"at":2000}"#, 2000);
    let st = last_of(&drain(&mut rg), "state")["state"].clone();
    assert_eq!((st["hold"].as_bool(), st["brief"].as_bool()), (Some(true), Some(true)));
    let seq = st["seq"].as_i64();
    send(&hub, &host, r#"{"t":"pause","pos":100,"at":2100}"#, 2100);
    let st = last_of(&drain(&mut rg), "state")["state"].clone();
    assert_eq!(
        (st["paused"].as_bool(), st["hold"].as_bool(), st["pos"].as_f64()),
        (Some(true), None, Some(100.0))
    );
    // the skipper loading afterwards doesn't start anyone
    status_at(&hub, &guest, 100.0, true, seq, 2300);
    hub.tick(3000);
    assert!(no_state(&drain(&mut rg)));
    assert!(hub.lock().rooms[&host.code].state.paused);
}

// ---------------------------------------------------------------- wait for clients to load: only the host, off

#[test]
fn only_the_host_waits_for_the_host_alone() {
    let (hub, host, guest, mut rg) = watching_room("off");
    send(&hub, &host, r#"{"t":"wait","wait":"host"}"#, 1500);
    status_at(&hub, &host, 11.0, false, None, 2000);
    status_at(&hub, &guest, 11.0, false, None, 2000);
    // the guest skips: held for the host only, shown as a wait
    send(&hub, &guest, r#"{"t":"seek","pos":100,"at":2000}"#, 2000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["state"]["hold"], true);
    assert!(st["state"].get("brief").is_none());
    assert_eq!(st["waiting"], json!([host.id.clone()]));
    let seq = st["state"]["seq"].as_i64();
    // the host has loaded: it plays, the guest still loading
    status_at(&hub, &host, 100.0, true, seq, 2400);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["at"].as_i64()),
        (Some("resume"), Some(2400 + DEFAULT_LEAD))
    );

    // a guest opening the title mid-play isn't waited for; the host is
    send(&hub, &guest, r#"{"t":"status","key":"","inPlayer":false}"#, 3000);
    drain(&mut rg);
    status_at(&hub, &guest, 100.0, true, None, 3500);
    assert!(no_state(&drain(&mut rg)));
    send(&hub, &host, r#"{"t":"media","key":""}"#, 4000);
    send(&hub, &host, r#"{"t":"play","pos":101,"at":4100}"#, 4100); // pressed by the host, room back to playing
    drain(&mut rg);
    status_at(&hub, &host, 0.0, true, None, 4500);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["action"].as_str(), st["waiting"].clone()),
        (Some("wait"), json!([host.id.clone()]))
    );
}

#[test]
fn off_waits_briefly_only_for_whoever_pressed() {
    let (hub, host, guest, mut rg) = watching_room("off");
    send(&hub, &host, r#"{"t":"pause","pos":12,"at":2000}"#, 2000);
    send(&hub, &guest, r#"{"t":"seek","pos":300,"at":2100}"#, 2100);
    let seq = last_of(&drain(&mut rg), "state")["state"]["seq"].as_i64();
    // the guest has loaded the spot, the host hasn't
    status_at(&hub, &guest, 300.0, true, seq, 2200);
    send(
        &hub,
        &host,
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"buf":true,"pos":300,"at":2200}"#,
        2200,
    );
    drain(&mut rg);
    // the guest plays: not held for the host
    send(&hub, &guest, r#"{"t":"play","pos":300,"at":2500}"#, 2500);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["paused"].as_bool()),
        (Some("play"), Some(false))
    );
    assert!(st["state"].get("hold").is_none());

    // the host pauses, skips and plays before loading: a brief hold, for the host
    send(&hub, &host, r#"{"t":"pause","pos":301,"at":3500}"#, 3500);
    send(&hub, &host, r#"{"t":"seek","pos":600,"at":3600}"#, 3600);
    status_at(&hub, &guest, 600.0, true, None, 3700);
    send(&hub, &host, r#"{"t":"play","pos":600,"at":3800}"#, 3800);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["state"]["hold"].as_bool(), st["state"]["brief"].as_bool()),
        (Some(true), Some(true))
    );
    let seq = st["state"]["seq"].as_i64();
    // the guest was already there: once the host has loaded, it starts at once
    status_at(&hub, &host, 600.0, true, seq, 4000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["at"].as_i64()),
        (Some("resume"), Some(4000 + DEFAULT_LEAD))
    );
}

#[test]
fn a_new_room_needs_all_its_rules_and_a_status_its_timings() {
    let hub = Hub::new(None);
    let mut h = hello(r#"{"t":"hello","v":5,"create":true,"id":"hhhhhhhh"}"#);
    h.ahead_at = None;
    assert_eq!(hub.join(&h, Outlet::new().0, 0).unwrap_err(), JoinError::Version);
    let (s, _r) = join(&hub, r#"{"t":"hello","v":5,"create":true,"id":"hhhhhhhh"}"#, 0);
    let st =
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"buf":false,"pos":1,"dur":0,"d":10,"sl":0,"pl":0}"#;
    assert!(ClientMsg::parse(st).is_none(), "no hl");
    let st = st.replace(r#""pl":0"#, r#""pl":0,"hl":0,"cant":"maybe""#);
    assert!(ClientMsg::parse(&st).is_none(), "not a reason");
    hub.handle(&s, msg(&st.replace("maybe", "play")), 10);
    assert_eq!(
        hub.lock().rooms[&s.code].members[&s.id].cant,
        Some(crate::hub::Cant::Play)
    );
}

#[test]
fn a_brief_hold_doesnt_wait_for_someone_who_left_the_film() {
    let (hub, host, guest, mut rg) = watching_room("off");
    status_at(&hub, &host, 11.0, false, None, 2000);
    send(&hub, &guest, r#"{"t":"seek","pos":100,"at":2000}"#, 2000);
    let seq = last_of(&drain(&mut rg), "state")["state"]["seq"].as_i64();
    status_at(&hub, &host, 100.0, true, seq, 2100);
    drain(&mut rg);
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"","inPlayer":false,"pick":true}"#,
        2200,
    );
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "resume");
}

#[test]
fn someone_whose_stream_failed_is_never_behind() {
    let (hub, _host, guest, mut rg) = diff_room();
    drain(&mut rg);
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":10,"at":8000,"cant":"play"}"#,
        8000,
    );
    assert!(no_state(&drain(&mut rg)));
}

#[test]
fn a_dropout_turns_a_wait_into_a_pause() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    send(&hub, &host, r#"{"t":"seek","pos":100,"at":2000}"#, 2000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["state"]["hold"], true);
    status_at(&hub, &guest, 100.0, true, st["state"]["seq"].as_i64(), 2100);
    send(&hub, &host, r#"{"t":"status","key":"","inPlayer":false}"#, 2200);
    hub.tick(3000);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["action"], "away");
    assert_eq!(st["state"]["paused"], true);
    assert!(st["state"]["hold"].is_null());
}

#[test]
fn waiting_for_the_host_only_keeps_a_wait_for_the_host() {
    let (hub, host, guest, mut rg) = watching_room("off");
    send(&hub, &host, r#"{"t":"wait","wait":"everyone"}"#, 1500);
    send(&hub, &host, r#"{"t":"seek","pos":100,"at":2000}"#, 2000);
    let seq = last_of(&drain(&mut rg), "state")["state"]["seq"].as_i64();
    send(&hub, &host, r#"{"t":"wait","wait":"host"}"#, 2100);
    assert!(no_state(&drain(&mut rg)), "the host is still loading");
    status_at(&hub, &guest, 100.0, true, seq, 2200);
    status_at(&hub, &host, 100.0, true, seq, 2300);
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "resume");
}

#[test]
fn leaving_near_the_end_during_a_skip_doesnt_leave_the_room_paused() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    let (other, _ro) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"oooooooo"}}"#, host.code),
        1500,
    );
    let at_end = r#"{"t":"status","key":"tt1","inPlayer":true,"pos":12,"at":2000,"dur":100}"#;
    for who in [&host, &guest, &other] {
        send(&hub, who, at_end, 2000);
    }
    send(&hub, &host, r#"{"t":"seek","pos":95,"at":2100}"#, 2100);
    let seq = last_of(&drain(&mut rg), "state")["state"]["seq"].as_i64();
    send(&hub, &other, r#"{"t":"bye"}"#, 2200);
    status_at(&hub, &guest, 95.0, true, seq, 2300);
    status_at(&hub, &host, 95.0, true, seq, 2400);
    assert_eq!(last_of(&drain(&mut rg), "state")["action"], "resume");
}
