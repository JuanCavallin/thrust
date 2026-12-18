//! Context rot: the chance an attempt fails grows with the context it runs in. Zero up to the
//! context knee ([`crate::reeval::knee`]), then rising linearly per 10k tokens, never above a
//! cap. The knee and the slope are measured on the repo's recorded sessions
//! ([`RotCurve::fit`]); without them there is no curve and the simulator is unchanged.
//!
//! The curve reads the excess wasted-turn rate past the knee (a turn that re-reads an unchanged
//! file, reruns an identical failing command or follows the last green test) as the chance an
//! attempt goes to waste. That is a proxy, not a measured failure rate: it is the one signal the
//! sessions record per context bin. Each failure adds rework like a merge conflict does
//! (`duration * rework_frac`), as an expectation, so the simulation stays deterministic.

use serde::Serialize;

use super::nonneg;
use crate::reeval::knee::{CtxBin, KNEE_BIN_TOKENS, excess_by_bin, knee};

/// No attempt fails more often than this, however large the context.
pub const ROT_CAP: f64 = 0.5;

/// The failure curve of one repo's sessions.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct RotCurve {
    /// Context at and under which an attempt does not rot.
    pub knee_tokens: u64,
    /// Failure probability added per [`KNEE_BIN_TOKENS`] of context past the knee.
    pub per_10k: f64,
    pub cap: f64,
}

impl RotCurve {
    /// The probability an attempt fails at `ctx` tokens of context.
    pub fn p_fail(&self, ctx: u64) -> f64 {
        if ctx <= self.knee_tokens {
            return 0.0;
        }
        let past = (ctx - self.knee_tokens) as f64 / KNEE_BIN_TOKENS as f64;
        nonneg(self.per_10k * past).min(nonneg(self.cap).min(1.0))
    }

    /// The curve of the recorded sessions' context bins: their knee, and the slope of the
    /// excess wasted-turn rate against the distance past it (least squares through the origin,
    /// each bin at its middle). `None` without a knee ([`knee`] needs 30 sessions) or without a
    /// positive slope.
    pub fn fit(sessions: &[Vec<CtxBin>]) -> Option<RotCurve> {
        let knee_tokens = knee(sessions)?;
        let (mut xy, mut xx) = (0.0, 0.0);
        for (lo, excess) in excess_by_bin(sessions, knee_tokens) {
            let past = (lo - knee_tokens) as f64 / KNEE_BIN_TOKENS as f64 + 0.5;
            xy += past * excess;
            xx += past * past;
        }
        let per_10k = if xx > 0.0 { xy / xx } else { 0.0 };
        (per_10k.is_finite() && per_10k > 0.0).then_some(RotCurve {
            knee_tokens,
            per_10k,
            cap: ROT_CAP,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reeval::knee::add_turn;

    /// A session with `turns` turns in each of the first `top` bins, wasting `w(bin)` of them.
    fn session(top: u64, turns: u32, w: impl Fn(u64) -> u32) -> Vec<CtxBin> {
        let mut bins = Vec::new();
        for i in 0..top {
            add_turn(&mut bins, i * KNEE_BIN_TOKENS + 1, turns, w(i));
        }
        bins
    }

    #[test]
    fn p_fail_is_zero_to_the_knee_then_rises_to_the_cap() {
        let c = RotCurve {
            knee_tokens: 40_000,
            per_10k: 0.1,
            cap: 0.3,
        };
        assert_eq!(c.p_fail(0), 0.0);
        assert_eq!(c.p_fail(40_000), 0.0);
        assert!((c.p_fail(50_000) - 0.1).abs() < 1e-12);
        assert!((c.p_fail(65_000) - 0.25).abs() < 1e-12);
        assert_eq!(c.p_fail(90_000), 0.3);
        assert_eq!(c.p_fail(u64::MAX), 0.3);
        // A broken curve never fails more than 1 or less than 0.
        let bad = RotCurve {
            knee_tokens: 0,
            per_10k: f64::NAN,
            cap: 7.0,
        };
        assert_eq!(bad.p_fail(50_000), 0.0);
        assert!(
            RotCurve {
                per_10k: 9.0,
                ..bad
            }
            .p_fail(50_000)
                <= 1.0
        );
    }

    #[test]
    fn no_curve_without_a_knee() {
        let few: Vec<_> = (0..29).map(|_| session(8, 10, |b| b as u32)).collect();
        assert_eq!(RotCurve::fit(&few), None);
        let flat: Vec<_> = (0..40).map(|_| session(8, 10, |_| 2)).collect();
        assert_eq!(RotCurve::fit(&flat), None);
        assert_eq!(RotCurve::fit(&[]), None);
    }

    #[test]
    fn the_slope_follows_the_waste_past_the_knee() {
        // 1 turn in 10 is wasted early; from bin 3 the waste climbs 1 turn in 10 per bin.
        let w = |b: u64| if b < 3 { 1 } else { (b - 2) as u32 + 1 };
        let s: Vec<_> = (0..30).map(|_| session(7, 10, w)).collect();
        let c = RotCurve::fit(&s).unwrap();
        assert_eq!(c.knee_tokens, 3 * KNEE_BIN_TOKENS);
        assert_eq!(c.cap, ROT_CAP);
        // Excess over the early 0.1 rate: 0.1, 0.2, 0.3, 0.4 at 0.5, 1.5, 2.5, 3.5 bins past.
        assert!(c.per_10k > 0.09 && c.per_10k < 0.13, "{c:?}");
        assert!(c.p_fail(6 * KNEE_BIN_TOKENS) > c.p_fail(4 * KNEE_BIN_TOKENS));
        assert_eq!(c.p_fail(3 * KNEE_BIN_TOKENS), 0.0);
    }
}
