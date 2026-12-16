//! The optimizer walk (spec 2026-12-15 planner, section 3): suggestions only, each with its P50
//! gain from a fixed-seed re-simulation; the agent applies the ones it agrees with.
//!
//! Contract stubs: the bodies are filled by task `optimize-core`.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::sim::{CostModel, Estimate};

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Suggestion {
    Merge {
        a: String,
        b: String,
        gain_min: f64,
    },
    Split {
        key: String,
        by: SplitBy,
        gain_min: f64,
    },
    ToWave0 {
        key: String,
        reason: String,
    },
    Serialize {
        a: String,
        b: String,
        coupling: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitBy {
    Criterion,
    Contract,
    Layer,
}

/// Merge, Split, ToWave0 and Serialize suggestions per spec 3. Stub: filled by `optimize-core`.
pub fn improve(
    tasks: &[crate::plan::PlannedTask],
    est: &BTreeMap<String, Estimate>,
    churn: &crate::coupling::ChurnStats,
    contracts: &[String],
    workers: u32,
    cost: &CostModel,
) -> Vec<Suggestion> {
    let _ = (tasks, est, churn, contracts, workers, cost);
    Vec::new()
}
