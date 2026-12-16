//! Estimates for tasks without one, from priors calibrated on the repo's history.
//!
//! Contract stubs: the bodies are filled by task `sim-core`.

use std::collections::BTreeMap;

use serde::Serialize;

use super::Estimate;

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

/// Priors from (facts, minutes) of finished tasks. Stub: filled by `sim-core`.
pub fn calibrate(history: &[(TaskFacts, f64)]) -> Priors {
    let _ = history;
    Priors::default()
}

/// A three-point estimate for a task from the priors. Stub: filled by `sim-core`.
pub fn estimate(facts: &TaskFacts, priors: &Priors) -> Estimate {
    let _ = (facts, priors);
    Estimate {
        low: 0.0,
        mode: 0.0,
        high: 0.0,
    }
}
