//! The roadmap simulator (spec 2026-12-15 planner, section 3): critical path, list scheduling on
//! N workers with a serial merge queue, three-point Monte Carlo and the single-vs-board route.
//!
//! Input conventions shared by every entry point: a duplicate key keeps its first task; a
//! duration missing from `dur` falls back to `est.mode`; negative or non-finite durations and
//! cost terms count as 0; `workers == 0` and `runs == 0` count as 1.
//!
//! `route` also takes its decision thresholds ([`RouteThresholds`]) and, optionally, a context
//! failure curve ([`rot::RotCurve`], see [`RouteRot`]) as input; the defaults are today's
//! constants and no curve, which leave every number as it was.

pub mod estimate;
pub mod replay;
pub mod rng;
pub mod rot;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use rng::Rng;
use rot::RotCurve;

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
            // Until a repo's own runs calibrate them (`Priors::with_spinup`): measured on
            // isolated headless workers (tools/bench, Dec 2026) at 2-6 s to the first tool step
            // and ~7k first-turn tokens, with margin for larger repos.
            spinup_min: 0.5,
            spinup_tokens: 20_000,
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
    #[error("inconsistent in-flight state for {0}")]
    InvalidLiveTask(String),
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

/// Route picks `Single` when the highest observed pairwise scope coupling
/// (`RouteInput::max_coupling`) is at or above this.
pub const COUPLING_SINGLE: u32 = 60;

/// Route picks `Single` when the critical path carries more than this share of the work.
pub const CP_SHARE_SINGLE: f64 = 0.7;

/// The best board must beat one session's P50 by at least this share, after the token penalty.
pub const MIN_GAIN: f64 = 0.15;

/// The thresholds `route` decides by (the tuning registry's `route.*` parameters).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RouteThresholds {
    /// One session when the critical path carries more than this share of the work.
    pub cp_share_single: f64,
    /// The best board must beat one session's P50 by at least this share.
    pub min_gain: f64,
    /// One session when the highest scope coupling is at or above this.
    pub coupling_single: u32,
}

impl Default for RouteThresholds {
    fn default() -> Self {
        RouteThresholds {
            cp_share_single: CP_SHARE_SINGLE,
            min_gain: MIN_GAIN,
            coupling_single: COUPLING_SINGLE,
        }
    }
}

/// `x` when it is a positive finite number, else 0.
fn nonneg(x: f64) -> f64 {
    if x.is_finite() && x > 0.0 { x } else { 0.0 }
}

/// The cost model with every minute term made non-negative and finite.
#[derive(Clone, Copy)]
struct Cost {
    spinup: f64,
    gate: f64,
    rework_frac: f64,
}

impl Cost {
    fn new(c: &CostModel) -> Self {
        Cost {
            spinup: nonneg(c.spinup_min),
            gate: nonneg(c.merge_gate_min),
            rework_frac: nonneg(c.rework_frac),
        }
    }
}

/// The validated task graph: unique tasks in input order and a stable topological order.
struct Graph {
    keys: Vec<String>,
    deps: Vec<Vec<usize>>,
    children: Vec<Vec<usize>>,
    /// Topological order; among ready tasks the earliest in input order goes first.
    order: Vec<usize>,
    est: Vec<Estimate>,
    /// Expected failed attempts per task, each adding rework: the conflict probability, plus the
    /// context-rot probability when `route` was given a curve.
    rework_p: Vec<f64>,
    /// FNV-1a of each key, the identity of its random stream.
    key_hash: Vec<u64>,
}

