// SPDX-License-Identifier: AGPL-3.0-or-later
//! Who is still there: offline after 3 s of silence, and a short grace for reconnecting.

use super::*;
use crate::hub::OFFLINE_MS;

#[test]
fn a_reconnect_within_the_grace_goes_unnoticed() {
    let (hub, host, guest, mut rg) = watching_room("anyone");
    let (_h2, mut rh) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":4,"room":"{}","id":"xxxxxxxx"}}"#, host.code),
        1000,
    );
    drain(&mut rh);
    // the guest's connection drops (a network switch) right after its last status
    hub.disconnected(&guest, 1100);
    send(&hub, &host, r#"{"t":"ping"}"#, 2500);
    hub.tick(2500);
    // ...and it reconnects 2 s later: same slot, still watching, nobody paused
    let (again, _) = join(
        &hub,
        &format!(
            r#"{{"t":"hello","v":4,"room":"{}","id":"gggggggg","name":"Gus"}}"#,
            host.code
        ),
        3000,
    );
    assert_eq!(again.id, guest.id);
    send(
        &hub,
        &again,
        r#"{"t":"status","key":"tt1","inPlayer":true,"pos":12,"at":3000}"#,
        3000,
    );
    send(&hub, &host, r#"{"t":"ping"}"#, 5000);
    hub.tick(5000);
    let msgs = drain(&mut rh);
    assert!(no_state(&msgs), "{msgs:?}");
    let st = hub.lock();
    let m = &st.rooms[&host.code].members[&guest.id];
    assert!(m.watching && m.connected);
    drop(st);
    let _ = rg.try_recv();
}

#[test]
fn gone_after_the_grace() {
    let (hub, host, guest, _rg) = watching_room("anyone");
    let (_h2, mut rh) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":4,"room":"{}","id":"xxxxxxxx"}}"#, host.code),
        1000,
    );
    drain(&mut rh);
    hub.disconnected(&guest, 1100);
    send(&hub, &host, r#"{"t":"ping"}"#, 1000 + OFFLINE_MS + 1);
    hub.tick(1000 + OFFLINE_MS + 1);
    let msgs = drain(&mut rh);
    // dropped out where it was last heard from (1 s: 10 s in), and out of the room
    let st = last_of(&msgs, "state");
    assert_eq!(
        (st["action"].as_str(), st["state"]["pos"].as_f64()),
        (Some("away"), Some(10.0))
    );
    assert!(
        !last_room(&msgs)["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == guest.id.as_str())
    );
}

#[test]
fn a_silent_connection_is_closed() {
    let (hub, host, _guest, _rg) = watching_room("off");
    let kill = { hub.lock().rooms[&host.code].members[&host.id].out.kill.clone() };
    let closed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = closed.clone();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async move {
        let waiter = tokio::spawn(async move {
            kill.notified().await;
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        tokio::task::yield_now().await;
        hub.tick(1000 + OFFLINE_MS + 1); // the host hasn't sent anything since 1 s
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), waiter).await;
    });
    assert!(closed.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn leaving_on_purpose_takes_effect_at_once() {
    let (hub, host, guest, _rg) = watching_room("off");
    let (_h2, mut rh) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":4,"room":"{}","id":"xxxxxxxx"}}"#, host.code),
        1000,
    );
    drain(&mut rh);
    send(&hub, &guest, r#"{"t":"bye"}"#, 1200);
    let view = last_room(&drain(&mut rh));
    assert!(
        !view["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == guest.id.as_str())
    );
}

#[test]
fn a_host_who_leaves_on_purpose_hands_over_at_once() {
    let (hub, host, guest, mut rg) = watching_room("off");
    drain(&mut rg);
    send(&hub, &host, r#"{"t":"bye"}"#, 1500);
    hub.tick(1500);
    assert_eq!(last_room(&drain(&mut rg))["hostId"], guest.id);
}

#[test]
fn a_server_stall_isnt_anyones_silence() {
    let (hub, host, _guest, _rg) = watching_room("anyone");
    let (_h2, mut rh) = join(
        &hub,
        &format!(r#"{{"t":"hello","v":4,"room":"{}","id":"xxxxxxxx"}}"#, host.code),
        1000,
    );
    drain(&mut rh);
    // the server doesn't run from 1.5 s to 5.5 s; everyone was there until it stopped
    send(&hub, &host, r#"{"t":"ping"}"#, 1500);
    hub.stalled(4000, 5500);
    hub.tick(5500);
    let msgs = drain(&mut rh);
    assert!(no_state(&msgs), "{msgs:?}");
    // but someone still silent after it is offline as usual
    send(&hub, &host, r#"{"t":"ping"}"#, 5500 + OFFLINE_MS);
    hub.tick(5000 + 1000 + OFFLINE_MS + 1);
    let msgs = drain(&mut rh);
    assert_eq!(last_of(&msgs, "state")["action"].as_str(), Some("away"));
}
