// SPDX-License-Identifier: AGPL-3.0-or-later
//! Monotonic server clock, anchored to the system clock at start so it reads like Unix ms.

use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

static ANCHOR: OnceLock<(Instant, f64)> = OnceLock::new();

fn anchor() -> &'static (Instant, f64) {
    ANCHOR.get_or_init(|| {
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        (Instant::now(), wall)
    })
}

/// Server time in ms, with microseconds (for clock checks).
pub fn now_precise() -> f64 {
    let (start, wall) = anchor();
    wall + start.elapsed().as_secs_f64() * 1000.0
}

/// Server time in whole ms.
pub fn now_ms() -> i64 {
    now_precise() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_and_epoch_based() {
        let a = now_precise();
        let b = now_precise();
        assert!(b >= a);
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as f64;
        assert!((a - wall).abs() < 5_000.0, "{a} vs {wall}");
        assert_eq!(now_ms(), now_precise() as i64);
    }
}
