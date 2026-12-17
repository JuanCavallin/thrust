//! Estimates for tasks without one, from priors calibrated on the repo's history, and the
//! session spin-up the cost model charges per task.

use std::collections::BTreeMap;

use serde::Serialize;

use super::{CostModel, Estimate};

/// Minutes per acceptance criterion when the repo has no history.
pub const DEFAULT_MIN_PER_CRITERION: f64 = 20.0;

/// Below this many samples the priors are thin and the high end widens.
const THIN_SAMPLES: u32 = 5;

/// Single-session samples a spin-up median needs before it replaces the cost model's constant.
pub const MIN_SPINUP_SAMPLES: u32 = 3;

/// History samples needed before a planner's own estimate is blended toward the prior.
pub const MIN_BLEND_SAMPLES: u32 = THIN_SAMPLES;

/// The prior's weight in a blend is `samples / (samples + BLEND_K)`: 1/3 at 5 samples, 2/3 at
/// 20, toward 1 as history grows.
const BLEND_K: f64 = 10.0;

/// What is known about a task before it runs.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct TaskFacts {
    pub criteria: u32,
    pub scope_files: u32,
    pub lang: crate::archmap::Lang,
}

/// Median minutes by criterion count, from `samples` finished tasks, and the session spin-up
/// (the cost model's constants until `spinup_samples` reaches [`MIN_SPINUP_SAMPLES`]).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Priors {
    pub median_by_criteria: BTreeMap<u32, f64>,
    pub samples: u32,
    /// Minutes a session spends before its work starts.
    pub spinup_min: f64,
    /// Tokens a session spends on its spin-up.
    pub spinup_tokens: u64,
    /// Single-session tasks the spin-up was measured on; 0 when it is the constants.
    pub spinup_samples: u32,
    /// Minutes one merge holds the merge queue (rebase, verify, land).
    pub merge_gate_min: f64,
    /// Landed merges the merge gate was measured on; 0 when it is the constant.
    pub merge_samples: u32,
}

impl Default for Priors {
    fn default() -> Self {
        let c = CostModel::default();
        Priors {
            median_by_criteria: BTreeMap::new(),
            samples: 0,
            spinup_min: c.spinup_min,
            spinup_tokens: c.spinup_tokens,
            spinup_samples: 0,
            merge_gate_min: c.merge_gate_min,
            merge_samples: 0,
        }
    }
}

/// One finished task that ran in exactly one headless session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SessionSample {
    /// The session's length.
    pub minutes: f64,
    /// Minutes from the session's start to its first tool step; `None` without steps.
    pub startup_min: Option<f64>,
    /// The session's tokens (prompt side and output); 0 when none were recorded.
    pub tokens: u64,
}

impl Priors {
    /// The priors with the spin-up measured on single-session tasks. Spin-up minutes are the
    /// median time to a session's first tool step; spin-up tokens the median of each session's
    /// tokens times its spin-up share of the session. Each needs [`MIN_SPINUP_SAMPLES`] usable
    /// samples (finite, positive, startup within the session), else it keeps its value.
    /// `spinup_samples` counts the samples behind the minutes.
    pub fn with_spinup(mut self, sessions: &[SessionSample]) -> Priors {
        let usable: Vec<(f64, f64, u64)> = sessions
            .iter()
            .filter_map(|s| {
                let start = s.startup_min?;
                (s.minutes.is_finite()
                    && s.minutes > 0.0
                    && start.is_finite()
                    && start > 0.0
                    && start <= s.minutes)
                    .then_some((s.minutes, start, s.tokens))
            })
            .collect();
        if usable.len() >= MIN_SPINUP_SAMPLES as usize {
            self.spinup_min = median(usable.iter().map(|u| u.1).collect());
            self.spinup_samples = u32::try_from(usable.len()).unwrap_or(u32::MAX);
        }
        let tokens: Vec<f64> = usable
            .iter()
            .filter(|u| u.2 > 0)
            .map(|&(minutes, start, tokens)| tokens as f64 * start / minutes)
            .collect();
        if tokens.len() >= MIN_SPINUP_SAMPLES as usize {
            self.spinup_tokens = median(tokens).round() as u64;
        }
        self
    }

    /// The priors with the merge gate measured on landed merges: the median of their minutes
    /// from the merge starting to landing. Needs [`MIN_SPINUP_SAMPLES`] usable samples (finite
    /// and positive), else it keeps the cost model's constant.
    pub fn with_merge_gate(mut self, minutes: &[f64]) -> Priors {
        let usable: Vec<f64> = minutes
            .iter()
            .copied()
            .filter(|m| m.is_finite() && *m > 0.0)
            .collect();
        if usable.len() >= MIN_SPINUP_SAMPLES as usize {
            self.merge_samples = u32::try_from(usable.len()).unwrap_or(u32::MAX);
            self.merge_gate_min = median(usable);
        }
        self
    }

