//! Estimates for tasks without one, from priors calibrated on the repo's history.

use std::collections::BTreeMap;

use serde::Serialize;

use super::Estimate;

/// Minutes per acceptance criterion when the repo has no history.
pub const DEFAULT_MIN_PER_CRITERION: f64 = 20.0;

/// Below this many samples the priors are thin and the high end widens.
const THIN_SAMPLES: u32 = 5;

/// What is known about a task before it runs.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct TaskFacts {
    pub criteria: u32,
    pub scope_files: u32,
    pub lang: crate::archmap::Lang,
}

/// Median minutes by criterion count, from `samples` finished tasks.
#[derive(Clone, Debug, PartialEq, Default, Serialize)]
pub struct Priors {
    pub median_by_criteria: BTreeMap<u32, f64>,
    pub samples: u32,
}

/// Priors from (facts, minutes) of finished tasks. Durations that are not finite and positive
/// are skipped.
pub fn calibrate(history: &[(TaskFacts, f64)]) -> Priors {
    let mut by: BTreeMap<u32, Vec<f64>> = BTreeMap::new();
    let mut samples = 0u32;
    for (facts, minutes) in history {
        if minutes.is_finite() && *minutes > 0.0 {
            by.entry(facts.criteria).or_default().push(*minutes);
            samples += 1;
        }
    }
    let median_by_criteria = by
        .into_iter()
        .map(|(k, mut v)| {
            v.sort_by(f64::total_cmp);
            let m = v.len() / 2;
            let med = if v.len() % 2 == 1 {
                v[m]
            } else {
                (v[m - 1] + v[m]) / 2.0
            };
            (k, med)
        })
        .collect();
    Priors {
        median_by_criteria,
        samples,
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

    #[test]
    fn estimate_without_history_uses_the_default() {
        let e = estimate(&facts(0), &Priors::default());
        assert_eq!(e.mode, DEFAULT_MIN_PER_CRITERION);
        let e = estimate(&facts(3), &Priors::default());
        assert_eq!(e.mode, 3.0 * DEFAULT_MIN_PER_CRITERION);
        assert!(e.low <= e.mode && e.mode <= e.high);
    }
}