impl Graph {
    fn new(tasks: &[SimTask]) -> Result<Graph, SimError> {
        let mut index: BTreeMap<&str, usize> = BTreeMap::new();
        let mut picked: Vec<&SimTask> = Vec::new();
        for t in tasks {
            if !index.contains_key(t.key.as_str()) {
                index.insert(t.key.as_str(), picked.len());
                picked.push(t);
            }
        }
        let n = picked.len();
        let mut deps = Vec::with_capacity(n);
        let mut children = vec![Vec::new(); n];
        for (i, t) in picked.iter().enumerate() {
            let mut d: Vec<usize> = Vec::new();
            for k in &t.deps {
                let j = *index
                    .get(k.as_str())
                    .ok_or_else(|| SimError::UnknownDep(k.clone()))?;
                if !d.contains(&j) {
                    d.push(j);
                    children[j].push(i);
                }
            }
            deps.push(d);
        }
        let mut indeg: Vec<usize> = deps.iter().map(Vec::len).collect();
        let mut ready: BTreeSet<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
        let mut order = Vec::with_capacity(n);
        while let Some(v) = ready.pop_first() {
            order.push(v);
            for &c in &children[v] {
                indeg[c] -= 1;
                if indeg[c] == 0 {
                    ready.insert(c);
                }
            }
        }
        if order.len() < n {
            // Every unordered task has an unordered dependency: walk them until one repeats.
            let mut seen = vec![false; n];
            let mut v = (0..n).find(|&i| indeg[i] > 0).unwrap_or(0);
            while !seen[v] {
                seen[v] = true;
                v = deps[v].iter().copied().find(|&d| indeg[d] > 0).unwrap_or(v);
            }
            return Err(SimError::Cycle(picked[v].key.clone()));
        }
        Ok(Graph {
            key_hash: picked.iter().map(|t| key_hash(&t.key)).collect(),
            keys: picked.iter().map(|t| t.key.clone()).collect(),
            deps,
            children,
            order,
            est: picked.iter().map(|t| t.est).collect(),
            rework_p: picked
                .iter()
                .map(|t| nonneg(t.conflict_p).min(1.0))
                .collect(),
        })
    }

    fn len(&self) -> usize {
        self.keys.len()
    }

    /// Durations from `dur`, falling back to the mode.
    fn durations(&self, dur: &BTreeMap<String, f64>) -> Vec<f64> {
        self.keys
            .iter()
            .zip(&self.est)
            .map(|(k, e)| nonneg(dur.get(k).copied().unwrap_or(e.mode)))
            .collect()
    }

    /// The heaviest dependency chain by node weight `w`: indices from first to last, and length.
    /// Ties keep the chain found first in topological order.
    fn longest(&self, w: &[f64]) -> (Vec<usize>, f64) {
        let n = self.len();
        let mut dist = vec![0.0; n];
        let mut pred: Vec<Option<usize>> = vec![None; n];
        let mut best: Option<usize> = None;
        for &v in &self.order {
            let mut base = 0.0;
            for &d in &self.deps[v] {
                if pred[v].is_none() || dist[d] > base {
                    base = dist[d];
                    pred[v] = Some(d);
                }
            }
            dist[v] = base + w[v];
            if best.is_none_or(|b| dist[v] > dist[b]) {
                best = Some(v);
            }
        }
        let Some(end) = best else {
            return (Vec::new(), 0.0);
        };
        let mut path = vec![end];
        let mut v = end;
        while let Some(p) = pred[v] {
            path.push(p);
            v = p;
        }
        path.reverse();
        (path, dist[end])
    }
}

/// One simulated board run.
struct Run {
    /// (task, worker, start, end, merged) in start order.
    slots: Vec<(usize, u32, f64, f64, f64)>,
    makespan: f64,
    busy: f64,
}

/// Worker time of a task: spin-up, the work and its expected rework (`rework_p` failed attempts
/// each redoing `rework_frac` of the work).
fn work(d: f64, rework_p: f64, cost: &Cost) -> f64 {
    cost.spinup + d + d * rework_p * cost.rework_frac
}

/// Event-driven list scheduling. A free worker takes the ready task with the highest upward
/// rank (ties: topological order). A finished task frees its worker and joins the merge queue,
/// FIFO by finish time (ties: rank); dependents become ready when the merge completes.
/// Each gate takes up to `batch` queued tasks (0 counts as 1).
fn simulate(g: &Graph, d: &[f64], workers: u32, cost: &Cost, batch: usize) -> Run {
    let w: Vec<f64> = (0..g.len())
        .map(|v| work(d[v], g.rework_p[v], cost))
        .collect();
    let batch = batch.max(1);
    schedule_from(g, &w, workers, cost.gate, batch, &InFlight::default())
}