    /// The cost model with this repo's spin-up and merge gate.
    pub fn cost_model(&self) -> CostModel {
        CostModel {
            spinup_min: self.spinup_min,
            spinup_tokens: self.spinup_tokens,
            merge_gate_min: self.merge_gate_min,
            ..CostModel::default()
        }
    }

    /// The prior's weight when blending a planner's estimate: 0 below [`MIN_BLEND_SAMPLES`].
    pub fn blend_weight(&self) -> f64 {
        if self.samples < MIN_BLEND_SAMPLES {
            return 0.0;
        }
        let n = f64::from(self.samples);
        n / (n + BLEND_K)
    }
}

/// `plan` moved toward `prior` by weight `w` (0 keeps the plan, 1 takes the prior), point by
/// point.
pub fn blend(plan: &Estimate, prior: &Estimate, w: f64) -> Estimate {
    let w = if w.is_finite() {
        w.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mix = |a: f64, b: f64| (1.0 - w) * a + w * b;
    Estimate {
        low: mix(plan.low, prior.low),
        mode: mix(plan.mode, prior.mode),
        high: mix(plan.high, prior.high),
    }
}

/// The median of a non-empty sample.
fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let m = v.len() / 2;
    if v.len() % 2 == 1 {
        v[m]
    } else {
        (v[m - 1] + v[m]) / 2.0
    }
}

/// Priors from (facts, minutes) of finished tasks. Durations that are not finite and positive
/// are skipped. The spin-up stays the cost model's (see [`Priors::with_spinup`]).
pub fn calibrate(history: &[(TaskFacts, f64)]) -> Priors {
    let mut by: BTreeMap<u32, Vec<f64>> = BTreeMap::new();
    let mut samples = 0u32;
    for (facts, minutes) in history {
        if minutes.is_finite() && *minutes > 0.0 {
            by.entry(facts.criteria).or_default().push(*minutes);
            samples += 1;
        }
    }
    let median_by_criteria = by.into_iter().map(|(k, v)| (k, median(v))).collect();
    Priors {
        median_by_criteria,
        samples,
        ..Priors::default()
    }
}

/// A three-point estimate for a task from the priors. The mode is the median for the task's
/// criterion count; a count without history scales the nearest known count's per-criterion
/// median (ties go to the lower count); without any history it is
/// `DEFAULT_MIN_PER_CRITERION` per criterion. Low is 0.6 x mode and high 2 x mode (2.5 x when
/// the priors are thin): task durations skew right.
pub fn estimate(facts: &TaskFacts, priors: &Priors) -> Estimate {
    let c = facts.criteria.max(1);
    let mode = match priors.median_by_criteria.get(&facts.criteria) {
        Some(m) => *m,
        None => match nearest(&priors.median_by_criteria, facts.criteria) {
            Some((k, m)) => m / f64::from(k.max(1)) * f64::from(c),
            None => DEFAULT_MIN_PER_CRITERION * f64::from(c),
        },
    };
    let high = if priors.samples < THIN_SAMPLES {
        2.5
    } else {
        2.0
    };
    Estimate {
        low: 0.6 * mode,
        mode,
        high: high * mode,
    }
}

