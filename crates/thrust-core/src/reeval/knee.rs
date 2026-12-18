//! The context knee: the context size past which a session's turns go to waste noticeably more
//! often than its early ones did. Measured here from this repo's sessions, never borrowed: no
//! controlled study shows where (or whether) restarting beats one long run (docs/continuation.md).
//!
//! Each session keeps its turns and wasted turns per [`KNEE_BIN_TOKENS`] bin of context
//! ([`CtxBin`]). [`knee`] compares, bin by bin from the second one up, the wasted-turn rate of
//! the sessions that reached the bin with the early-turn (first bin) rate of the same sessions,
//! and returns the lowest bin whose rate and the next bin's both stay at least [`KNEE_LIFT`]
//! times their early rate. Under [`KNEE_MIN_SESSIONS`] sessions there is no knee.

use std::collections::BTreeMap;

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

/// The pooled wasted-turn rate of bin `lo` and the early-turn (first bin) rate of the same
/// sessions, over the sessions that reached `lo` past their first bin; `None` when the bin is
/// thin (under [`KNEE_MIN_BIN_TURNS`] turns) or those sessions have no early turns.
fn pooled(sessions: &[Vec<CtxBin>], lo: u64) -> Option<(f64, f64)> {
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
        return None;
    }
    Some((rate(turns, wasted), rate(early_turns, early_wasted)))
}

/// Whether bin `lo` is over the early rate of the sessions that reached it.
fn lifted(sessions: &[Vec<CtxBin>], lo: u64) -> bool {
    pooled(sessions, lo).is_some_and(|(r, early)| r > 0.0 && r >= KNEE_LIFT * early)
}

/// The sessions that count (some turn), each with its bins sorted by `lo`.
fn counted(sessions: &[Vec<CtxBin>]) -> Vec<Vec<CtxBin>> {
    sessions
        .iter()
        .filter(|s| s.iter().any(|b| b.turns > 0))
        .map(|s| {
            let mut s = s.clone();
            s.sort_by_key(|b| b.lo);
            s
        })
        .collect()
}

/// The lowest context size where the wasted-turn rate stays at least [`KNEE_LIFT`] times the
/// same sessions' early-turn rate for two consecutive bins; `None` under [`KNEE_MIN_SESSIONS`]
/// sessions (a session with no turns does not count) or when no two bins in a row qualify.
pub fn knee(sessions: &[Vec<CtxBin>]) -> Option<u64> {
    let sessions = counted(sessions);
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

/// The knee of each model: `sessions` pair a session's model (when it is known) with its bins.
/// A model needs [`KNEE_MIN_SESSIONS`] sessions of its own and a knee among them; a session of an
/// unknown model counts only in [`knee`] over all sessions, so with no model recorded this is
/// empty.
pub fn knee_by_model(sessions: &[(Option<String>, Vec<CtxBin>)]) -> BTreeMap<String, u64> {
    let mut by: BTreeMap<&str, Vec<Vec<CtxBin>>> = BTreeMap::new();
    for (model, bins) in sessions {
        if let Some(m) = model {
            by.entry(m.as_str()).or_default().push(bins.clone());
        }
    }
    by.into_iter()
        .filter_map(|(m, s)| Some((m.to_owned(), knee(&s)?)))
        .collect()
}

/// For each bin from `from` up that is not thin, `(lo, excess)`: how far its pooled wasted-turn
/// rate is above the early-turn rate of the same sessions, floored at 0. The sessions are
/// counted as [`knee`] counts them, with no minimum.
pub fn excess_by_bin(sessions: &[Vec<CtxBin>], from: u64) -> Vec<(u64, f64)> {
    let sessions = counted(sessions);
    let mut los: Vec<u64> = sessions
        .iter()
        .flatten()
        .map(|b| b.lo)
        .filter(|&lo| lo >= from)
        .collect();
    los.sort_unstable();
    los.dedup();
    los.into_iter()
        .filter_map(|lo| {
            let (r, early) = pooled(&sessions, lo)?;
            Some((lo, (r - early).max(0.0)))
        })
        .collect()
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
    fn excess_is_the_rate_over_the_early_rate_from_a_bin_up() {
        // 1 turn in 10 wasted early, then 2, 3, 4 and 5 in bins 3 to 6; bin 1 is better than
        // early (0 wasted), so its excess floors at 0.
        let w = |b: u64| match b {
            0 => 1,
            1 => 0,
            2 => 1,
            _ => b as u32 - 1,
        };
        let s: Vec<_> = (0..30).map(|_| session(7, 10, w)).collect();
        let ex = excess_by_bin(&s, 2 * KNEE_BIN_TOKENS);
        let los: Vec<u64> = ex.iter().map(|e| e.0).collect();
        assert_eq!(los, [20_000, 30_000, 40_000, 50_000, 60_000]);
        let want = [0.0, 0.1, 0.2, 0.3, 0.4];
        for ((_, got), want) in ex.iter().zip(want) {
            assert!((got - want).abs() < 1e-9, "{ex:?}");
        }
        // The first bin is the early rate itself, so it has no sessions past it.
        let all = excess_by_bin(&s, 0);
        assert_eq!(all[0], (10_000, 0.0), "better than early floors at 0");
        // A thin bin is left out: one session reaches the top bin with 5 turns.
        let mut s = s;
        s.push(session(9, 5, |_| 5));
        assert!(excess_by_bin(&s, 0).iter().all(|e| e.0 < 70_000));
    }

    #[test]
    fn each_model_has_its_own_knee_from_its_own_sessions() {
        // Waste doubles from bin 2 up on model a, from bin 4 up on model b.
        let from = |b0: u64| move |b: u64| if b >= b0 { 4 } else { 1 };
        let mut s: Vec<(Option<String>, Vec<CtxBin>)> = Vec::new();
        s.extend((0..30).map(|_| (Some("a".to_owned()), session(7, 10, from(2)))));
        s.extend((0..30).map(|_| (Some("b".to_owned()), session(7, 10, from(4)))));
        // Too few of their own, and no model at all: left out of the per-model knees.
        s.extend((0..29).map(|_| (Some("c".to_owned()), session(7, 10, from(2)))));
        s.extend((0..40).map(|_| (None, session(7, 10, from(2)))));
        let k = knee_by_model(&s);
        assert_eq!(
            k,
            BTreeMap::from([
                ("a".to_owned(), 2 * KNEE_BIN_TOKENS),
                ("b".to_owned(), 4 * KNEE_BIN_TOKENS)
            ])
        );
        // Pooled over every session there is still the one global knee.
        let all: Vec<Vec<CtxBin>> = s.iter().map(|(_, b)| b.clone()).collect();
        assert_eq!(knee(&all), Some(2 * KNEE_BIN_TOKENS));
        // No model recorded: nothing per model.
        let none: Vec<(Option<String>, Vec<CtxBin>)> =
            (0..40).map(|_| (None, session(7, 10, from(2)))).collect();
        assert!(knee_by_model(&none).is_empty());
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
