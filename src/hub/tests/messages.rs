// SPDX-License-Identifier: AGPL-3.0-or-later
//! Parsing and cleaning what clients send.

use serde_json::json;

use super::*;
use crate::hub::msg::ClientMsg;
use crate::hub::{CODE_ALPHABET, avatar_index, clamp_name, clamp_pos, clamp_str, clean_src, new_code, norm_code};

#[test]
fn unknown_fields_are_ignored_and_missing_ones_default() {
    match msg(r#"{"t":"seek","pos":200.5,"something":"new","nested":{"a":1}}"#) {
        ClientMsg::Seek(p) => {
            assert_eq!(p.pos, 200.5);
            assert_eq!(p.at, 0.0);
            assert_eq!(p.rate, 0.0);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_field_of_the_wrong_type_or_an_unknown_kind_is_rejected() {
    assert!(ClientMsg::parse(r#"{"t":"seek","pos":"ten"}"#).is_none());
    assert!(ClientMsg::parse(r#"{"t":"status","inPlayer":"yes"}"#).is_none());
    assert!(ClientMsg::parse(r#"{"t":"teleport","pos":1}"#).is_none());
    assert!(ClientMsg::parse(r#"{"pos":1}"#).is_none());
    assert!(ClientMsg::parse("not json").is_none());
}

#[test]
fn fractional_timestamps_accepted() {
    match msg(r#"{"t":"seek","pos":200.5,"at":1796318130167.8333}"#) {
        ClientMsg::Seek(p) => assert_eq!(p.at as i64, 1796318130167),
        other => panic!("{other:?}"),
    }
}

#[test]
fn clock_checks_ride_on_statuses_and_pings() {
    assert_eq!(msg(r#"{"t":"status","c":12.5}"#).clock_check(), Some(12.5));
    assert_eq!(msg(r#"{"t":"status"}"#).clock_check(), None);
    assert_eq!(msg(r#"{"t":"ping","c":7}"#).clock_check(), Some(7.0));
    assert_eq!(msg(r#"{"t":"ping"}"#).clock_check(), Some(0.0));
    assert_eq!(msg(r#"{"t":"play","pos":1}"#).clock_check(), None);
}

#[test]
fn room_codes() {
    let mut seen = std::collections::HashSet::new();
    for _ in 0..1000 {
        let c = new_code();
        assert_eq!(c.len(), 6);
        assert!(c.bytes().all(|b| CODE_ALPHABET.contains(&b)), "bad code {c}");
        seen.insert(c);
    }
    assert!(seen.len() >= 990, "too many repeats: {}", seen.len());
    assert_eq!(norm_code(" p6v-dy6 "), "P6VDY6");
}

#[test]
fn clamping() {
    assert_eq!(clamp_str("héllo", 2), "h"); // never splits a character
    assert_eq!(clamp_str("a\u{1}b\nc", 10), "abc");
    assert_eq!(clamp_name("  \u{7}  "), "Guest");
    assert_eq!(clamp_name(&"x".repeat(40)).len(), 24);
    assert_eq!(clamp_pos(f64::NAN), 0.0);
    assert_eq!(clamp_pos(-5.0), 0.0);
}

#[test]
fn avatars_are_stremio_pictures_only() {
    for (v, want) in [
        (json!(3), Some(json!(3))),
        (json!(11), Some(json!(11))),
        (json!("default"), Some(json!("default"))),
        (json!("anonymous"), Some(json!("anonymous"))),
        (json!(12), None),
        (json!(-1), None),
        (json!(2.5), None),
        (json!("https://x.example/a.png"), None),
    ] {
        assert_eq!(avatar_index(Some(&v)), want, "{v}");
    }
    assert_eq!(avatar_index(None), None);
}

#[test]
fn source_fingerprints_are_cleaned() {
    let ok = "0123456789abcdef".to_string();
    let src = vec![
        ok.clone(),
        "XYZ".into(),
        "0123456789ABCDEF".into(),
        "https://x/key".into(),
        ok.clone(),
    ];
    assert_eq!(clean_src(&src), vec![ok.clone(), ok]);
}