/// The known criterion count closest to `c`, the lower one on a tie.
fn nearest(medians: &BTreeMap<u32, f64>, c: u32) -> Option<(u32, f64)> {
    medians
        .iter()
        .min_by_key(|(k, _)| (k.abs_diff(c), **k))
        .map(|(k, m)| (*k, *m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archmap::Lang;

    fn facts(criteria: u32) -> TaskFacts {
        TaskFacts {
            criteria,
            scope_files: 3,
            lang: Lang::Rust,
        }
    }

    #[test]
    fn calibrate_takes_medians_per_criterion_count() {
        let h = vec![
            (facts(2), 30.0),
            (facts(2), 10.0),
            (facts(2), 20.0),
            (facts(4), 40.0),
            (facts(4), 60.0),
            (facts(4), f64::NAN),
            (facts(5), -3.0),
        ];
        let p = calibrate(&h);
        assert_eq!(p.samples, 5);
        assert_eq!(p.median_by_criteria.get(&2), Some(&20.0));
        assert_eq!(p.median_by_criteria.get(&4), Some(&50.0));
        assert_eq!(p.median_by_criteria.get(&5), None);
    }

    #[test]
    fn calibrate_of_nothing_is_empty() {
        assert_eq!(calibrate(&[]), Priors::default());
    }

    #[test]
    fn estimate_uses_the_exact_median() {
        let p = calibrate(&[
            (facts(3), 30.0),
            (facts(3), 30.0),
            (facts(3), 30.0),
            (facts(3), 30.0),
            (facts(3), 30.0),
        ]);
        let e = estimate(&facts(3), &p);
        assert_eq!(
            e,
            Estimate {
                low: 18.0,
                mode: 30.0,
                high: 60.0
            }
        );
    }

    #[test]
    fn estimate_scales_the_nearest_count_and_widens_thin_priors() {
        let p = calibrate(&[(facts(2), 20.0), (facts(6), 90.0)]);
        // 4 is equidistant from 2 and 6: the lower wins, 10 min per criterion.
        let e = estimate(&facts(4), &p);
        assert_eq!(e.mode, 40.0);
        assert_eq!(e.high, 100.0);
        let e = estimate(&facts(9), &p);
        assert_eq!(e.mode, 135.0);
    }

    fn session(minutes: f64, startup_min: Option<f64>, tokens: u64) -> SessionSample {
        SessionSample {
            minutes,
            startup_min,
            tokens,
        }
    }

    #[test]
    fn merge_gate_is_the_median_of_landed_merges_from_three_samples() {
        let c = CostModel::default();
        let two = Priors::default().with_merge_gate(&[0.05, 0.03, f64::NAN, 0.0, -1.0]);
        assert_eq!(
            (two.merge_gate_min, two.merge_samples),
            (c.merge_gate_min, 0)
        );
        assert_eq!(two.cost_model(), c);
        let p = Priors::default().with_merge_gate(&[0.05, 0.03, 0.04, f64::INFINITY]);
        assert_eq!((p.merge_gate_min, p.merge_samples), (0.04, 3));
        assert_eq!(p.cost_model().merge_gate_min, 0.04);
        assert_eq!(p.cost_model().spinup_min, c.spinup_min);
    }

    #[test]
    fn spinup_keeps_the_constants_below_three_samples() {
        let c = CostModel::default();
        let p = Priors::default().with_spinup(&[
            session(30.0, Some(1.0), 300_000),
            session(20.0, Some(2.0), 200_000),
            // Unusable: no step, a startup past the end, a non-finite length.
            session(10.0, None, 100_000),
            session(10.0, Some(11.0), 100_000),
            session(f64::NAN, Some(1.0), 100_000),
        ]);
        assert_eq!(
            (p.spinup_min, p.spinup_tokens),
            (c.spinup_min, c.spinup_tokens)
        );
        assert_eq!(p.spinup_samples, 0);
        assert_eq!(p.cost_model(), c);
    }

    #[test]
    fn spinup_takes_medians_of_single_session_tasks() {
        let p = Priors::default().with_spinup(&[
            session(30.0, Some(1.5), 600_000), // 30k spin-up tokens
            session(10.0, Some(0.5), 400_000), // 20k
            session(60.0, Some(3.0), 0),       // no tokens recorded
            session(20.0, Some(1.0), 800_000), // 40k
        ]);
        assert_eq!(p.spinup_samples, 4);
        assert_eq!(p.spinup_min, 1.25);
        assert_eq!(p.spinup_tokens, 30_000);
        let c = p.cost_model();
        assert_eq!((c.spinup_min, c.spinup_tokens), (1.25, 30_000));
        assert_eq!(c.merge_gate_min, CostModel::default().merge_gate_min);

        // Three timed sessions but only two with tokens: the minutes calibrate, tokens do not.
        let p = Priors::default().with_spinup(&[
            session(30.0, Some(1.5), 600_000),
            session(10.0, Some(0.5), 0),
            session(20.0, Some(1.0), 800_000),
        ]);
        assert_eq!(p.spinup_min, 1.0);
        assert_eq!(p.spinup_tokens, CostModel::default().spinup_tokens);
    }

    #[test]
    fn blending_starts_at_enough_samples_and_leans_toward_history() {
        let mut p = Priors {
            samples: MIN_BLEND_SAMPLES - 1,
            ..Priors::default()
        };
        assert_eq!(p.blend_weight(), 0.0);
        p.samples = 5;
        let w5 = p.blend_weight();
        assert!((w5 - 1.0 / 3.0).abs() < 1e-12);
        p.samples = 90;
        assert!((p.blend_weight() - 0.9).abs() < 1e-12);

        let plan = Estimate {
            low: 6.0,
            mode: 10.0,
            high: 20.0,
        };
        let prior = Estimate {
            low: 36.0,
            mode: 60.0,
            high: 120.0,
        };
        assert_eq!(blend(&plan, &prior, 0.0), plan);
        assert_eq!(blend(&plan, &prior, 1.0), prior);
        assert_eq!(blend(&plan, &prior, f64::NAN), plan);
        let b = blend(&plan, &prior, 0.5);
        assert_eq!((b.low, b.mode, b.high), (21.0, 35.0, 70.0));
    }

    #[test]
    fn estimate_without_history_uses_the_default() {
        let e = estimate(&facts(0), &Priors::default());
        assert_eq!(e.mode, DEFAULT_MIN_PER_CRITERION);
        let e = estimate(&facts(3), &Priors::default());
        assert_eq!(e.mode, 3.0 * DEFAULT_MIN_PER_CRITERION);
        assert!(e.low <= e.mode && e.mode <= e.high);
    }
}
