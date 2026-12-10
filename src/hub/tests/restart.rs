// SPDX-License-Identifier: AGPL-3.0-or-later
//! Saving the rooms on shutdown and loading them in a new server.

use super::*;
use crate::hub::{JoinError, PROTO_VERSION, RESTORE_GRACE_MS, SNAPSHOT_MAX_AGE_MS};

#[test]
fn nothing_saved_when_nobody_is_connected() {
    let hub = Hub::new(None);
    assert!(hub.snapshot(0).is_none());
    let (s, _) = join(&hub, r#"{"t":"hello","v":4,"create":true}"#, 0);
    hub.disconnected(&s, 10);
    assert!(hub.snapshot(20).is_none());
}

#[test]
fn a_restarted_server_takes_everyone_back_into_their_room() {
    let (old, host, guest, _) = watching_room("anyone");
    send(&old, &host, r#"{"t":"catchupAt","catchupAt":3}"#, 4_000);
    let bytes = old.snapshot(5_000).unwrap();
    let new = Hub::new(None);
    assert_eq!(new.restore(&bytes, 20_000), Ok(1));

    // nobody back yet, well past the usual offline limit: the room keeps playing and keeps their slots
    new.tick(20_000 + RESTORE_GRACE_MS - 1);
    let (o, mut rg) = Outlet::new();
    let g = new
        .join(
            &hello(&format!(
                r#"{{"t":"hello","v":4,"room":"{}","id":"gggggggg","name":"Gus"}}"#,
                host.code
            )),
            o,
            20_000 + RESTORE_GRACE_MS - 1,
        )
        .unwrap();
    assert_eq!(g.id, guest.id);
    let msgs = drain(&mut rg);
    let room = last_room(&msgs);
    assert_eq!(room["hostId"], host.id, "the host stays host while away");
    assert_eq!(room["media"]["key"], "tt1");
    assert_eq!(room["members"].as_array().unwrap().len(), 2);
    assert_eq!(room["catchupAt"], 3.0);
    let gus = room["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == guest.id)
        .unwrap();
    assert_eq!(gus["name"], "Gus");
    let st = &last_of(&msgs, "state")["state"];
    assert_eq!(st["paused"], false, "still playing");
    assert_eq!(st["pos"], 10.0);
}

#[test]
fn restored_slots_expire_after_the_grace() {
    let (old, host, _, _) = watching_room("off");
    let new = Hub::new(None);
    new.restore(&old.snapshot(5_000).unwrap(), 6_000).unwrap();
    join(
        &new,
        &format!(r#"{{"t":"hello","v":4,"room":"{}","id":"hhhhhhhh"}}"#, host.code),
        7_000,
    );
    new.tick(6_000 + RESTORE_GRACE_MS + 1);
    let st = new.lock();
    let room = &st.rooms[&host.code];
    assert_eq!(room.members.len(), 1, "the guest who never came back is gone");
}

#[test]
fn someone_who_never_comes_back_leaves_quietly() {
    // "pause when anyone drops out": leaving during the restart isn't a dropout, the room plays on
    let (old, host, _, _) = watching_room("anyone");
    let new = Hub::new(None);
    new.restore(&old.snapshot(5_000).unwrap(), 6_000).unwrap();
    let (h, mut rh) = join(
        &new,
        &format!(r#"{{"t":"hello","v":4,"room":"{}","id":"hhhhhhhh"}}"#, host.code),
        7_000,
    );
    // the host reports in every second, as players do
    let end = 6_000 + RESTORE_GRACE_MS + 1;
    let mut t = 7_000;
    while t < end {
        status_at(&new, &h, 15.0 + (t - 7_000) as f64 / 1000.0, false, None, t);
        new.tick(t);
        t += 1_000;
    }
    drain(&mut rh);
    status_at(&new, &h, 15.0 + (end - 7_000) as f64 / 1000.0, false, None, end);
    new.tick(end);
    let msgs = drain(&mut rh);
    assert!(no_state(&msgs), "no pause: {msgs:?}");
    assert_eq!(last_room(&msgs)["members"].as_array().unwrap().len(), 1);
}

#[test]
fn a_room_nobody_comes_back_to_closes_quietly() {
    let (old, host, _, _) = watching_room("anyone");
    let (other, _) = join(&old, r#"{"t":"hello","v":4,"create":true,"id":"oooooooo"}"#, 0);
    let new = Hub::new(None);
    assert_eq!(new.restore(&old.snapshot(5_000).unwrap(), 6_000), Ok(2));
    // only the second room's member comes back
    join(
        &new,
        &format!(r#"{{"t":"hello","v":4,"room":"{}","id":"oooooooo"}}"#, other.code),
        7_000,
    );
    new.tick(6_000 + RESTORE_GRACE_MS + 1);
    assert_eq!(new.room_count(), 1, "closed at once, not after the usual 10 minutes");
    let (o, _r) = Outlet::new();
    let back_late = format!(r#"{{"t":"hello","v":4,"room":"{}","id":"hhhhhhhh"}}"#, host.code);
    assert_eq!(
        new.join(&hello(&back_late), o, 6_000 + RESTORE_GRACE_MS + 2)
            .unwrap_err(),
        JoinError::NoRoom
    );
}

#[test]
fn stale_or_foreign_snapshots_are_refused() {
    let (old, _, _, _) = watching_room("off");
    let bytes = old.snapshot(5_000).unwrap();
    let new = Hub::new(None);
    assert!(new.restore(&bytes, 5_000 + SNAPSHOT_MAX_AGE_MS + 1).is_err());
    assert!(new.restore(&bytes, 5_000 - 120_000).is_err(), "from the future");
    assert!(new.restore(b"{}", 5_000).is_err());
    let mut other = bytes.clone();
    other[5] = 99; // another format version
    assert!(new.restore(&other, 5_000).is_err());
    let mut other = bytes.clone();
    other[6] = PROTO_VERSION as u8 + 1; // rooms from another protocol version
    assert!(new.restore(&other, 5_000).unwrap_err().contains("protocol"));
    assert!(new.restore(&bytes[..bytes.len() / 2], 5_000).is_err(), "cut short");
    assert_eq!(new.room_count(), 0);
}

#[test]
fn everyone_connected_hears_the_restart() {
    let (hub, _, _, mut rg) = watching_room("off");
    drain(&mut rg);
    hub.restarting();
    assert_eq!(last_of(&drain(&mut rg), "restart")["t"], "restart");
}