#[derive(Default)]
struct InFlight {
    running: Vec<usize>,
    queued: Vec<usize>,
    gating: Vec<usize>,
    gate_remaining: f64,
}

fn schedule_from(
    g: &Graph,
    w: &[f64],
    workers: u32,
    gate: f64,
    batch: usize,
    initial: &InFlight,
) -> Run {
    let n = g.len();
    let mut rank = vec![0.0; n];
    for &v in g.order.iter().rev() {
        let tail = g.children[v].iter().map(|&c| rank[c]).fold(0.0, f64::max);
        rank[v] = w[v] + gate + tail;
    }
    let mut topo_pos = vec![0; n];
    for (p, &v) in g.order.iter().enumerate() {
        topo_pos[v] = p;
    }
    let mut by_prio: Vec<usize> = (0..n).collect();
    by_prio.sort_by(|&a, &b| {
        rank[b]
            .total_cmp(&rank[a])
            .then(topo_pos[a].cmp(&topo_pos[b]))
    });
    let mut prio = vec![0; n];
    for (p, &v) in by_prio.iter().enumerate() {
        prio[v] = p;
    }

    let mut waiting: Vec<usize> = g.deps.iter().map(Vec::len).collect();
    let started: BTreeSet<usize> = initial
        .running
        .iter()
        .chain(&initial.queued)
        .chain(&initial.gating)
        .copied()
        .collect();
    let mut ready: BTreeSet<usize> = (0..n)
        .filter(|&v| waiting[v] == 0 && !started.contains(&v))
        .map(|v| prio[v])
        .collect();
    let mut free: BTreeSet<u32> = (0..workers.max(1).min(n as u32)).collect();
    // (end, task, worker)
    let mut running: Vec<(f64, usize, u32)> = Vec::new();
    // (merged, task)
    let mut merging: Vec<(f64, usize)> = initial
        .gating
        .iter()
        .map(|&v| (initial.gate_remaining, v))
        .collect();
    let mut queue: VecDeque<usize> = initial.queued.iter().copied().collect();
    let mut slot_of = vec![usize::MAX; n];
    let mut slots: Vec<(usize, u32, f64, f64, f64)> = Vec::with_capacity(n);
    for (i, &v) in initial.running.iter().enumerate() {
        let worker = i as u32;
        free.remove(&worker);
        slot_of[v] = slots.len();
        slots.push((v, worker, 0.0, w[v], w[v]));
        running.push((w[v], v, worker));
    }
    let mut now = 0.0f64;
    let mut makespan = 0.0f64;
    loop {
        while running.len() < workers.max(1) as usize && !free.is_empty() && !ready.is_empty() {
            let (Some(p), Some(wk)) = (ready.pop_first(), free.pop_first()) else {
                break;
            };
            let v = by_prio[p];
            let end = now + w[v];
            slot_of[v] = slots.len();
            slots.push((v, wk, now, end, end));
            running.push((end, v, wk));
        }
        if merging.is_empty() && !queue.is_empty() {
            let count = if gate == 0.0 {
                queue.len()
            } else {
                batch.min(queue.len())
            };
            for v in queue.drain(..count) {
                let merged = now + gate;
                if slot_of[v] != usize::MAX {
                    slots[slot_of[v]].4 = merged;
                }
                merging.push((merged, v));
            }
        }
        let next = running
            .iter()
            .map(|r| r.0)
            .chain(merging.iter().map(|m| m.0))
            .reduce(f64::min);
        let Some(t) = next else {
            break;
        };
        now = t;
        let mut ending: Vec<(f64, usize, u32)> = running.extract_if(.., |r| r.0 <= t).collect();
        ending.sort_by_key(|r| prio[r.1]);
        for (_, v, wk) in ending {
            free.insert(wk);
            queue.push_back(v);
        }
        if gate == 0.0 && merging.iter().all(|(end, _)| *end <= now) {
            for v in queue.drain(..) {
                if slot_of[v] != usize::MAX {
                    slots[slot_of[v]].4 = now;
                }
                merging.push((now, v));
            }
        }
        for (merged, v) in merging.extract_if(.., |m| m.0 <= t) {
            makespan = makespan.max(merged);
            for &c in &g.children[v] {
                waiting[c] -= 1;
                if waiting[c] == 0 && !started.contains(&c) {
                    ready.insert(prio[c]);
                }
            }
        }
    }
    debug_assert_eq!(slots.len() + initial.queued.len() + initial.gating.len(), n);
    Run {
        slots,
        makespan,
        busy: w.iter().sum(),
    }
}

