//! The context knee: the context size past which a session's turns go to waste noticeably more
//! often than its early ones did. Measured here from this repo's sessions, never borrowed: no
//! controlled study shows where (or whether) restarting beats one long run (docs/continuation.md).
//!
//! Each session keeps its turns and wasted turns per [`KNEE_BIN_TOKENS`] bin of context
//! ([`CtxBin`]). [`knee`] compares, bin by bin from the second one up, the wasted-turn rate of
//! the sessions that reached the bin with the early-turn (first bin) rate of the same sessions,
//! and returns the lowest bin whose rate and the next bin's both stay at least [`KNEE_LIFT`]
//! times their early rate. Under [`KNEE_MIN_SESSIONS`] sessions there is no knee.

use serde::{Deserialize, Serialize};

/// The width of a context bin, in tokens.
pub const KNEE_BIN_TOKENS: u64 = 10_000;
/// Sessions below which [`knee`] returns `None`.
pub const KNEE_MIN_SESSIONS: usize = 30;
/// How far above the early rate a bin's rate must be: 25 percent.
pub const KNEE_LIFT: f64 = 1.25;
/// Turns a bin needs (over its sessions) for its rate to count; a thinner bin breaks a run.
pub const KNEE_MIN_BIN_TURNS: u32 = 20;

/// One session's turns at contexts in `[lo, lo + KNEE_BIN_TOKENS)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CtxBin {
    pub lo: u64,
    pub turns: u32,
    pub wasted: u32,
}

/// The bin floor of a context size.
pub fn bin_of(ctx: u64) -> u64 {
    ctx / KNEE_BIN_TOKENS * KNEE_BIN_TOKENS
}

/// Adds one turn at `ctx` (wasted or not) to a session's bins, kept sorted by `lo`.
pub fn add_turn(bins: &mut Vec<CtxBin>, ctx: u64, turns: u32, wasted: u32) {
    let lo = bin_of(ctx);
    match bins.binary_search_by_key(&lo, |b| b.lo) {
        Ok(i) => {
            bins[i].turns = bins[i].turns.saturating_add(turns);
            bins[i].wasted = bins[i].wasted.saturating_add(wasted);
        }
        Err(i) => bins.insert(i, CtxBin { lo, turns, wasted }),
    }
}

fn rate(turns: u64, wasted: u64) -> f64 {
    if turns == 0 {
        0.0
    } else {
        wasted as f64 / turns as f64
    }
}

/// Whether bin `lo` is over the early rate of the sessions that reached it.
fn lifted(sessions: &[Vec<CtxBin>], lo: u64) -> bool {
    let (mut turns, mut wasted, mut early_turns, mut early_wasted) = (0u64, 0u64, 0u64, 0u64);
    for s in sessions {
        let Some(b) = s.iter().find(|b| b.lo == lo) else {
            continue;
        };
        let Some(first) = s.first() else { continue };
        if first.lo >= lo {
            continue;
        }
        turns += u64::from(b.turns);
        wasted += u64::from(b.wasted);
        early_turns += u64::from(first.turns);
        early_wasted += u64::from(first.wasted);
    }
    if turns < u64::from(KNEE_MIN_BIN_TURNS) || early_turns == 0 {
        return false;
    }
    let (r, early) = (rate(turns, wasted), rate(early_turns, early_wasted));
    r > 0.0 && r >= KNEE_LIFT * early
}

/// The lowest context size where the wasted-turn rate stays at least [`KNEE_LIFT`] times the
/// same sessions' early-turn rate for two consecutive bins; `None` under [`KNEE_MIN_SESSIONS`]
/// sessions (a session with no turns does not count) or when no two bins in a row qualify.
pub fn knee(sessions: &[Vec<CtxBin>]) -> Option<u64> {
    let sessions: Vec<Vec<CtxBin>> = sessions
        .iter()
        .filter(|s| s.iter().any(|b| b.turns > 0))
        .map(|s| {
            let mut s = s.clone();
            s.sort_by_key(|b| b.lo);
            s
        })
        .collect();
    if sessions.len() < KNEE_MIN_SESSIONS {
        return None;
    }
    let mut los: Vec<u64> = sessions.iter().flatten().map(|b| b.lo).collect();
    los.sort_unstable();
    los.dedup();
    // The first bin is the early rate itself.
    for (i, &lo) in los.iter().enumerate().skip(1) {
        let next = lo + KNEE_BIN_TOKENS;
        if los.get(i + 1) == Some(&next) && lifted(&sessions, lo) && lifted(&sessions, next) {
            return Some(lo);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session with `turns` turns per bin from 0 up to `top` bins, wasting `w(bin)` in each.
    fn session(top: u64, turns: u32, w: impl Fn(u64) -> u32) -> Vec<CtxBin> {
        let mut bins = Vec::new();
        for i in 0..top {
            add_turn(&mut bins, i * KNEE_BIN_TOKENS + 1, turns, w(i));
        }
        bins
    }

    #[test]
    fn none_under_thirty_sessions() {
        let s: Vec<_> = (0..29).map(|_| session(6, 10, |b| b as u32)).collect();
        assert_eq!(knee(&s), None);
        let mut s = s;
        s.push(Vec::new());
        assert_eq!(knee(&s), None, "an empty session does not count");
        s.push(session(6, 10, |b| b as u32));
        assert!(knee(&s).is_some());
    }

    #[test]
    fn finds_the_lowest_bin_with_two_lifted_in_a_row() {
        // 1 in 10 wasted early; bin 2 alone spikes, bins 4 and 5 stay up.
        let w = |b: u64| match b {
            2 => 5,
            4 | 5 => 3,
            _ => 1,
        };
        let s: Vec<_> = (0..30).map(|_| session(7, 10, w)).collect();
        assert_eq!(knee(&s), Some(4 * KNEE_BIN_TOKENS));
    }

    #[test]
    fn a_flat_rate_has_no_knee() {
        let s: Vec<_> = (0..40).map(|_| session(8, 10, |_| 2)).collect();
        assert_eq!(knee(&s), None);
        let zero: Vec<_> = (0..40).map(|_| session(8, 10, |_| 0)).collect();
        assert_eq!(knee(&zero), None);
    }

    #[test]
    fn thin_bins_do_not_count() {
        // Only one session reaches the high bins: too few turns there.
        let mut s: Vec<_> = (0..30).map(|_| session(2, 10, |_| 1)).collect();
        s.push(session(6, 5, |b| if b >= 2 { 5 } else { 0 }));
        assert_eq!(knee(&s), None);
    }

    #[test]
    fn add_turn_keeps_bins_sorted() {
        let mut b = Vec::new();
        add_turn(&mut b, 25_000, 1, 0);
        add_turn(&mut b, 3_000, 1, 1);
        add_turn(&mut b, 29_999, 1, 1);
        assert_eq!(
            b,
            [
                CtxBin {
                    lo: 0,
                    turns: 1,
                    wasted: 1
                },
                CtxBin {
                    lo: 20_000,
                    turns: 2,
                    wasted: 1
                }
            ]
        );
    }
}
