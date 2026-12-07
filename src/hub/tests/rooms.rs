// SPDX-License-Identifier: AGPL-3.0-or-later
//! Creating and joining rooms, who the host is, and members' details.

use super::*;
use crate::hub::{EMPTY_ROOM_MS, HOST_GRACE_MS, JoinError, Limits, Outlet};

#[test]
fn wrong_password_rejected() {
    let hub = Hub::new("secret");
    let (o, _r) = Outlet::new();
    let key = |k: &str| hello(&format!(r#"{{"t":"hello","v":1,"create":true,"passKey":"{k}"}}"#));
    // a wrong password's key, the password itself, garbage, nothing: all refused
    for k in [
        hex::encode(crate::hub::pass_key("nope")),
        "secret".into(),
        "zz".into(),
        String::new(),
    ] {
        assert_eq!(
            hub.join(&key(&k), o.clone(), 0).unwrap_err(),
            JoinError::Password,
            "{k}"
        );
    }
    // the key, as the plugin sends it: hex SHA-256 of the prefix and the password
    assert_eq!(
        hex::encode(crate::hub::pass_key("secret")),
        "e52a75b80faf73d1043c5c1ef922a92f13361c56d42c449d1761fd4f471b51bd"
    );
    hub.join(
        &key("E52A75B80FAF73D1043C5C1EF922A92F13361C56D42C449D1761FD4F471B51BD"),
        o,
        0,
    )
    .unwrap(); // hex in any case
}

#[test]
fn guessing_passwords_is_limited() {
    use crate::hub::{GUESS_BURST, GUESS_REFILL_MS};
    let hub = Hub::new("secret");
    let (o, _r) = Outlet::new();
    let key = |pw: &str| {
        hello(&format!(
            r#"{{"t":"hello","v":1,"create":true,"passKey":"{}"}}"#,
            hex::encode(crate::hub::pass_key(pw))
        ))
    };
    for _ in 0..GUESS_BURST as usize {
        assert_eq!(hub.join(&key("guess"), o.clone(), 0).unwrap_err(), JoinError::Password);
    }
    // the allowance is used up: checks pause, for the right password too
    assert_eq!(hub.join(&key("guess"), o.clone(), 0).unwrap_err(), JoinError::Busy);
    assert_eq!(hub.join(&key("secret"), o.clone(), 0).unwrap_err(), JoinError::Busy);
    // and come back over time
    hub.join(&key("secret"), o, GUESS_REFILL_MS as i64).unwrap();
}

#[test]
fn knowing_a_public_id_does_not_take_over_a_slot() {
    let hub = Hub::new("");
    let (host, mut host_rx) = join(
        &hub,
        r#"{"t":"hello","v":1,"create":true,"id":"host-secret-1","name":"H"}"#,
        1000,
    );
    // the guest only knows what the room view shows: the host's public id
    let shown = last_room(&drain(&mut host_rx))["hostId"].as_str().unwrap().to_string();
    assert_eq!(shown, host.id);
    let (guest, _) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":1,"room":"{}","id":"{}"}}"#, host.code, shown),
        1000,
    );
    assert_ne!(guest.id, host.id);
    let view = last_room(&drain(&mut host_rx));
    assert_eq!(view["hostId"], host.id);
    assert_eq!(view["members"].as_array().unwrap().len(), 2);
}

#[test]
fn reconnect_takes_over_slot_and_keeps_order() {
    let hub = Hub::new("");
    let (s1, _) = join(&hub, r#"{"t":"hello","v":1,"create":true,"id":"aaaaaaaa"}"#, 1);
    let (_b, mut rb) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":1,"room":"{}","id":"bbbbbbbb"}}"#, s1.code),
        2,
    );
    let (s2, mut ra2) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":1,"room":"{}","id":"aaaaaaaa"}}"#, s1.code),
        3,
    );
    assert_eq!(s1.id, s2.id);
    // the old connection's messages and leave are ignored
    hub.leave(&s1, 4);
    send(&hub, &s1, r#"{"t":"pause","pos":1}"#, 4);
    let view = last_room(&drain(&mut rb));
    let members = view["members"].as_array().unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[0]["id"], s2.id);
    assert_eq!(view["hostId"], s2.id);
    let msgs = drain(&mut ra2);
    assert_eq!(last_of(&msgs, "welcome")["you"], s2.id);
    // the reconnected member gets the whole room view, even though it didn't change
    assert_eq!(last_room(&msgs)["members"].as_array().unwrap().len(), 2);
}