/// Tasks already in progress in a remaining-work forecast. Pending tasks use their
/// normal estimate and pay startup. Running tasks use the supplied remaining
/// minutes and occupy a slot even when the new cap is below the active count.
pub struct LiveWork<'a> {
    pub running: &'a BTreeMap<String, f64>,
    pub queued: &'a [String],
    pub gating: &'a [String],
    pub gate_remaining: f64,
    pub merge_batch: usize,
}

/// Wall time to land the remaining DAG. Queue entries are in enqueue order.
pub fn remaining_minutes(
    tasks: &[SimTask],
    live: &LiveWork<'_>,
    workers: u32,
    cost: &CostModel,
) -> Result<f64, SimError> {
    let g = Graph::new(tasks)?;
    let cost = Cost::new(cost);
    let mut w: Vec<f64> = g
        .est
        .iter()
        .enumerate()
        .map(|(v, e)| work(nonneg(e.mode), g.rework_p[v], &cost))
        .collect();
    let mut initial = InFlight {
        gate_remaining: nonneg(live.gate_remaining),
        ..InFlight::default()
    };
    let mut started = BTreeSet::new();
    for key in live
        .gating
        .iter()
        .chain(live.queued)
        .chain(live.running.keys())
    {
        let Some(v) = g.keys.iter().position(|k| k == key) else {
            return Err(SimError::InvalidLiveTask(key.clone()));
        };
        if !g.deps[v].is_empty() || !started.insert(key) {
            return Err(SimError::InvalidLiveTask(key.clone()));
        }
    }
    for key in live.gating {
        if let Some(v) = g.keys.iter().position(|k| k == key) {
            w[v] = 0.0;
            initial.gating.push(v);
        }
    }
    for key in live.queued {
        if let Some(v) = g.keys.iter().position(|k| k == key) {
            w[v] = 0.0;
            initial.queued.push(v);
        }
    }
    for (v, key) in g.keys.iter().enumerate() {
        if let Some(&minutes) = live.running.get(key) {
            w[v] = nonneg(minutes);
            initial.running.push(v);
        }
    }
    Ok(schedule_from(
        &g,
        &w,
        workers,
        cost.gate,
        live.merge_batch.max(1),
        &initial,
    )
    .makespan)
}

/// The longest dependency chain by `dur` and its length.
pub fn critical_path(
    tasks: &[SimTask],
    dur: &BTreeMap<String, f64>,
) -> Result<(Vec<String>, f64), SimError> {
    let g = Graph::new(tasks)?;
    let (path, len) = g.longest(&g.durations(dur));
    Ok((path.into_iter().map(|v| g.keys[v].clone()).collect(), len))
}

/// Upward-rank list scheduling on `workers` identical workers. Each task occupies a worker for
/// spinup + duration; its merge then holds the single merge queue for merge_gate_min; dependents
/// start after the dependency's merge. Expected rework: duration * conflict_p * rework_frac,
/// added to the worker's time. Slots are in start order; workers are numbered from 0.
pub fn list_schedule(
    tasks: &[SimTask],
    dur: &BTreeMap<String, f64>,
    workers: u32,
    cost: &CostModel,
) -> Result<Schedule, SimError> {
    let g = Graph::new(tasks)?;
    let run = simulate(&g, &g.durations(dur), workers, &Cost::new(cost), 1);
    Ok(Schedule {
        slots: run
            .slots
            .into_iter()
            .map(|(v, worker, start, end, merged)| Slot {
                key: g.keys[v].clone(),
                worker,
                start,
                end,
                merged,
            })
            .collect(),
        makespan: run.makespan,
    })
}

