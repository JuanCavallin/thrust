//! The one clock: the service reads time through the store (`Tx::now`), and [`install`] makes the
//! store ask [`Clock::now`], so leases and event timestamps never disagree.

use jiff::Timestamp;
use tide_store::Store;

/// The time source. With the `test-clock` feature (and in this crate's tests) `TIDE_TEST_NOW`, an
/// ISO-8601 timestamp, freezes it; it is read on every call so a test can move it forward.
pub struct Clock;

impl Clock {
    pub fn now() -> Timestamp {
        #[cfg(any(test, feature = "test-clock"))]
        if let Some(t) = std::env::var("TIDE_TEST_NOW")
            .ok()
            .and_then(|v| parse_iso(&v))
        {
            return t;
        }
        Timestamp::now()
    }
}

/// The JS `Date.prototype.toISOString()` shape the Node plugin writes: millisecond precision, `Z`.
pub fn iso(ts: Timestamp) -> String {
    ts.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Parses a stored timestamp. `None` for anything unreadable, like JS `Date.parse` giving NaN.
pub fn parse_iso(s: &str) -> Option<Timestamp> {
    s.trim().parse::<Timestamp>().ok()
}

/// Makes `store` stamp events with [`Clock::now`].
pub fn install(store: &mut Store) {
    store.set_clock(|| iso(Clock::now()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_round_trips_millis() {
        let t: Timestamp = "2026-01-01T00:00:00.5Z".parse().unwrap();
        assert_eq!(iso(t), "2026-01-01T00:00:00.500Z");
        assert_eq!(parse_iso(&iso(t)), Some(t));
        assert_eq!(parse_iso("not a time"), None);
    }
}