#[test]
fn host_only_mode_reverts_guests() {
    let hub = Hub::new("");
    let (host, _) = join(
        &hub,
        r#"{"t":"hello","v":1,"create":true,"mode":"host","id":"hhhhhhhh"}"#,
        1000,
    );
    let (guest, mut rg) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":1,"room":"{}","id":"gggggggg"}}"#, host.code),
        1000,
    );
    drain(&mut rg);
    send(&hub, &guest, r#"{"t":"play","pos":50}"#, 1100);
    let msgs = drain(&mut rg);
    assert!(last_of(&msgs, "denied").is_object());
    let revert = last_of(&msgs, "state");
    assert_eq!(revert["action"], "revert");
    assert_eq!(revert["state"]["paused"], true);
    send(&hub, &host, r#"{"t":"play","pos":50,"at":1050}"#, 1100);
    let st = last_of(&drain(&mut rg), "state");
    assert_eq!(st["state"]["paused"], false);
    assert_eq!(st["state"]["at"], 1100); // nobody watching yet: starts right away
    assert_eq!(st["by"], "Guest");
}

#[test]
fn crown_moves_after_grace() {
    let hub = Hub::new("");
    let (host, _) = join(&hub, r#"{"t":"hello","v":1,"create":true,"id":"hhhhhhhh"}"#, 0);
    let (guest, mut rg) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":1,"room":"{}","id":"gggggggg"}}"#, host.code),
        0,
    );
    hub.leave(&host, 1000);
    send(&hub, &guest, r#"{"t":"ping"}"#, 1000 + HOST_GRACE_MS);
    hub.tick(1000 + HOST_GRACE_MS);
    assert_eq!(last_room(&drain(&mut rg))["hostId"], host.id);
    hub.tick(1001 + HOST_GRACE_MS);
    assert_eq!(last_room(&drain(&mut rg))["hostId"], guest.id);
}

#[test]
fn full_server_closes_oldest_empty_room() {
    const MAX_ROOMS: usize = 20;
    let hub = Hub::with_limits(
        "",
        Limits {
            rooms: MAX_ROOMS,
            ..Default::default()
        },
    );
    let mut sessions = vec![];
    for i in 0..MAX_ROOMS {
        sessions.push(join(&hub, r#"{"t":"hello","v":1,"create":true}"#, i as i64).0);
    }
    let (o, _r) = Outlet::new();
    assert_eq!(
        hub.join(&hello(r#"{"t":"hello","v":1,"create":true}"#), o.clone(), 500)
            .unwrap_err(),
        JoinError::ServerFull
    );
    hub.leave(&sessions[7], 600);
    hub.leave(&sessions[3], 700);
    hub.join(&hello(r#"{"t":"hello","v":1,"create":true}"#), o, 800)
        .unwrap();
    assert_eq!(hub.room_count(), MAX_ROOMS);
    let st = hub.lock();
    assert!(!st.rooms.contains_key(&sessions[7].code));
    assert!(st.rooms.contains_key(&sessions[3].code));
}

#[test]
fn limits_of_zero_mean_no_limit() {
    let hub = Hub::with_limits(
        "",
        Limits {
            rooms: 0,
            members: 0,
            messages: 0,
        },
    );
    let (host, _) = join(&hub, r#"{"t":"hello","v":1,"create":true}"#, 0);
    for i in 0..300 {
        join(
            &hub,
            &format!(r#"{{"t":"hello","v":1,"room":"{}","id":"member-{i:03}"}}"#, host.code),
            1,
        );
        join(&hub, r#"{"t":"hello","v":1,"create":true}"#, 1);
    }
    assert_eq!(hub.room_count(), 301);
}

#[test]
fn a_full_room_turns_newcomers_away_but_takes_members_back() {
    let hub = Hub::with_limits(
        "",
        Limits {
            members: 2,
            ..Default::default()
        },
    );
    let (host, _) = join(&hub, r#"{"t":"hello","v":1,"create":true,"id":"host-0001"}"#, 0);
    let guest = format!(r#"{{"t":"hello","v":1,"room":"{}","id":"guest-001"}}"#, host.code);
    join(&hub, &guest, 1);
    let (o, _r) = Outlet::new();
    let stranger = format!(r#"{{"t":"hello","v":1,"room":"{}","id":"stranger1"}}"#, host.code);
    assert_eq!(
        hub.join(&hello(&stranger), o.clone(), 2).unwrap_err(),
        JoinError::RoomFull
    );
    hub.join(&hello(&guest), o, 3).unwrap(); // a reconnect keeps its slot
}

#[test]
fn empty_rooms_expire() {
    let hub = Hub::new("");
    let (s, _) = join(&hub, r#"{"t":"hello","v":1,"create":true}"#, 0);
    hub.leave(&s, 0);
    hub.tick(EMPTY_ROOM_MS);
    assert_eq!(hub.room_count(), 1);
    hub.tick(EMPTY_ROOM_MS + 1);
    assert_eq!(hub.room_count(), 0);
}

#[test]
fn pictures_are_stremio_pictures_only_and_follow_changes() {
    let hub = Hub::new("");
    let (s, mut r) = join(&hub, r#"{"t":"hello","v":1,"create":true,"avatar":7}"#, 0);
    assert_eq!(last_room(&drain(&mut r))["members"][0]["avatar"], 7);
    // a URL (or anything else) is ignored, and doesn't stop the member from joining
    let (_, mut r2) = join(
        &hub,
        r#"{"t":"hello","v":1,"create":true,"avatar":"https://evil.example/x.png"}"#,
        0,
    );
    assert!(last_room(&drain(&mut r2))["members"][0].get("avatar").is_none());
    send(&hub, &s, r#"{"t":"profile","avatar":5}"#, 10);
    hub.tick(10);
    assert_eq!(last_room(&drain(&mut r))["members"][0]["avatar"], 5);
    send(&hub, &s, r#"{"t":"profile","avatar":"https://x.example/a.png"}"#, 20);
    hub.tick(20);
    assert!(last_room(&drain(&mut r))["members"][0].get("avatar").is_none());
}

#[test]
fn names_follow_the_profile() {
    let (hub, _host, guest, mut rg) = watching_room("anyone");
    send(
        &hub,
        &guest,
        r#"{"t":"profile","avatar":3,"name":"Gus's profile"}"#,
        2000,
    );
    hub.tick(2000);
    let room = last_room(&drain(&mut rg));
    let me = room["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["avatar"] == 3)
        .cloned()
        .unwrap();
    assert_eq!(me["name"], "Gus's profile");
    // a picture-only change keeps the name
    send(&hub, &guest, r#"{"t":"profile","avatar":4}"#, 2500);
    hub.tick(2500);
    let room = last_room(&drain(&mut rg));
    assert!(
        room["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "Gus's profile" && m["avatar"] == 4)
    );
    // and what they do is attributed to the new name
    send(&hub, &guest, r#"{"t":"status","key":"","inPlayer":false}"#, 2600);
    assert_eq!(last_of(&drain(&mut rg), "state")["by"], "Gus's profile");
}

#[test]
fn source_fingerprints_reach_the_room() {
    let (hub, host, _guest, mut rg) = watching_room("anyone");
    send(
        &hub,
        &host,
        r#"{"t":"media","key":"tt2","title":"T","src":["00000000000000aa"],"pos":0,"at":2000}"#,
        2000,
    );
    assert_eq!(last_room(&drain(&mut rg))["media"]["src"][0], "00000000000000aa");
    // later, on the same title: the host's file changes
    send(
        &hub,
        &host,
        r#"{"t":"media","key":"tt2","src":["00000000000000bb"]}"#,
        3000,
    );
    hub.tick(3000);
    let room = last_room(&drain(&mut rg));
    assert_eq!(room["media"]["src"][0], "00000000000000bb");
    assert_eq!(room["media"]["title"], "T");
}

#[test]
fn only_the_host_sets_the_rules() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    send(&hub, &guest, r#"{"t":"pauseWhen","pauseWhen":"off"}"#, 2000);
    send(&hub, &guest, r#"{"t":"wait","wait":true}"#, 2000);
    send(&hub, &guest, r#"{"t":"maxDiff","maxDiff":9}"#, 2000);
    hub.tick(2000);
    let room = last_room(&drain(&mut rg));
    assert_eq!(
        (
            room["pauseWhen"].as_str(),
            room["wait"].as_bool(),
            room["maxDiff"].as_f64()
        ),
        (Some("anyone"), Some(false), Some(0.0))
    );
    send(&hub, &host, r#"{"t":"pauseWhen","pauseWhen":"host"}"#, 3000);
    assert_eq!(last_room(&drain(&mut rg))["pauseWhen"], "host");
}

#[test]
fn another_protocol_version_is_refused_clearly() {
    let hub = Hub::new("");
    let (o, _r) = Outlet::new();
    let old = hello(r#"{"t":"hello","v":2,"create":true}"#);
    let e = hub.join(&old, o, 0).unwrap_err();
    assert_eq!(e, JoinError::Version);
    assert!(e.message("").contains("update the plugin"));
}
