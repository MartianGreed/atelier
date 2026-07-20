//! Wall-clock access, injectable so time-dependent formatting is testable.
//!
//! The Zig sources called `milliTimestamp()` from inside formatting helpers
//! (`runtimeLabel`, `relativeTouchedLabel`, `greetingFor`, `buildSubmission`),
//! which made those paths untestable and caused `compute` to sample the clock
//! twice per frame. Everything here takes `now_ms` as a parameter instead.

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since the Unix epoch; `0` if the clock is before the epoch.
pub fn now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis().min(i64::MAX as u128) as i64,
        Err(_) => 0,
    }
}

/// A process-unique suffix for temp-dir names in tests.
///
/// Millisecond timestamps are not unique across tests running in parallel —
/// two fixtures created in the same millisecond would share (and then destroy)
/// each other's directory.
#[cfg(test)]
pub fn test_nonce() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_is_after_2020() {
        assert!(now_ms() > 1_577_836_800_000);
    }
}
