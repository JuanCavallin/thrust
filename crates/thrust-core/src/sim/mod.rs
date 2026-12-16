//! The roadmap simulator (spec 2026-12-15 planner, section 3): critical path, list scheduling on
//! N workers with a serial merge queue, three-point Monte Carlo and the single-vs-board route.
//!
//! Contract stubs: the bodies are filled by task `sim-core`.

pub mod estimate;
pub mod rng;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A three-point estimate in minutes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Estimate {
    pub low: f64,
    pub mode: f64,
    pub high: f64,
}

/// One task as the simulator sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct SimTask {
    pub key: String,
    pub deps: Vec<String>,
    pub est: Estimate,
    pub conflict_p: f64,
}

/// What a board costs beyond the work itself.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CostModel {
    pub spinup_min: f64,
    pub spinup_tokens: u64,
    pub tokens_per_min: u64,
    pub merge_gate_min: f64,
    pub rework_frac: f64,
    pub lambda_min_per_mtok: f64,
}

impl Default for CostModel {
    fn default() -> Self {
        CostModel {
            spinup_min: 4.0,
            spinup_tokens: 80_000,
            tokens_per_min: 6_000,
            merge_gate_min: 3.0,
            rework_frac: 0.5,
            lambda_min_per_mtok: 10.0,
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum SimError {
    #[error("cycle through {0}")]
    Cycle(String),
    #[error("unknown dependency {0}")]
    UnknownDep(String),
}

/// One task's place in a schedule.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Slot {
    pub key: String,
    pub worker: u32,
    pub start: f64,
    pub end: f64,
    pub merged: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Schedule {
    pub slots: Vec<Slot>,
    pub makespan: f64,
}

/// The longest dependency chain by `dur` and its length. Stub: filled by `sim-core`.
pub fn critical_path(
    tasks: &[SimTask],
    dur: &BTreeMap<String, f64>,
) -> Result<(Vec<String>, f64), SimError> {
    let _ = (tasks, dur);
    Ok((Vec::new(), 0.0))
}

/// Upward-rank list scheduling on `workers` identical workers. Each task occupies a worker for
/// spinup + duration; its merge then holds the single merge queue for merge_gate_min; dependents
/// start after the dependency's merge. Expected rework: duration * conflict_p * rework_frac.
/// Stub: filled by `sim-core`.
pub fn list_schedule(
    tasks: &[SimTask],
    dur: &BTreeMap<String, f64>,
    workers: u32,
    cost: &CostModel,
) -> Result<Schedule, SimError> {
    let _ = (tasks, dur, workers, cost);
    Ok(Schedule {
        slots: Vec::new(),
        makespan: 0.0,
    })
}

/// A simulated outcome for one worker count.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Forecast {
    pub workers: u32,
    pub p50: f64,
    pub p80: f64,
    pub tokens: u64,
    pub utilization: f64,
    pub criticality: BTreeMap<String, f64>,
}

/// PERT-beta samples (alpha/beta from low/mode/high), `runs` iterations, seeded.
/// Stub: filled by `sim-core`.
pub fn monte_carlo(
    tasks: &[SimTask],
    workers: u32,
    cost: &CostModel,
    runs: u32,
    seed: u64,
) -> Result<Forecast, SimError> {
    let _ = (tasks, cost, runs, seed);
    Ok(Forecast {
        workers,
        p50: 0.0,
        p80: 0.0,
        tokens: 0,
        utilization: 0.0,
        criticality: BTreeMap::new(),
    })
}

/// How to run a plan.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Route {
    Single,
    Board { workers: u32 },
    Skeleton { workers: u32, deferred: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RouteReport {
    pub route: Route,
    pub single: Forecast,
    pub boards: Vec<Forecast>,
    pub critical_path: Vec<String>,
    pub speedup: f64,
    pub reasons: Vec<String>,
}

pub struct RouteInput<'a> {
    pub tasks: &'a [SimTask],
    pub deferred: &'a [String],
    pub max_workers: u32,
    pub max_coupling: u32,
    pub cost: CostModel,
    pub runs: u32,
    pub seed: u64,
}

/// Evaluates N = 1..=max_workers and picks Single, Board or Skeleton (spec 3); each decision
/// appends a sentence to `reasons`. Stub: filled by `sim-core`.
pub fn route(input: &RouteInput<'_>) -> Result<RouteReport, SimError> {
    let single = monte_carlo(input.tasks, 1, &input.cost, input.runs, input.seed)?;
    Ok(RouteReport {
        route: Route::Single,
        single,
        boards: Vec::new(),
        critical_path: Vec::new(),
        speedup: 1.0,
        reasons: Vec::new(),
    })
}