/// What sets the finish time of a forecast: the largest of its three lower bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Bottleneck {
    /// The heaviest dependency chain: another worker would not help.
    CriticalPath,
    /// Worker time: there is ready work and no free worker.
    Workers,
    /// The merge queue, one gate at a time: finished tasks wait to land.
    MergeGate,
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
    /// Absent for one session doing everything and for an empty plan.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bottleneck: Option<Bottleneck>,
}

/// One PERT-beta draw: alpha = 1 + 4 (mode - low) / (high - low), beta = 1 + 4 (high - mode) /
/// (high - low). A degenerate range gives `low`.
fn pert(rng: &mut Rng, e: &Estimate) -> f64 {
    let low = nonneg(e.low);
    let high = if e.high.is_finite() {
        e.high.max(low)
    } else {
        low
    };
    let mode = if e.mode.is_finite() {
        e.mode.clamp(low, high)
    } else {
        (low + high) / 2.0
    };
    let span = high - low;
    if span <= 0.0 {
        return low;
    }
    let a = 1.0 + 4.0 * (mode - low) / span;
    let b = 1.0 + 4.0 * (high - mode) / span;
    low + span * rng.beta(a, b)
}

/// FNV-1a over the key bytes: a fixed, platform-independent hash.
fn key_hash(key: &str) -> u64 {
    key.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The stream seed of one task in one run: the run seed, the key hash and the run index, each
/// folded in through a splitmix64 step so nearby inputs give unrelated streams.
fn stream_seed(seed: u64, key: u64, run: u32) -> u64 {
    let a = Rng::new(seed ^ key).next_u64();
    Rng::new(a ^ u64::from(run).wrapping_mul(0x9E37_79B9_7F4A_7C15)).next_u64()
}

/// The draws of one run, one per task in input order, each from its own stream keyed by the
/// task, so adding or removing a task leaves the others' draws unchanged. Every forecast of one
/// seed sees the same draws (common random numbers), so forecasts for different worker counts
/// compare run by run.
fn draw(g: &Graph, seed: u64, run: u32) -> Vec<f64> {
    g.est
        .iter()
        .zip(&g.key_hash)
        .map(|(e, &h)| pert(&mut Rng::new(stream_seed(seed, h, run)), e))
        .collect()
}

/// Nearest-rank quantile of sorted samples.
fn quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((q * sorted.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[i]
}

fn tokens_for(minutes: f64, cost: &CostModel) -> f64 {
    minutes * cost.tokens_per_min as f64
}

/// Board semantics for every worker count, 1 included: each task spins up its own session and
/// merges through the queue, up to `batch` tasks per gate.
fn board_forecast(
    g: &Graph,
    workers: u32,
    model: &CostModel,
    runs: u32,
    seed: u64,
    batch: usize,
) -> Forecast {
    let workers = workers.max(1);
    let gates = g.len().div_ceil(batch.max(1));
    let runs = runs.max(1);
    let cost = Cost::new(model);
    let mut spans = Vec::with_capacity(runs as usize);
    let mut busy = 0.0;
    let mut capacity = 0.0;
    let mut tokens = 0.0;
    let mut on_path = vec![0u32; g.len()];
    // Summed over the runs, in `Bottleneck` order.
    let mut bounds = [0.0; 3];
    for run in 0..runs {
        let d = draw(g, seed, run);
        let run = simulate(g, &d, workers, &cost, batch);
        spans.push(run.makespan);
        busy += run.busy;
        capacity += f64::from(workers) * run.makespan;
        let mut weight = Vec::with_capacity(g.len());
        for (v, &dv) in d.iter().enumerate() {
            let rework = dv * g.rework_p[v] * cost.rework_frac;
            tokens += model.spinup_tokens as f64 + tokens_for(dv + rework, model);
            weight.push(work(dv, g.rework_p[v], &cost) + cost.gate);
        }
        let (path, chain) = g.longest(&weight);
        for v in path {
            on_path[v] += 1;
        }
        // The last task to finish still lands after the work; the first to land is worked first.
        let first = weight.iter().copied().reduce(f64::min).unwrap_or(0.0) - cost.gate;
        bounds[0] += chain;
        bounds[1] += run.busy / f64::from(workers) + cost.gate;
        bounds[2] += first + cost.gate * gates as f64;
    }
    spans.sort_by(f64::total_cmp);
    Forecast {
        workers,
        p50: quantile(&spans, 0.5),
        p80: quantile(&spans, 0.8),
        tokens: (tokens / f64::from(runs)).round() as u64,
        utilization: if capacity > 0.0 { busy / capacity } else { 0.0 },
        criticality: g
            .keys
            .iter()
            .zip(&on_path)
            .map(|(k, &c)| (k.clone(), f64::from(c) / f64::from(runs)))
            .collect(),
        bottleneck: (g.len() > 0).then(|| {
            let [chain, work, gate] = bounds;
            if chain >= work && chain >= gate {
                Bottleneck::CriticalPath
            } else if work >= gate {
                Bottleneck::Workers
            } else {
                Bottleneck::MergeGate
            }
        }),
    }
}

/// One session doing everything: one spin-up, the durations summed with no conflict rework, one
/// final merge. Every task is on its one chain. `rot_p` is the chance the whole session fails an
/// attempt on its context (0 without a curve), each failure redoing `rework_frac` of the work.
fn single_forecast(g: &Graph, model: &CostModel, runs: u32, seed: u64, rot_p: f64) -> Forecast {
    let runs = runs.max(1);
    let cost = Cost::new(model);
    let mut spans = Vec::with_capacity(runs as usize);
    let mut busy = 0.0;
    let mut capacity = 0.0;
    let mut tokens = 0.0;
    for run in 0..runs {
        let total: f64 = draw(g, seed, run).iter().sum();
        if g.len() == 0 {
            spans.push(0.0);
            continue;
        }
        let rework = if rot_p > 0.0 {
            total * rot_p * cost.rework_frac
        } else {
            0.0
        };
        let span = cost.spinup + total + rework + cost.gate;
        spans.push(span);
        busy += cost.spinup + total + rework;
        capacity += span;
        tokens += model.spinup_tokens as f64 + tokens_for(total + rework, model);
    }
    spans.sort_by(f64::total_cmp);
    Forecast {
        workers: 1,
        p50: quantile(&spans, 0.5),
        p80: quantile(&spans, 0.8),
        tokens: (tokens / f64::from(runs)).round() as u64,
        utilization: if capacity > 0.0 { busy / capacity } else { 0.0 },
        criticality: g.keys.iter().map(|k| (k.clone(), 1.0)).collect(),
        bottleneck: None,
    }
}

/// PERT-beta samples (alpha/beta from low/mode/high), `runs` iterations, seeded. Board
/// semantics for every worker count. `criticality` is the share of runs a task lies on the
/// longest chain weighted by spin-up + duration + rework + merge gate.
pub fn monte_carlo(
    tasks: &[SimTask],
    workers: u32,
    cost: &CostModel,
    runs: u32,
    seed: u64,
) -> Result<Forecast, SimError> {
    let g = Graph::new(tasks)?;
    Ok(board_forecast(&g, workers, cost, runs, seed, 1))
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
    /// What the failure curve did; absent without a curve.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_rot: Option<RotReport>,
}

/// A context failure curve and the estimated context of the plan's tasks (peak context tokens by
/// key). A task without an estimate does not rot.
#[derive(Clone, Copy, Debug)]
pub struct RouteRot<'a> {
    pub curve: RotCurve,
    pub ctx_tokens: &'a BTreeMap<String, u64>,
}

/// What a [`RouteRot`] did to a route.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RotReport {
    pub curve: RotCurve,
    /// The failure probability of each task past the knee, by key.
    pub tasks: BTreeMap<String, f64>,
    /// The context one session doing every task would reach: one spin-up plus each task's
    /// growth over it (an upper bound; 0 when no task had an estimate).
    pub single_ctx_tokens: u64,
    pub single_p_fail: f64,
}

