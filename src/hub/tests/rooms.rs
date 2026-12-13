// SPDX-License-Identifier: AGPL-3.0-or-later
//! Creating and joining rooms, who the host is, and members' details.

use super::*;
use crate::auth::{self, Verifier};
use crate::hub::msg::{Hello, HelloAuth};
use crate::hub::{EMPTY_ROOM_MS, HOST_GRACE_MS, Invite, JoinError, Limits, Outlet};
use serde_json::Value;

const SALT: &[u8] = b"test-salt-123456";

fn password_hub() -> Hub {
    Hub::new(Some(Verifier::new("secret", SALT, 1000).unwrap()))
}

/// Wrong guesses a minute the whole server allows in these tests.
const SERVER_GUESSES: u32 = 30;

fn server_limited(password: Option<Verifier>) -> Hub {
    Hub::with_limits(
        password,
        Limits {
            server_guesses: SERVER_GUESSES,
            ..Default::default()
        },
    )
}

/// A hello proving `password` on the connection with this `hi` nonce.
fn proved(password: &str, server_nonce: &str, client_nonce: &str) -> Hello {
    let am = auth::auth_message(auth::SERVER_USER, client_nonce, server_nonce, SALT, 1000);
    let proof = auth::client_proof(&auth::client_key(&auth::salted_password(password, SALT, 1000)), &am);
    let mut h = hello(&format!(
        r#"{{"t":"hello","v":5,"create":true,"auth":{{"nonce":"{client_nonce}","proof":"{}"}}}}"#,
        auth::encode(&proof)
    ));
    h.server_nonce = server_nonce.into();
    h
}

