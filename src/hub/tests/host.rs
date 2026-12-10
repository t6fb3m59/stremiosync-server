// SPDX-License-Identifier: AGPL-3.0-or-later
//! "Remember the host": nobody takes over, and an Only-the-host room drops its title when the host stays away.

use super::*;
use crate::hub::{HOST_GONE_DROP_MS, HOST_GRACE_MS, OFFLINE_MS};

/// `watching_room`, remembering its host; `host_only`: Only the host controls playback.
fn remembering_room(host_only: bool) -> (Hub, Session, Session, mpsc::Receiver<Utf8Bytes>) {
    let (hub, host, guest, mut rg) = watching_room("off");
    send(&hub, &host, r#"{"t":"rememberHost","rememberHost":true}"#, 1000);
    if host_only {
        send(&hub, &host, r#"{"t":"mode","mode":"host"}"#, 1000);
    }
    drain(&mut rg);
    (hub, host, guest, rg)
}

/// The host's connection drops at `at` and they're gone once the slot expires; the guest keeps reporting.
fn host_drops(hub: &Hub, host: &Session, guest: &Session, at: i64) -> i64 {
    send(hub, host, r#"{"t":"ping"}"#, at);
    hub.disconnected(host, at);
    let gone = at + OFFLINE_MS + 1;
    status_at(hub, guest, 10.0, false, None, gone);
    hub.tick(gone);
    gone
}

#[test]
fn nobody_takes_over_from_a_remembered_host() {
    let (hub, host, guest, mut rg) = remembering_room(false);
    let gone = host_drops(&hub, &host, &guest, 1000);
    let view = last_room(&drain(&mut rg));
    assert_eq!(view["hostId"], host.id);
    assert_eq!(view["hostGone"], gone);
    assert!(
        view.get("dropAt").is_none(),
        "everyone can still control: the title stays"
    );
    // long after the grace, still nobody else
    status_at(&hub, &guest, 10.0, false, None, gone + HOST_GRACE_MS + 1000);
    hub.tick(gone + HOST_GRACE_MS + 1000);
    let room = &hub.lock().rooms[&host.code];
    assert_eq!(room.host, host.id);
}

#[test]
fn leaving_on_purpose_counts_the_same() {
    let (hub, host, _guest, mut rg) = remembering_room(false);
    send(&hub, &host, r#"{"t":"bye"}"#, 1500);
    hub.tick(1500);
    assert_eq!(last_room(&drain(&mut rg))["hostId"], host.id);
}

#[test]
fn the_host_gets_the_room_back_with_the_invite() {
    let (hub, host, guest, mut rg) = remembering_room(true);
    let gone = host_drops(&hub, &host, &guest, 1000);
    drain(&mut rg);
    // the same slot id, as the plugin derives it from the room
    let (back, _rb) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":4,"room":"{}","id":"hhhhhhhh"}}"#, host.code),
        gone + 60_000,
    );
    assert_eq!(back.id, host.id);
    let view = last_room(&drain(&mut rg));
    assert_eq!(view["hostId"], host.id);
    assert!(view.get("hostGone").is_none() && view.get("dropAt").is_none());
    assert_eq!(view["media"]["key"], "tt1", "back within the limit: the title is kept");
}

#[test]
fn an_only_the_host_room_pauses_and_drops_its_title_when_the_host_stays_away() {
    let (hub, host, guest, mut rg) = remembering_room(true);
    let gone = host_drops(&hub, &host, &guest, 2000);
    let msgs = drain(&mut rg);
    // paused where the host was last heard, though the room's rule is not to pause for anyone
    let st = last_of(&msgs, "state");
    assert_eq!(
        (
            st["action"].as_str(),
            st["state"]["paused"].as_bool(),
            st["state"]["pos"].as_f64()
        ),
        (Some("away"), Some(true), Some(11.0))
    );
    let view = last_room(&msgs);
    assert_eq!(view["dropAt"], gone + HOST_GONE_DROP_MS);
    // the guest can't play it meanwhile
    send(&hub, &guest, r#"{"t":"play","pos":11,"at":5000}"#, 5000);
    assert_eq!(last_of(&drain(&mut rg), "denied")["ref"], "p1");

    status_at(&hub, &guest, 11.0, true, None, gone + HOST_GONE_DROP_MS - 1);
    hub.tick(gone + HOST_GONE_DROP_MS - 1);
    assert!(no_state(&drain(&mut rg)));
    status_at(&hub, &guest, 11.0, true, None, gone + HOST_GONE_DROP_MS);
    hub.tick(gone + HOST_GONE_DROP_MS);
    let msgs = drain(&mut rg);
    let st = last_of(&msgs, "state");
    assert_eq!(st["action"], "end");
    assert_eq!(st["state"]["paused"], true);
    let view = last_room(&msgs);
    assert_eq!(view["media"]["key"], "");
    assert!(view.get("dropAt").is_none());
    assert_eq!(view["hostId"], host.id, "still their room");
}

#[test]
fn a_shared_room_keeps_its_title_without_the_host() {
    let (hub, host, guest, mut rg) = remembering_room(false);
    let gone = host_drops(&hub, &host, &guest, 2000);
    status_at(&hub, &guest, 10.0, false, None, gone + HOST_GONE_DROP_MS + 1000);
    hub.tick(gone + HOST_GONE_DROP_MS + 1000);
    let msgs = drain(&mut rg);
    assert!(msgs.iter().all(|m| m["action"] != "end"));
    assert_eq!(hub.lock().rooms[&host.code].media.key, "tt1");
}

#[test]
fn promote_still_moves_the_host_role() {
    let (hub, host, guest, mut rg) = remembering_room(true);
    send(&hub, &host, &format!(r#"{{"t":"promote","id":"{}"}}"#, guest.id), 1500);
    assert_eq!(last_room(&drain(&mut rg))["hostId"], guest.id);
}