/// `max_coupling` is the highest observed pairwise scope coupling between the plan's tasks
/// (`crate::coupling::scope_coupling`), compared with `thresholds.coupling_single`.
pub struct RouteInput<'a> {
    pub tasks: &'a [SimTask],
    pub deferred: &'a [String],
    pub max_workers: u32,
    pub max_coupling: u32,
    pub cost: CostModel,
    pub runs: u32,
    pub seed: u64,
    /// The decision thresholds; `RouteThresholds::default()` is today's.
    pub thresholds: RouteThresholds,
    /// The context failure curve; `None` leaves every forecast as it was.
    pub rot: Option<RouteRot<'a>>,
    /// The most queued tasks one merge gate lands together; 0 and 1 both mean a serial queue.
    pub merge_batch: usize,
}

/// Adds each task's context-rot probability to its rework and returns what the curve did.
fn apply_rot(g: &mut Graph, rot: &RouteRot<'_>, spinup_tokens: u64) -> RotReport {
    let mut tasks = BTreeMap::new();
    let (mut known, mut growth) = (false, 0u64);
    for (v, key) in g.keys.iter().enumerate() {
        let Some(&ctx) = rot.ctx_tokens.get(key) else {
            continue;
        };
        known = true;
        growth = growth.saturating_add(ctx.saturating_sub(spinup_tokens));
        let p = rot.curve.p_fail(ctx);
        if p > 0.0 {
            g.rework_p[v] += p;
            tasks.insert(key.clone(), p);
        }
    }
    let single_ctx_tokens = if known {
        spinup_tokens.saturating_add(growth)
    } else {
        0
    };
    RotReport {
        curve: rot.curve,
        tasks,
        single_ctx_tokens,
        single_p_fail: if known {
            rot.curve.p_fail(single_ctx_tokens)
        } else {
            0.0
        },
    }
}