#[test]
fn the_right_password_joins_and_the_server_proves_it_too() {
    let hub = password_hub();
    let (o, mut r) = Outlet::new();
    hub.join(&proved("secret", "server-nonce-1", "client-nonce-1"), o, 0)
        .unwrap();
    let welcome = last_of(&drain(&mut r), "welcome");
    let am = auth::auth_message(auth::SERVER_USER, "client-nonce-1", "server-nonce-1", SALT, 1000);
    let expected = auth::server_signature(&auth::server_key(&auth::salted_password("secret", SALT, 1000)), &am);
    assert_eq!(welcome["serverSig"], auth::encode(&expected));
    // an open server sends none
    let (o, mut r) = Outlet::new();
    Hub::new(None)
        .join(&hello(r#"{"t":"hello","v":5,"create":true}"#), o, 0)
        .unwrap();
    assert!(last_of(&drain(&mut r), "welcome").get("serverSig").is_none());
}

#[test]
fn wrong_replayed_or_malformed_proofs_are_refused() {
    let hub = password_hub();
    let (o, _r) = Outlet::new();
    let refused = |h: &Hello| hub.join(h, o.clone(), 0).unwrap_err() == JoinError::Password;
    assert!(
        refused(&proved("nope", "server-nonce-1", "client-nonce-1")),
        "wrong password"
    );
    // a right proof made for another connection's nonce: a replay
    let mut replay = proved("secret", "server-nonce-1", "client-nonce-1");
    replay.server_nonce = "server-nonce-2".into();
    assert!(refused(&replay), "replayed");
    // no server nonce, a client nonce too short or too long, garbage
    let mut h = proved("secret", "server-nonce-1", "client-nonce-1");
    h.server_nonce.clear();
    assert!(refused(&h), "no server nonce");
    assert!(
        refused(&proved("secret", "server-nonce-1", "short")),
        "short client nonce"
    );
    assert!(
        refused(&proved("secret", "server-nonce-1", &"n".repeat(65))),
        "long client nonce"
    );
    for proof in ["", "secret", "!!!", "AAAA"] {
        let mut h = hello(&format!(
            r#"{{"t":"hello","v":5,"create":true,"auth":{{"nonce":"client-nonce-1","proof":"{proof}"}}}}"#
        ));
        h.server_nonce = "server-nonce-1".into();
        assert!(refused(&h), "proof {proof:?}");
    }
    // the password itself in any field
    assert!(refused(&hello(
        r#"{"t":"hello","v":5,"create":true,"passKey":"secret"}"#
    )));
    // still works afterwards
    hub.join(&proved("secret", "server-nonce-3", "client-nonce-3"), o, 0)
        .unwrap();
}

#[test]
fn asking_without_a_proof_is_not_a_guess() {
    let hub = server_limited(Some(Verifier::new("secret", SALT, 1000).unwrap()));
    let (o, _r) = Outlet::new();
    for _ in 0..(SERVER_GUESSES as usize * 3) {
        let e = hub
            .join(&hello(r#"{"t":"hello","v":5,"create":true}"#), o.clone(), 0)
            .unwrap_err();
        assert_eq!(e, JoinError::Password);
    }
    hub.join(&proved("secret", "server-nonce-1", "client-nonce-1"), o, 0)
        .unwrap();
}

fn from(mut h: Hello, address: u8) -> Hello {
    h.client = Some([address; 16]);
    h
}

#[test]
fn wrong_passwords_hold_up_that_address_only() {
    use crate::hub::PASSWORD_LIMIT;
    let hub = password_hub();
    let (o, _r) = Outlet::new();
    let guess = |i: usize| from(proved("guess", "server-nonce-1", &format!("client-nonce-{i:02}")), 1);
    for i in 0..PASSWORD_LIMIT.burst as usize {
        assert_eq!(hub.join(&guess(i), o.clone(), 0).unwrap_err(), JoinError::Password);
    }
    // used up for that address: even the right password waits, or guessing would go on
    let right = |a| from(proved("secret", "server-nonce-1", "client-nonce-ok"), a);
    assert_eq!(hub.join(&right(1), o.clone(), 0).unwrap_err(), JoinError::Busy);
    hub.join(&right(2), o.clone(), 0).unwrap();
    hub.join(&right(1), o, PASSWORD_LIMIT.refill_ms as i64).unwrap();
}

#[test]
fn many_addresses_guessing_passwords_hold_up_newcomers_but_not_members() {
    let hub = server_limited(Some(Verifier::new("secret", SALT, 1000).unwrap()));
    let (o, _r) = Outlet::new();
    let mut member = proved("secret", "server-nonce-1", "client-nonce-ok");
    member.id = "member-secret-1".into();
    let s = hub.join(&from(member, 9), o.clone(), 0).unwrap();
    for i in 0..SERVER_GUESSES as usize {
        let h = from(
            proved("guess", "server-nonce-1", &format!("client-nonce-{i:03}")),
            (i % 200) as u8,
        );
        assert_eq!(hub.join(&h, o.clone(), 0).unwrap_err(), JoinError::Password);
    }
    let newcomer = from(proved("secret", "server-nonce-1", "client-nonce-ok"), 250);
    assert_eq!(hub.join(&newcomer, o.clone(), 0).unwrap_err(), JoinError::Busy);
    // back to their own slot: still has to prove the password and the code, but isn't held up
    let mut back = hello(&format!(
        r#"{{"t":"hello","v":5,"room":"{}","id":"member-secret-1"}}"#,
        s.code
    ));
    back.auth = proved("secret", TEST_NONCE, "client-nonce-ok").auth;
    hub.join(&from(back, 9), o, 0).unwrap();
}

#[test]
fn hi_tells_whether_a_password_is_needed() {
    let open: Value = serde_json::from_str(Hub::new(None).hi("n0nce").as_str()).unwrap();
    assert_eq!(open, serde_json::json!({"t":"hi","v":5,"nonce":"n0nce"}));
    let hi: Value = serde_json::from_str(password_hub().hi("n0nce").as_str()).unwrap();
    assert_eq!(hi["nonce"], "n0nce");
    assert_eq!(hi["auth"]["iter"], 1000);
    assert_eq!(auth::decode(hi["auth"]["salt"].as_str().unwrap()).unwrap(), SALT);
}

#[test]
fn rooms_are_joined_with_a_proof_of_the_code_never_the_code() {
    let hub = Hub::new(None);
    let code = new_code();
    let s = auth::room_secrets(&code);
    let (o, mut r) = Outlet::new();
    let mut create = hello(r#"{"t":"hello","v":5,"create":true,"id":"host-0001"}"#);
    create.room_keys = Some(crate::hub::msg::RoomKeys {
        tag: auth::encode(&s.tag),
        stored: auth::encode(&s.stored_key),
        server: auth::encode(&s.server_key),
    });
    let host = hub.join(&create, o, 0).unwrap();
    assert_eq!(host.code, auth::encode(&s.tag), "the server knows the room by its tag");
    assert!(last_of(&drain(&mut r), "welcome").get("roomSig").is_none());
    // the same tag again
    let (o, _r) = Outlet::new();
    let mut again = hello(r#"{"t":"hello","v":5,"create":true}"#);
    again.room_keys = create.room_keys.take();
    assert_eq!(hub.join(&again, o.clone(), 0).unwrap_err(), JoinError::Taken);
    // a client too old to send keys
    let mut old = hello(r#"{"t":"hello","v":5,"create":true}"#);
    old.room_keys = None;
    assert_eq!(hub.join(&old, o.clone(), 0).unwrap_err(), JoinError::Version);

    let join = |auth: HelloAuth, nonce: &str| {
        let mut h = hello(&format!(
            r#"{{"t":"hello","v":5,"room":"{}","id":"guest-0001"}}"#,
            host.code
        ));
        h.room_auth = Some(auth);
        h.server_nonce = nonce.into();
        h
    };
    // knowing the tag isn't enough: a proof of another code, a proof sniffed on another connection
    let wrong = room_proof("ABCDEFGHJKMNPQRS", "n-1", "client-nonce-1");
    assert_eq!(
        hub.join(&join(wrong, "n-1"), o.clone(), 0).unwrap_err(),
        JoinError::NoRoom
    );
    let sniffed = room_proof(&code, "n-1", "client-nonce-1");
    assert_eq!(
        hub.join(&join(sniffed, "n-2"), o.clone(), 0).unwrap_err(),
        JoinError::NoRoom
    );
    // the right one, and the server proves it holds the room's keys
    let (o, mut r) = Outlet::new();
    hub.join(&join(room_proof(&code, "n-3", "client-nonce-3"), "n-3"), o, 0)
        .unwrap();
    let am = auth::room_auth_message(&s.tag, "client-nonce-3", "n-3");
    let expected = auth::encode(&auth::server_signature(&s.server_key, &am));
    assert_eq!(last_of(&drain(&mut r), "welcome")["roomSig"], expected);
}

#[test]
fn guessing_room_codes_is_limited() {
    use crate::hub::CODE_LIMIT;
    let hub = Hub::new(None);
    let (host, _) = join(&hub, r#"{"t":"hello","v":5,"create":true,"id":"host-0001"}"#, 0);
    let (o, _r) = Outlet::new();
    let attempt = |tag: &str, id: &str, address: u8, now| {
        hub.join(
            &from(
                hello(&format!(r#"{{"t":"hello","v":5,"room":"{tag}","id":"{id}"}}"#)),
                address,
            ),
            o.clone(),
            now,
        )
    };
    // the plugin's settings check (no room) isn't a guess
    for _ in 0..50 {
        assert_eq!(attempt("", "checker-1", 1, 0).unwrap_err(), JoinError::NoRoom);
    }
    for i in 0..CODE_LIMIT.burst as usize {
        assert_eq!(
            attempt(&format!("wrong-tag-{i}"), "guesser-1", 1, 0).unwrap_err(),
            JoinError::NoRoom
        );
    }
    // that address waits, for the right code too; others don't
    assert_eq!(attempt(&host.code, "newcomer1", 1, 0).unwrap_err(), JoinError::CodeBusy);
    attempt(&host.code, "newcomer2", 2, 0).unwrap();
    attempt(&host.code, "newcomer1", 1, CODE_LIMIT.refill_ms as i64).unwrap();
}

#[test]
fn many_addresses_guessing_codes_hold_up_newcomers_but_not_members() {
    let hub = server_limited(None);
    let (host, _) = join(&hub, r#"{"t":"hello","v":5,"create":true,"id":"host-0001"}"#, 0);
    let (o, _r) = Outlet::new();
    let attempt = |tag: &str, id: &str, address: u8, now| {
        hub.join(
            &from(
                hello(&format!(r#"{{"t":"hello","v":5,"room":"{tag}","id":"{id}"}}"#)),
                address,
            ),
            o.clone(),
            now,
        )
    };
    for i in 0..SERVER_GUESSES as usize {
        assert_eq!(
            attempt(&format!("wrong-tag-{i}"), "guesser-1", (i % 200) as u8, 0).unwrap_err(),
            JoinError::NoRoom
        );
    }
    assert_eq!(
        attempt(&host.code, "newcomer1", 250, 0).unwrap_err(),
        JoinError::CodeBusy
    );
    attempt(&host.code, "host-0001", 251, 0).unwrap();
}

#[test]
fn by_default_only_the_guessing_addresses_are_held_up() {
    let hub = Hub::new(None);
    let (host, _) = join(&hub, r#"{"t":"hello","v":5,"create":true,"id":"host-0001"}"#, 0);
    let (o, _r) = Outlet::new();
    let attempt = |tag: &str, address: u8| {
        let h = hello(&format!(r#"{{"t":"hello","v":5,"room":"{tag}"}}"#));
        hub.join(&from(h, address), o.clone(), 0)
    };
    for i in 0..1000 {
        attempt(&format!("wrong-tag-{i}"), (i % 200) as u8).unwrap_err();
    }
    attempt(&host.code, 250).unwrap();
}

#[test]
fn knowing_a_public_id_does_not_take_over_a_slot() {
    let hub = Hub::new(None);
    let (host, mut host_rx) = join(
        &hub,
        r#"{"t":"hello","v":5,"create":true,"id":"host-secret-1","name":"H"}"#,
        1000,
    );
    // the guest only knows what the room view shows: the host's public id
    let shown = last_room(&drain(&mut host_rx))["hostId"].as_str().unwrap().to_string();
    assert_eq!(shown, host.id);
    let (guest, _) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"{}"}}"#, host.code, shown),
        1000,
    );
    assert_ne!(guest.id, host.id);
    let view = last_room(&drain(&mut host_rx));
    assert_eq!(view["hostId"], host.id);
    assert_eq!(view["members"].as_array().unwrap().len(), 2);
}

#[test]
fn reconnect_takes_over_slot_and_keeps_order() {
    let hub = Hub::new(None);
    let (s1, _) = join(&hub, r#"{"t":"hello","v":5,"create":true,"id":"aaaaaaaa"}"#, 1);
    let (_b, mut rb) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"bbbbbbbb"}}"#, s1.code),
        2,
    );
    let (s2, mut ra2) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"aaaaaaaa"}}"#, s1.code),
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
    let hub = Hub::new(None);
    let (host, _) = join(
        &hub,
        r#"{"t":"hello","v":5,"create":true,"mode":"host","id":"hhhhhhhh"}"#,
        1000,
    );
    let (guest, mut rg) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"gggggggg"}}"#, host.code),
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
fn host_moves_after_grace() {
    let hub = Hub::new(None);
    let (host, _) = join(&hub, r#"{"t":"hello","v":5,"create":true,"id":"hhhhhhhh"}"#, 0);
    let (guest, mut rg) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"gggggggg"}}"#, host.code),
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
        None,
        Limits {
            rooms: MAX_ROOMS,
            ..Default::default()
        },
    );
    let mut sessions = vec![];
    for i in 0..MAX_ROOMS {
        sessions.push(join(&hub, r#"{"t":"hello","v":5,"create":true}"#, i as i64).0);
    }
    let (o, _r) = Outlet::new();
    assert_eq!(
        hub.join(&hello(r#"{"t":"hello","v":5,"create":true}"#), o.clone(), 500)
            .unwrap_err(),
        JoinError::ServerFull
    );
    hub.leave(&sessions[7], 600);
    hub.leave(&sessions[3], 700);
    hub.join(&hello(r#"{"t":"hello","v":5,"create":true}"#), o, 800)
        .unwrap();
    assert_eq!(hub.room_count(), MAX_ROOMS);
    let st = hub.lock();
    assert!(!st.rooms.contains_key(&sessions[7].code));
    assert!(st.rooms.contains_key(&sessions[3].code));
}

#[test]
fn limits_of_zero_mean_no_limit() {
    let hub = Hub::with_limits(
        None,
        Limits {
            rooms: 0,
            members: 0,
            messages: 0,
            server_guesses: 0,
            address_members: 0,
            address_connections: 0,
            address_rooms: 0,
        },
    );
    let (host, _) = join(
        &hub,
        r#"{"t":"hello","v":5,"create":true,"size":10000,"guard":false}"#,
        0,
    );
    for i in 0..300 {
        join(
            &hub,
            &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"member-{i:03}"}}"#, host.code),
            1,
        );
        join(&hub, r#"{"t":"hello","v":5,"create":true}"#, 1);
    }
    assert_eq!(hub.room_count(), 301);
}

#[test]
fn a_full_room_turns_newcomers_away_but_takes_members_back() {
    let hub = Hub::with_limits(
        None,
        Limits {
            members: 2,
            ..Default::default()
        },
    );
    let (host, _) = join(&hub, r#"{"t":"hello","v":5,"create":true,"id":"host-0001"}"#, 0);
    let guest = format!(r#"{{"t":"hello","v":5,"room":"{}","id":"guest-001"}}"#, host.code);
    join(&hub, &guest, 1);
    let (o, _r) = Outlet::new();
    let stranger = format!(r#"{{"t":"hello","v":5,"room":"{}","id":"stranger1"}}"#, host.code);
    assert_eq!(
        hub.join(&hello(&stranger), o.clone(), 2).unwrap_err(),
        JoinError::RoomFull
    );
    hub.join(&hello(&guest), o, 3).unwrap(); // a reconnect keeps its slot
}

/// A hello as if from a viewer at this address.
fn viewer(json: &str, addr: u8) -> Hello {
    let mut h = hello(json);
    h.viewer = Some([addr; 16]);
    h.site = Some([addr; 16]);
    h
}

#[test]
fn a_room_takes_no_more_than_its_size_or_the_servers() {
    let hub = Hub::with_limits(
        None,
        Limits {
            members: 3,
            ..Default::default()
        },
    );
    let (host, _) = join(
        &hub,
        r#"{"t":"hello","v":5,"create":true,"id":"host-0001","size":2}"#,
        0,
    );
    let member = |i: u32| format!(r#"{{"t":"hello","v":5,"room":"{}","id":"member-{i:03}"}}"#, host.code);
    join(&hub, &member(1), 1);
    let (o, _r) = Outlet::new();
    assert_eq!(
        hub.join(&hello(&member(2)), o.clone(), 2).unwrap_err(),
        JoinError::RoomFull
    );
    // a bigger room still stops at the server's size
    send(&hub, &host, r#"{"t":"size","size":12}"#, 3);
    join(&hub, &member(2), 4);
    assert_eq!(hub.join(&hello(&member(3)), o, 5).unwrap_err(), JoinError::RoomFull);
}

#[test]
fn people_from_one_address_are_limited_by_the_server_always() {
    let hub = Hub::with_limits(
        None,
        Limits {
            address_members: 2,
            ..Default::default()
        },
    );
    let (o, _r) = Outlet::new();
    let host = hub
        .join(
            &viewer(r#"{"t":"hello","v":5,"create":true,"id":"host-0001","guard":false}"#, 1),
            o.clone(),
            0,
        )
        .unwrap();
    let member = |i: u32| format!(r#"{{"t":"hello","v":5,"room":"{}","id":"member-{i:03}"}}"#, host.code);
    hub.join(&viewer(&member(1), 1), o.clone(), 1).unwrap();
    assert_eq!(
        hub.join(&viewer(&member(2), 1), o.clone(), 2).unwrap_err(),
        JoinError::AddressFull,
        "the room's off doesn't count"
    );
    hub.join(&viewer(&member(2), 2), o.clone(), 3).unwrap();
    hub.join(&viewer(&member(1), 1), o.clone(), 4).unwrap(); // a reconnect keeps its slot
    hub.join(&hello(&member(3)), o, 5).unwrap(); // no address we can tell apart: not counted
}

#[test]
fn without_a_server_limit_the_room_decides() {
    let hub = Hub::with_limits(
        None,
        Limits {
            address_members: 0,
            ..Default::default()
        },
    );
    let (o, _r) = Outlet::new();
    let host = hub
        .join(
            &viewer(r#"{"t":"hello","v":5,"create":true,"id":"host-0001"}"#, 1),
            o.clone(),
            0,
        )
        .unwrap();
    let member = |i: u32| format!(r#"{{"t":"hello","v":5,"room":"{}","id":"member-{i:03}"}}"#, host.code);
    for i in 1..8 {
        hub.join(&viewer(&member(i), 1), o.clone(), i64::from(i)).unwrap();
    }
    assert_eq!(
        hub.join(&viewer(&member(8), 1), o.clone(), 10).unwrap_err(),
        JoinError::AddressFull
    );
    send(&hub, &host, r#"{"t":"guard","guard":false}"#, 11);
    hub.join(&viewer(&member(8), 1), o, 12).unwrap();
}

#[test]
fn one_network_opens_a_few_rooms_then_one_a_minute() {
    // a full server closes empty rooms to make way, which would free a network's share at once
    let hub = Hub::with_limits(
        None,
        Limits {
            rooms: 2,
            address_rooms: 2,
            ..Default::default()
        },
    );
    let (o, _r) = Outlet::new();
    let open = |addr: u8, now: i64| hub.join(&viewer(r#"{"t":"hello","v":5,"create":true}"#, addr), o.clone(), now);
    for s in [open(1, 0).unwrap(), open(1, 0).unwrap()] {
        hub.leave(&s, 1);
    }
    for s in [open(2, 2).unwrap(), open(2, 2).unwrap()] {
        hub.leave(&s, 3);
    }
    assert_eq!(open(1, 4).unwrap_err(), JoinError::RoomsBusy);
    open(1, 60_004).unwrap();
}

#[test]
fn one_network_keeps_only_so_many_rooms_open() {
    let hub = Hub::with_limits(
        None,
        Limits {
            address_rooms: 2,
            ..Default::default()
        },
    );
    let (o, _r) = Outlet::new();
    let open = |addr: u8, now: i64| hub.join(&viewer(r#"{"t":"hello","v":5,"create":true}"#, addr), o.clone(), now);
    let first = open(1, 0).unwrap();
    open(1, 0).unwrap();
    // an hour on, it could open more, but still has two
    assert_eq!(open(1, 3_600_000).unwrap_err(), JoinError::RoomsOpen);
    open(2, 3_600_000).unwrap();
    // everyone leaves one of them: room for another, though the empty room is still there
    hub.leave(&first, 3_600_001);
    open(1, 3_600_002).unwrap();
    assert_eq!(open(1, 3_600_003).unwrap_err(), JoinError::RoomsOpen);
    // a network a proxy hides isn't counted
    for _ in 0..3 {
        let mut hidden = hello(r#"{"t":"hello","v":5,"create":true}"#);
        hidden.client = Some([9; 16]);
        hub.join(&hidden, o.clone(), 0).unwrap();
    }
}

#[test]
fn rooms_size_and_guard_are_the_hosts_and_reach_everyone() {
    let hub = Hub::new(None);
    let (host, _) = join(&hub, r#"{"t":"hello","v":5,"create":true,"id":"host-0001"}"#, 0);
    let (guest, mut rg) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"guest-001"}}"#, host.code),
        1,
    );
    let welcome = last_of(&drain(&mut rg), "welcome");
    assert_eq!(welcome["limits"]["members"], 24);
    assert_eq!(welcome["limits"]["perAddress"], 8);
    send(&hub, &guest, r#"{"t":"size","size":2}"#, 2);
    send(&hub, &guest, r#"{"t":"guard","guard":false}"#, 2);
    send(&hub, &host, r#"{"t":"size","size":1}"#, 2); // too small: dropped
    hub.tick(600);
    send(&hub, &host, r#"{"t":"size","size":6}"#, 700);
    send(&hub, &host, r#"{"t":"guard","guard":false}"#, 700);
    hub.tick(1200);
    let room = last_room(&drain(&mut rg));
    assert_eq!(room["size"], 6);
    assert_eq!(room["guard"], false);
}

#[test]
fn empty_rooms_expire() {
    let hub = Hub::new(None);
    let (s, _) = join(&hub, r#"{"t":"hello","v":5,"create":true}"#, 0);
    hub.leave(&s, 0);
    hub.tick(EMPTY_ROOM_MS);
    assert_eq!(hub.room_count(), 1);
    hub.tick(EMPTY_ROOM_MS + 1);
    assert_eq!(hub.room_count(), 0);
}

#[test]
fn pictures_are_stremio_pictures_only_and_follow_changes() {
    let hub = Hub::new(None);
    let (s, mut r) = join(&hub, r#"{"t":"hello","v":5,"create":true,"avatar":7}"#, 0);
    assert_eq!(last_room(&drain(&mut r))["members"][0]["avatar"], 7);
    // a URL (or anything else) is ignored, and doesn't stop the member from joining
    let (_, mut r2) = join(
        &hub,
        r#"{"t":"hello","v":5,"create":true,"avatar":"https://evil.example/x.png"}"#,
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
    send(&hub, &guest, r#"{"t":"wait","wait":"everyone"}"#, 2000);
    send(&hub, &guest, r#"{"t":"maxDiff","maxDiff":9}"#, 2000);
    send(&hub, &guest, r#"{"t":"catchupAt","catchupAt":5}"#, 2000);
    send(&hub, &guest, r#"{"t":"aheadAt","aheadAt":5}"#, 2000);
    send(&hub, &guest, r#"{"t":"rememberHost","rememberHost":true}"#, 2000);
    hub.tick(2000);
    let room = last_room(&drain(&mut rg));
    assert_eq!(
        (
            room["pauseWhen"].as_str(),
            room["wait"].as_str(),
            room["maxDiff"].as_f64(),
            room["catchupAt"].as_f64(),
            room["aheadAt"].as_f64(),
            room["rememberHost"].as_bool(),
        ),
        (
            Some("anyone"),
            Some("off"),
            Some(0.0),
            Some(0.75),
            Some(0.25),
            Some(false)
        )
    );
    send(&hub, &host, r#"{"t":"pauseWhen","pauseWhen":"host"}"#, 3000);
    assert_eq!(last_room(&drain(&mut rg))["pauseWhen"], "host");
    send(&hub, &host, r#"{"t":"catchupAt","catchupAt":0.5}"#, 3000);
    assert_eq!(last_room(&drain(&mut rg))["catchupAt"], 0.5);
    send(&hub, &host, r#"{"t":"aheadAt","aheadAt":1}"#, 3000);
    assert_eq!(last_room(&drain(&mut rg))["aheadAt"], 1.0);
    // a rule that isn't one is ignored
    send(&hub, &host, r#"{"t":"wait","wait":"sometimes"}"#, 3000);
    send(&hub, &host, r#"{"t":"aheadAt","aheadAt":0}"#, 3000);
    hub.tick(3000);
    assert!(last_room(&drain(&mut rg)).is_null());
}

#[test]
fn another_protocol_version_is_refused_clearly() {
    let hub = Hub::new(None);
    let (o, _r) = Outlet::new();
    let old = hello(r#"{"t":"hello","v":2,"create":true}"#);
    let e = hub.join(&old, o, 0).unwrap_err();
    assert_eq!(e, JoinError::Version);
    assert!(e.message().contains("update the plugin"));
}

#[test]
fn a_server_with_its_own_invite_text_tells_whoever_joins() {
    let invite = Invite::new(
        Some("  Movie night at Sam's:  "),
        Some("Bring snacks.\n\n   \nNo spoilers.\n"),
    );
    assert_eq!(invite.text.as_deref(), Some("Movie night at Sam's:"));
    assert_eq!(
        invite.lines,
        Some(vec!["Bring snacks.".to_string(), "No spoilers.".to_string()])
    );
    let (o, mut r) = Outlet::new();
    Hub::new(None)
        .with_invite(invite)
        .join(&hello(r#"{"t":"hello","v":5,"create":true}"#), o, 0)
        .unwrap();
    let w = last_of(&drain(&mut r), "welcome");
    assert_eq!(w["invite"]["text"], "Movie night at Sam's:");
    assert_eq!(w["invite"]["lines"][1], "No spoilers.");
    // only blank lines: invites end at the link
    assert_eq!(Invite::new(None, Some(" \n\n")).lines, Some(vec![]));
    // nothing set: the plugin's own
    let (o, mut r) = Outlet::new();
    Hub::new(None)
        .join(&hello(r#"{"t":"hello","v":5,"create":true}"#), o, 0)
        .unwrap();
    assert!(last_of(&drain(&mut r), "welcome").get("invite").is_none());
    let long = "x".repeat(300);
    assert_eq!(
        Invite::new(Some(&long), None).text.unwrap().chars().count(),
        Invite::MAX_CHARS
    );
}

#[test]
fn a_press_gets_its_id_back() {
    let hub = Hub::new(None);
    let (host, mut rh) = join(
        &hub,
        r#"{"t":"hello","v":5,"create":true,"mode":"host","id":"hhhhhhhh"}"#,
        1000,
    );
    let (guest, mut rg) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":5,"room":"{}","id":"gggggggg"}}"#, host.code),
        1000,
    );
    drain(&mut rh);
    drain(&mut rg);
    send(&hub, &host, r#"{"t":"play","pos":5,"ref":"a1"}"#, 1100);
    assert_eq!(last_of(&drain(&mut rh), "state")["ref"], "a1");
    send(&hub, &guest, r#"{"t":"pause","pos":5,"ref":"b2"}"#, 1200);
    assert_eq!(last_of(&drain(&mut rg), "denied")["ref"], "b2");
    send(&hub, &host, r#"{"t":"rate","rate":99,"ref":"c3"}"#, 1300);
    assert_eq!(last_of(&drain(&mut rh), "denied")["ref"], "c3");
    // without an id it's dropped
    hub.handle(&host, ClientMsg::parse(r#"{"t":"pause","pos":5}"#).unwrap(), 1400);
    assert!(drain(&mut rh).is_empty());
}

#[test]
fn a_sync_says_which_press_of_yours_arrived_last() {
    let hub = Hub::new(None);
    let (host, mut rh) = join(&hub, r#"{"t":"hello","v":5,"create":true,"id":"hhhhhhhh"}"#, 1000);
    send(&hub, &host, r#"{"t":"pause","pos":5,"ref":"x9"}"#, 1100);
    drain(&mut rh);
    send(&hub, &host, r#"{"t":"resync"}"#, 1200);
    let st = last_of(&drain(&mut rh), "state");
    assert_eq!(st["action"], "sync");
    assert_eq!(st["ref"], "x9");
}
