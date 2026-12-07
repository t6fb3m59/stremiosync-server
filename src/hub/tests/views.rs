// SPDX-License-Identifier: AGPL-3.0-or-later
//! The room view goes out only when something in it changed, with a version number.

use super::*;

fn rooms(msgs: &[serde_json::Value]) -> usize {
    msgs.iter()
        .filter(|m| m["t"] == "room" || (m["t"] == "state" && m.get("room").is_some()))
        .count()
}

#[test]
fn only_sent_when_something_changed() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    let on_time = |now: i64| 10.0 + (now - 1000) as f64 / 1000.0;
    status_at(&hub, &host, on_time(1500), false, None, 1500); // the host's first status: its drift becomes known
    hub.tick(1500);
    drain(&mut rg);
    // statuses that change nothing anyone sees: no room view
    for now in [2_000, 2_500, 3_000] {
        status_at(&hub, &guest, on_time(now), false, None, now);
        status_at(&hub, &host, on_time(now), false, None, now);
        hub.tick(now);
    }
    assert_eq!(rooms(&drain(&mut rg)), 0);
    // something visible changes: one view, with the next version
    let before = { hub.lock().rooms[&host.code].last_view.as_ref().unwrap().rv };
    send(
        &hub,
        &guest,
        r#"{"t":"status","key":"tt1","inPlayer":true,"paused":true,"pos":12,"at":3200}"#,
        3_200,
    );
    hub.tick(3_200);
    let msgs = drain(&mut rg);
    assert_eq!(rooms(&msgs), 1);
    assert_eq!(last_room(&msgs)["rv"].as_u64().unwrap(), before + 1);
}

#[test]
fn drift_is_rounded_the_way_the_panel_shows_it() {
    let (hub, _host, guest, mut rg) = watching_room("anyone");
    let gus = |msgs: &[serde_json::Value]| {
        last_room(msgs)["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "Gus")
            .cloned()
            .unwrap()
    };
    // 0.05 s and 0.12 s off: both shown as 0, so nothing goes out for the second
    status_at(&hub, &guest, 11.05, false, None, 2_000);
    hub.tick(2_000);
    assert_eq!(gus(&drain(&mut rg))["drift"], 0.0);
    status_at(&hub, &guest, 12.12, false, None, 3_000);
    hub.tick(3_000);
    assert_eq!(rooms(&drain(&mut rg)), 0);
    // 0.34 s behind: shown as -0.3
    status_at(&hub, &guest, 12.66, false, None, 4_000);
    hub.tick(4_000);
    assert_eq!(gus(&drain(&mut rg))["drift"], -0.3);
}

#[test]
fn a_new_title_and_its_room_view_arrive_as_one_message() {
    let (hub, host, _guest, mut rg) = watching_room("anyone");
    drain(&mut rg);
    send(
        &hub,
        &host,
        r#"{"t":"media","key":"tt2","title":"Two","pos":0,"paused":false,"at":2000}"#,
        2000,
    );
    let msgs = drain(&mut rg);
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert_eq!(msgs[0]["action"], "media");
    assert_eq!(msgs[0]["room"]["media"]["title"], "Two");
}

#[test]
fn resync_sends_everything() {
    let (hub, _host, guest, mut rg) = watching_room("anyone");
    drain(&mut rg);
    send(&hub, &guest, r#"{"t":"resync"}"#, 2000);
    let msgs = drain(&mut rg);
    let st = last_of(&msgs, "state");
    assert_eq!(st["action"], "sync");
    assert_eq!(st["room"]["members"].as_array().unwrap().len(), 2);
}