/// Evaluates N = 1..=max_workers and picks Single, Board or Skeleton (spec 3); each decision
/// appends a sentence to `reasons`. Work and critical path are measured on the modes; P50s come
/// from the Monte Carlo. `speedup` is single P50 / best board P50. Reasons carry numbers only,
/// never task keys.
pub fn route(input: &RouteInput<'_>) -> Result<RouteReport, SimError> {
    let mut g = Graph::new(input.tasks)?;
    let cost = &input.cost;
    let th = &input.thresholds;
    let context_rot = input
        .rot
        .as_ref()
        .map(|r| apply_rot(&mut g, r, cost.spinup_tokens));
    let single_p = context_rot.as_ref().map_or(0.0, |r| r.single_p_fail);
    let single = single_forecast(&g, cost, input.runs, input.seed, single_p);
    let boards: Vec<Forecast> = (1..=input.max_workers.max(1))
        .map(|n| board_forecast(&g, n, cost, input.runs, input.seed, input.merge_batch))
        .collect();
    let modes: Vec<f64> = g.est.iter().map(|e| nonneg(e.mode)).collect();
    let (path, cp_len) = g.longest(&modes);
    let critical_path: Vec<String> = path.iter().map(|&v| g.keys[v].clone()).collect();

    let lambda = nonneg(cost.lambda_min_per_mtok);
    let score = |f: &Forecast| f.p50 + lambda * f.tokens as f64 / 1e6;
    let mut best = &boards[0];
    for f in &boards[1..] {
        if score(f) < score(best) {
            best = f;
        }
    }
    let speedup = if best.p50 > 0.0 {
        single.p50 / best.p50
    } else {
        1.0
    };

    let mut reasons = Vec::new();
    let mut single_wins = false;
    let n = g.len();
    if n == 0 {
        reasons.push("The plan has no tasks.".to_string());
        single_wins = true;
    } else {
        let total: f64 = modes.iter().sum();
        let share = if total > 0.0 { cp_len / total } else { 1.0 };
        if share > th.cp_share_single {
            single_wins = true;
            reasons.push(format!(
                "The critical path carries {:.0}% of the work, above {:.0}%: workers would mostly wait on one chain.",
                share * 100.0,
                th.cp_share_single * 100.0
            ));
        } else {
            reasons.push(format!(
                "The critical path carries {:.0}% of the work, at most {:.0}%: there is work to overlap.",
                share * 100.0,
                th.cp_share_single * 100.0
            ));
        }
        let spinup = nonneg(cost.spinup_min);
        let floor = 3.0 * spinup * n as f64;
        if total < floor {
            single_wins = true;
            reasons.push(format!(
                "Total work is {total:.0} min, under 3 x {spinup:.1} min spin-up x {n} tasks = {floor:.0} min: spin-up would dominate."
            ));
        } else {
            reasons.push(format!(
                "Total work is {total:.0} min, at least 3 x {spinup:.1} min spin-up x {n} tasks = {floor:.0} min."
            ));
        }
        let coupling = th.coupling_single;
        if input.max_coupling >= coupling {
            single_wins = true;
            reasons.push(format!(
                "The highest scope coupling between tasks is {}, at or above {coupling}: concurrent tasks would collide.",
                input.max_coupling
            ));
        } else {
            reasons.push(format!(
                "The highest scope coupling between tasks is {}, below {coupling}.",
                input.max_coupling
            ));
        }
        if let Some(r) = context_rot
            .as_ref()
            .filter(|r| !r.tasks.is_empty() || r.single_p_fail > 0.0)
        {
            reasons.push(format!(
                "Past {} context tokens the chance an attempt fails rises {:.1} points per 10k tokens, up to {:.0}%: {} of {n} tasks are past that, and one session doing every task would reach about {} tokens ({:.0}% chance of a failed attempt).",
                r.curve.knee_tokens,
                r.curve.per_10k * 100.0,
                r.curve.cap * 100.0,
                r.tasks.len(),
                r.single_ctx_tokens,
                r.single_p_fail * 100.0
            ));
        }
        let extra_mtok = best.tokens.saturating_sub(single.tokens) as f64 / 1e6;
        let adjusted = best.p50 + lambda * extra_mtok;
        let gain = if single.p50 > 0.0 {
            1.0 - adjusted / single.p50
        } else {
            0.0
        };
        let verdict = if gain >= th.min_gain {
            "enough"
        } else {
            single_wins = true;
            "not enough"
        };
        reasons.push(format!(
            "The best board ({} workers) has P50 {:.0} min plus {:.1} min for {:.2}M extra tokens, against {:.0} min for one session: {:.0}% less time, {verdict} (needs {:.0}%).",
            best.workers,
            best.p50,
            lambda * extra_mtok,
            extra_mtok,
            single.p50,
            gain * 100.0,
            th.min_gain * 100.0
        ));
    }

    let mut deferred: Vec<String> = input
        .deferred
        .iter()
        .filter(|k| g.keys.contains(k))
        .cloned()
        .collect();
    deferred.sort();
    deferred.dedup();
    let route = if single_wins {
        reasons.push("Route: one session.".to_string());
        Route::Single
    } else if !deferred.is_empty() {
        reasons.push(format!(
            "Route: a skeleton board with {} workers; {} deferred task(s) expand into sub-plans when they start.",
            best.workers,
            deferred.len()
        ));
        Route::Skeleton {
            workers: best.workers,
            deferred,
        }
    } else {
        reasons.push(format!(
            "Route: a board with {} workers, the count minimizing P50 + {lambda:.0} min per million tokens.",
            best.workers
        ));
        Route::Board {
            workers: best.workers,
        }
    };
    Ok(RouteReport {
        route,
        single,
        boards,
        critical_path,
        speedup,
        reasons,
        context_rot,
    })
}

#[cfg(test)]
mod tests;
