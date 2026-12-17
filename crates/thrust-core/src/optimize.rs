//! The optimizer walk (spec 2026-12-15 planner, section 3): suggestions only, each with its P50
//! gain from a fixed-seed re-simulation; the agent applies the ones it agrees with.
//!
//! The re-simulation uses common random numbers keyed by task: each task's `RUNS` PERT draws
//! come from a stream seeded by `SEED` and its key, so a candidate change moves only the tasks it
//! touches. A merged task takes the sum of both draws, a split half takes half the draw. Gains
//! then reflect the change of shape alone, not resampling noise.
//!
//! Input conventions: a duplicate key keeps its first task; dependencies on unknown keys are
//! ignored (plan check reports them); a plan whose dependencies form a cycle gets only the
//! correctness suggestions (`ToWave0`, `Serialize`).

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::coupling::{ChurnStats, scope_coupling};
use crate::plan::{PlannedTask, WaveNode, check_scope, plan_waves};
use crate::planlint::COUPLING_WARN;
use crate::scope::{RepoPath, Scope, to_repo_path};
use crate::sim::estimate::{Priors, TaskFacts};
use crate::sim::rng::Rng;
use crate::sim::{CostModel, Estimate, SimError, SimTask, critical_path, list_schedule};

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Suggestion {
    /// Merge `b` into `a`; `b` depends on `a` directly.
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
    /// Make `b` depend on `a`; `a` comes first in plan order.
    Serialize {
        a: String,
        b: String,
        coupling: u32,
    },
    /// Run independent short tasks `a` and `b` as one task (one session, one merge); `a`
    /// comes first in plan order. `gain_min` is never negative.
    FusePar {
        a: String,
        b: String,
        gain_min: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitBy {
    Criterion,
    Contract,
    Layer,
}

/// The fixed seed of every re-simulation.
pub const SEED: u64 = 0x7468_7275_7374_0003;
/// Monte Carlo runs per re-simulation.
pub const RUNS: u32 = 200;
/// A task under this share of the median task is a merge candidate.
const MERGE_SMALL: f64 = 0.5;
/// A critical-path task over this multiple of the median task is a split candidate...
const SPLIT_LARGE: f64 = 2.0;
/// ...when it has at least this many criteria.
const SPLIT_MIN_CRITERIA: usize = 4;
/// Independent tasks both under this many minutes are fuse candidates.
pub const FUSE_SMALL_MINUTES: f64 = 15.0;

/// Merge, Split, ToWave0, Serialize and FusePar suggestions per spec 3, sorted by kind (in
/// declaration order) then keys. Merge and Split carry the P50 gain in minutes (rounded to
/// 0.1) and appear only when it is positive; FusePar appears when the gain is not negative (one
/// session fewer at no makespan cost); ToWave0 and Serialize are correctness suggestions and
/// always appear.
pub fn improve(
    tasks: &[PlannedTask],
    est: &BTreeMap<String, Estimate>,
    churn: &ChurnStats,
    contracts: &[String],
    workers: u32,
    cost: &CostModel,
) -> Vec<Suggestion> {
    let tasks = dedupe(tasks);
    let mut out = Vec::new();
    let nodes: Vec<Node> = tasks.iter().map(|t| Node::new(t, est, &tasks)).collect();
    if let Ok(base) = p50(&nodes, workers, cost) {
        merges(&tasks, &nodes, base, workers, cost, &mut out);
        splits(&tasks, &nodes, contracts, base, workers, cost, &mut out);
        fuse_par(&tasks, &nodes, base, workers, cost, &mut out);
    }
    to_wave0(&tasks, contracts, &mut out);
    serialize(&tasks, churn, &mut out);
    out.sort_by(|x, y| sort_key(x).cmp(&sort_key(y)));
    out
}

fn sort_key(s: &Suggestion) -> (u8, &str, &str) {
    match s {
        Suggestion::Merge { a, b, .. } => (0, a, b),
        Suggestion::Split { key, .. } => (1, key, ""),
        Suggestion::ToWave0 { key, .. } => (2, key, ""),
        Suggestion::Serialize { a, b, .. } => (3, a, b),
        Suggestion::FusePar { a, b, .. } => (4, a, b),
    }
}

/// Every pair of independent tasks (neither reaches the other), both under
/// `FUSE_SMALL_MINUTES` and not deferred, whose fusion into one task (the union of their
/// dependencies, the sum of their draws) does not lengthen the list-scheduled P50.
fn fuse_par(
    tasks: &[&PlannedTask],
    nodes: &[Node],
    base: f64,
    workers: u32,
    cost: &CostModel,
    out: &mut Vec<Suggestion>,
) {
    let anc = ancestors(tasks);
    let short = |i: usize| {
        let m = nodes[i].est.mode;
        m.is_finite() && m < FUSE_SMALL_MINUTES && !tasks[i].deferred()
    };
    for i in 0..nodes.len() {
        if !short(i) {
            continue;
        }
        for j in i + 1..nodes.len() {
            if !short(j) || anc[i].contains(&j) || anc[j].contains(&i) {
                continue;
            }
            if let Some(g) = gain(base, &merged(nodes, i, j), workers, cost)
                && g >= 0.0
            {
                out.push(Suggestion::FusePar {
                    a: nodes[i].key.clone(),
                    b: nodes[j].key.clone(),
                    gain_min: g.max(0.0),
                });
            }
        }
    }
}

/// The first task of each key, in plan order.
fn dedupe(tasks: &[PlannedTask]) -> Vec<&PlannedTask> {
    let mut seen = BTreeSet::new();
    tasks
        .iter()
        .filter(|t| seen.insert(t.key.as_str()))
        .collect()
}

/// A task as the re-simulation sees it.
#[derive(Clone)]
struct Node {
    key: String,
    deps: Vec<String>,
    est: Estimate,
    /// One duration per run.
    draws: Vec<f64>,
}

impl Node {
    fn new(t: &PlannedTask, est: &BTreeMap<String, Estimate>, all: &[&PlannedTask]) -> Node {
        let e = estimate_of(t, est);
        let mut rng = Rng::new(SEED ^ fnv1a(&t.key));
        let mut deps: Vec<String> = Vec::new();
        for d in &t.depends_on_keys {
            if all.iter().any(|o| &o.key == d) && !deps.contains(d) {
                deps.push(d.clone());
            }
        }
        Node {
            key: t.key.clone(),
            deps,
            est: e,
            draws: (0..RUNS).map(|_| pert(&mut rng, &e)).collect(),
        }
    }
}

/// The `est` map's estimate, else the task's own, else one from its criterion count with no
/// history (`sim::estimate`).
fn estimate_of(t: &PlannedTask, est: &BTreeMap<String, Estimate>) -> Estimate {
    est.get(&t.key)
        .copied()
        .or_else(|| t.estimate())
        .unwrap_or_else(|| {
            let facts = TaskFacts {
                criteria: u32::try_from(criteria(t)).unwrap_or(u32::MAX),
                scope_files: u32::try_from(t.write_scope.len()).unwrap_or(u32::MAX),
                lang: crate::archmap::Lang::Other,
            };
            crate::sim::estimate::estimate(&facts, &Priors::default())
        })
}

fn criteria(t: &PlannedTask) -> usize {
    t.criteria.as_ref().map_or(0, Vec::len)
}

/// 64-bit FNV-1a, to give each key its own random stream.
fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// `x` when it is a positive finite number, else 0.
fn nonneg(x: f64) -> f64 {
    if x.is_finite() && x > 0.0 { x } else { 0.0 }
}

/// One PERT-beta draw, as `sim` draws it: alpha = 1 + 4 (mode - low) / (high - low), beta =
/// 1 + 4 (high - mode) / (high - low); a degenerate range gives `low`.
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

/// The board P50 makespan over `RUNS` runs of the nodes' draws (nearest-rank median).
fn p50(nodes: &[Node], workers: u32, cost: &CostModel) -> Result<f64, SimError> {
    let sim: Vec<SimTask> = nodes
        .iter()
        .map(|n| SimTask {
            key: n.key.clone(),
            deps: n.deps.clone(),
            est: n.est,
            conflict_p: 0.0,
        })
        .collect();
    let mut spans = Vec::with_capacity(RUNS as usize);
    for r in 0..RUNS as usize {
        let dur: BTreeMap<String, f64> =
            nodes.iter().map(|n| (n.key.clone(), n.draws[r])).collect();
        spans.push(list_schedule(&sim, &dur, workers, cost)?.makespan);
    }
    spans.sort_by(f64::total_cmp);
    Ok(spans[(spans.len() - 1) / 2])
}

/// Baseline minus candidate P50, rounded to 0.1 min; `None` when the candidate does not
/// simulate (a merge that closes a cycle).
fn gain(base: f64, nodes: &[Node], workers: u32, cost: &CostModel) -> Option<f64> {
    let p = p50(nodes, workers, cost).ok()?;
    Some(((base - p) * 10.0).round() / 10.0)
}

/// The median estimate mode (mean of the middle two for an even count).
fn median_mode(nodes: &[Node]) -> f64 {
    let mut m: Vec<f64> = nodes.iter().map(|n| nonneg(n.est.mode)).collect();
    m.sort_by(f64::total_cmp);
    match m.len() {
        0 => 0.0,
        n if n % 2 == 1 => m[n / 2],
        n => (m[n / 2 - 1] + m[n / 2]) / 2.0,
    }
}

/// Every direct edge `a -> b` where either end is under half the median task, neither is
/// deferred, and merging does not lengthen P50 (strictly shortens it, after rounding).
fn merges(
    tasks: &[&PlannedTask],
    nodes: &[Node],
    base: f64,
    workers: u32,
    cost: &CostModel,
    out: &mut Vec<Suggestion>,
) {
    let small = MERGE_SMALL * median_mode(nodes);
    let is_small = |i: usize| nonneg(nodes[i].est.mode) < small;
    for (ib, b) in nodes.iter().enumerate() {
        for dep in &b.deps {
            let Some(ia) = nodes.iter().position(|n| &n.key == dep) else {
                continue;
            };
            if !(is_small(ia) || is_small(ib)) || tasks[ia].deferred() || tasks[ib].deferred() {
                continue;
            }
            if let Some(g) = gain(base, &merged(nodes, ia, ib), workers, cost)
                && g > 0.0
            {
                out.push(Suggestion::Merge {
                    a: nodes[ia].key.clone(),
                    b: b.key.clone(),
                    gain_min: g,
                });
            }
        }
    }
}

/// `b` folded into `a`: the union of their dependencies, the sum of their estimates and draws,
/// and every dependent of `b` depending on `a` instead.
fn merged(nodes: &[Node], ia: usize, ib: usize) -> Vec<Node> {
    let (a, b) = (&nodes[ia].key, &nodes[ib].key);
    let mut out = Vec::with_capacity(nodes.len() - 1);
    for (i, n) in nodes.iter().enumerate() {
        if i == ib {
            continue;
        }
        let mut m = n.clone();
        if i == ia {
            let extra = nodes[ib].deps.iter().filter(|d| *d != a);
            m.deps = dedup(n.deps.iter().chain(extra).cloned());
            m.est = Estimate {
                low: n.est.low + nodes[ib].est.low,
                mode: n.est.mode + nodes[ib].est.mode,
                high: n.est.high + nodes[ib].est.high,
            };
            m.draws = n
                .draws
                .iter()
                .zip(&nodes[ib].draws)
                .map(|(x, y)| x + y)
                .collect();
        } else {
            m.deps = dedup(n.deps.iter().map(|d| if d == b { a } else { d }).cloned());
        }
        out.push(m);
    }
    out
}

fn dedup(it: impl Iterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for s in it {
        if !v.contains(&s) {
            v.push(s);
        }
    }
    v
}

/// Every critical-path task (by modes) over twice the median with at least 4 criteria, not
/// deferred, whose split into two parallel halves shortens P50.
fn splits(
    tasks: &[&PlannedTask],
    nodes: &[Node],
    contracts: &[String],
    base: f64,
    workers: u32,
    cost: &CostModel,
    out: &mut Vec<Suggestion>,
) {
    let sim: Vec<SimTask> = nodes
        .iter()
        .map(|n| SimTask {
            key: n.key.clone(),
            deps: n.deps.clone(),
            est: n.est,
            conflict_p: 0.0,
        })
        .collect();
    let modes: BTreeMap<String, f64> = nodes.iter().map(|n| (n.key.clone(), n.est.mode)).collect();
    let Ok((path, _)) = critical_path(&sim, &modes) else {
        return;
    };
    let large = SPLIT_LARGE * median_mode(nodes);
    for (i, t) in tasks.iter().enumerate() {
        if !path.contains(&t.key)
            || nonneg(nodes[i].est.mode) <= large
            || criteria(t) < SPLIT_MIN_CRITERIA
            || t.deferred()
        {
            continue;
        }
        if let Some(g) = gain(base, &split(nodes, i), workers, cost)
            && g > 0.0
        {
            out.push(Suggestion::Split {
                key: t.key.clone(),
                by: split_by(t, contracts),
                gain_min: g,
            });
        }
    }
}

/// Task `i` cut into two independent halves of its estimate and draws: both keep its
/// dependencies and its dependents wait for both. The second half goes last, under a fresh key.
fn split(nodes: &[Node], i: usize) -> Vec<Node> {
    let key = &nodes[i].key;
    let mut twin = format!("{key}#2");
    while nodes.iter().any(|n| n.key == twin) {
        twin.push('#');
    }
    let half = |n: &Node| Node {
        key: n.key.clone(),
        deps: n.deps.clone(),
        est: Estimate {
            low: n.est.low / 2.0,
            mode: n.est.mode / 2.0,
            high: n.est.high / 2.0,
        },
        draws: n.draws.iter().map(|d| d / 2.0).collect(),
    };
    let mut out: Vec<Node> = nodes
        .iter()
        .enumerate()
        .map(|(j, n)| {
            if j == i {
                return half(n);
            }
            let mut m = n.clone();
            if m.deps.contains(key) {
                m.deps.push(twin.clone());
            }
            m
        })
        .collect();
    let mut second = half(&nodes[i]);
    second.key = twin;
    out.push(second);
    out
}

/// Contract when the task writes a contract file or produces signatures; Layer when its scope
/// spans two or more top-level layers (the first two directory segments of each glob's literal
/// prefix); otherwise Criterion.
fn split_by(t: &PlannedTask, contracts: &[String]) -> SplitBy {
    if !written_contracts(t, contracts).is_empty() || !t.interfaces().1.is_empty() {
        return SplitBy::Contract;
    }
    let layers: BTreeSet<String> = t.write_scope.iter().map(|g| layer(g)).collect();
    if layers.len() >= 2 {
        SplitBy::Layer
    } else {
        SplitBy::Criterion
    }
}

/// The first two directory segments before any glob metacharacter.
fn layer(glob: &str) -> String {
    let glob = glob.replace('\\', "/");
    let segs: Vec<&str> = glob.split('/').collect();
    let literal = segs
        .iter()
        .position(|s| s.contains(['*', '?', '[', '{']))
        // A literal path names a file: its last segment is not a directory.
        .unwrap_or(segs.len().saturating_sub(1));
    segs[..literal]
        .iter()
        .take(2)
        .copied()
        .collect::<Vec<_>>()
        .join("/")
}

/// The task's scope as `plan check` reads it (a read-only audit's empty scope included).
fn scope_of(t: &PlannedTask) -> Option<Scope> {
    if (t.workflow_id == "audit" || t.workflow_id == "audit_plan") && t.write_scope.is_empty() {
        return Scope::parse::<&str>(&[], false).ok();
    }
    check_scope(&t.write_scope, false).ok().map(|(_, s)| s)
}

/// Contract entries read as repo paths; entries with whitespace are signatures and skipped.
fn contract_paths(contracts: &[String]) -> Vec<RepoPath> {
    contracts
        .iter()
        .filter(|c| !c.chars().any(char::is_whitespace))
        .filter_map(|c| to_repo_path(&c.replace('\\', "/")).ok())
        .collect()
}

/// The contract files the task's scope matches, sorted and unique.
fn written_contracts(t: &PlannedTask, contracts: &[String]) -> Vec<String> {
    let Some(scope) = scope_of(t) else {
        return Vec::new();
    };
    let set: BTreeSet<String> = contract_paths(contracts)
        .iter()
        .filter(|p| scope.matches(p))
        .map(|p| p.as_str().to_owned())
        .collect();
    set.into_iter().collect()
}

/// Every task writing a contract file that `plan check`'s waves do not put in wave 0.
fn to_wave0(tasks: &[&PlannedTask], contracts: &[String], out: &mut Vec<Suggestion>) {
    if contract_paths(contracts).is_empty() {
        return;
    }
    let scopes: Vec<Option<Scope>> = tasks.iter().map(|t| scope_of(t)).collect();
    let nodes: Vec<WaveNode<'_>> = tasks
        .iter()
        .zip(&scopes)
        .map(|(t, s)| WaveNode {
            id: &t.key,
            deps: &t.depends_on_keys,
            scope: s.as_ref(),
        })
        .collect();
    let waves = plan_waves(&nodes);
    for t in tasks {
        let files = written_contracts(t, contracts);
        if files.is_empty() {
            continue;
        }
        let wave = waves.iter().position(|w| w.contains(&t.key));
        let where_ = match wave {
            Some(0) => continue,
            Some(w) => format!("it is in wave {w}"),
            None => "it is on a dependency cycle".to_owned(),
        };
        out.push(Suggestion::ToWave0 {
            key: t.key.clone(),
            reason: format!(
                "writes contract {} but {where_}; contracts go first so readers build against them",
                files.join(", ")
            ),
        });
    }
}

/// Every pair of concurrent tasks (neither reaches the other through dependencies) whose scope
/// coupling is at least `planlint::COUPLING_WARN`.
fn serialize(tasks: &[&PlannedTask], churn: &ChurnStats, out: &mut Vec<Suggestion>) {
    if churn.pairs.is_empty() {
        return;
    }
    let anc = ancestors(tasks);
    for i in 0..tasks.len() {
        for j in i + 1..tasks.len() {
            if anc[i].contains(&j) || anc[j].contains(&i) {
                continue;
            }
            let coupling = scope_coupling(&tasks[i].write_scope, &tasks[j].write_scope, churn);
            if coupling >= COUPLING_WARN {
                out.push(Suggestion::Serialize {
                    a: tasks[i].key.clone(),
                    b: tasks[j].key.clone(),
                    coupling,
                });
            }
        }
    }
}

/// Transitive predecessors of each task (indices); a task on a cycle is its own ancestor.
fn ancestors(tasks: &[&PlannedTask]) -> Vec<BTreeSet<usize>> {
    let index: BTreeMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.key.as_str(), i))
        .collect();
    let direct: Vec<Vec<usize>> = tasks
        .iter()
        .map(|t| {
            t.depends_on_keys
                .iter()
                .filter_map(|d| index.get(d.as_str()).copied())
                .collect()
        })
        .collect();
    (0..tasks.len())
        .map(|i| {
            let mut seen = BTreeSet::new();
            let mut stack = direct[i].clone();
            while let Some(j) = stack.pop() {
                if seen.insert(j) {
                    stack.extend(&direct[j]);
                }
            }
            seen
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coupling::Coupling;
    use crate::plan::Criterion;
    use proptest::prelude::*;
    use serde_json::{Map, json};

    fn task(key: &str, scope: &[&str], deps: &[&str], mode: f64, criteria: usize) -> PlannedTask {
        let mut extra = Map::new();
        extra.insert(
            "estimate".into(),
            json!({"low": mode, "mode": mode, "high": mode}),
        );
        PlannedTask {
            key: key.into(),
            title: format!("Task {key}"),
            acceptance: "it works".into(),
            write_scope: scope.iter().map(|s| s.to_string()).collect(),
            depends_on_keys: deps.iter().map(|s| s.to_string()).collect(),
            workflow_id: "default".into(),
            criteria: Some(
                (0..criteria)
                    .map(|i| Criterion {
                        id: format!("c{i}"),
                        text: "works".into(),
                        test: Some("cargo test".into()),
                        manual: None,
                    })
                    .collect(),
            ),
            extra,
        }
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn run(tasks: &[PlannedTask], workers: u32) -> Vec<Suggestion> {
        improve(
            tasks,
            &BTreeMap::new(),
            &ChurnStats::default(),
            &[],
            workers,
            &CostModel::default(),
        )
    }

    fn churn(a: &str, b: &str, degree: u32) -> ChurnStats {
        ChurnStats {
            pairs: vec![Coupling {
                a: a.into(),
                b: b.into(),
                shared: 5,
                degree,
            }],
            ..ChurnStats::default()
        }
    }

    #[test]
    fn no_improvement_yields_none() {
        let tasks = vec![
            task("a", &["src/a.rs"], &[], 30.0, 2),
            task("b", &["src/b.rs"], &[], 30.0, 2),
            task("c", &["src/c.rs"], &[], 30.0, 2),
        ];
        let stats = churn("src/a.rs", "src/b.rs", 39);
        let contracts = strs(&["src/a.rs", "pub fn a()"]);
        let s = improve(
            &tasks,
            &BTreeMap::new(),
            &stats,
            &contracts,
            3,
            &CostModel::default(),
        );
        assert_eq!(s, Vec::new());
        assert_eq!(run(&[], 2), Vec::new());
    }

    #[test]
    fn merges_a_small_task_on_a_chain() {
        // Chain a(40) -> b(4) -> c(40): folding b into either neighbour saves one spin-up (0.5)
        // and one merge gate (3).
        let tasks = vec![
            task("a", &["src/a.rs"], &[], 40.0, 2),
            task("b", &["src/b.rs"], &["a"], 4.0, 1),
            task("c", &["src/c.rs"], &["b"], 40.0, 2),
        ];
        let want = |a: &str, b: &str| Suggestion::Merge {
            a: a.into(),
            b: b.into(),
            gain_min: 3.5,
        };
        assert_eq!(run(&tasks, 2), vec![want("a", "b"), want("b", "c")]);
    }

    #[test]
    fn no_merge_when_it_lengthens_p50() {
        // a(4) fans out to b(40) and c(40): folding a into b makes c wait for b.
        let tasks = vec![
            task("a", &["src/a.rs"], &[], 4.0, 1),
            task("b", &["src/b.rs"], &["a"], 40.0, 2),
            task("c", &["src/c.rs"], &["a"], 40.0, 2),
        ];
        assert_eq!(run(&tasks, 2), Vec::new());
    }

    #[test]
    fn est_map_overrides_the_task_estimate() {
        let tasks = vec![
            task("a", &["src/a.rs"], &[], 40.0, 2),
            task("b", &["src/b.rs"], &["a"], 4.0, 1),
            task("c", &["src/c.rs"], &["b"], 40.0, 2),
        ];
        let flat = Estimate {
            low: 40.0,
            mode: 40.0,
            high: 40.0,
        };
        let est: BTreeMap<String, Estimate> = [("b".to_string(), flat)].into();
        let s = improve(
            &tasks,
            &est,
            &ChurnStats::default(),
            &[],
            2,
            &CostModel::default(),
        );
        assert_eq!(s, Vec::new());
    }

    #[test]
    fn missing_estimates_come_from_criteria() {
        // No estimates anywhere: 20 min per criterion, so a 1-criterion task between two
        // 6-criterion tasks is small (20 < 0.5 x 120).
        let mut tasks = vec![
            task("a", &["src/a.rs"], &[], 0.0, 6),
            task("b", &["src/b.rs"], &["a"], 0.0, 1),
            task("c", &["src/c.rs"], &["b"], 0.0, 6),
        ];
        for t in &mut tasks {
            t.extra.clear();
        }
        let s = run(&tasks, 2);
        assert_eq!(s.len(), 2, "{s:?}");
        assert!(
            s.iter()
                .all(|x| matches!(x, Suggestion::Merge { gain_min, .. } if *gain_min > 0.0))
        );
    }

    #[test]
    fn splits_a_large_critical_task_when_workers_allow() {
        // s(10) -> big(100, 4 criteria) -> t(10): two 50-min halves in parallel save 47 min
        // (50 of work less one spin-up and one merge gate).
        let tasks = vec![
            task("s", &["src/s.rs"], &[], 10.0, 1),
            task("big", &["src/big/**"], &["s"], 100.0, 4),
            task("t", &["src/t.rs"], &["big"], 10.0, 1),
        ];
        assert_eq!(
            run(&tasks, 2),
            vec![Suggestion::Split {
                key: "big".into(),
                by: SplitBy::Criterion,
                gain_min: 47.0,
            }]
        );
        // One worker runs the halves back to back: slower, so no suggestion.
        assert_eq!(run(&tasks, 1), Vec::new());
        // Three criteria are too few to split.
        let mut few = tasks.clone();
        few[1].criteria.as_mut().unwrap().pop();
        assert_eq!(run(&few, 2), Vec::new());
    }

    #[test]
    fn split_by_layer_and_contract() {
        let t = task(
            "x",
            &["crates/core/src/a.rs", "crates/cli/src/**"],
            &[],
            1.0,
            4,
        );
        assert_eq!(split_by(&t, &[]), SplitBy::Layer);
        let one = task(
            "y",
            &["crates/core/src/a.rs", "crates/core/tests/**"],
            &[],
            1.0,
            4,
        );
        assert_eq!(split_by(&one, &[]), SplitBy::Criterion);
        assert_eq!(
            split_by(&t, &strs(&["crates/core/src/a.rs"])),
            SplitBy::Contract
        );
        let mut produces = one.clone();
        produces
            .extra
            .insert("interfaces".into(), json!({"produces": ["pub fn y()"]}));
        assert_eq!(split_by(&produces, &[]), SplitBy::Contract);
        assert_eq!(layer("src/**"), "src");
        assert_eq!(layer("README.md"), "");
        assert_eq!(layer("web\\src\\app\\page.tsx"), "web/src");
    }

    #[test]
    fn contract_writer_goes_to_wave0() {
        let tasks = vec![
            task("a", &["src/a.rs"], &[], 30.0, 2),
            task("api", &["src/api.rs"], &["a"], 30.0, 2),
            task("schema", &["src/schema.rs"], &[], 30.0, 2),
        ];
        let contracts = strs(&["src/api.rs", "src/schema.rs", "pub fn api()"]);
        let s = improve(
            &tasks,
            &BTreeMap::new(),
            &ChurnStats::default(),
            &contracts,
            2,
            &CostModel::default(),
        );
        assert_eq!(s.len(), 1, "{s:?}");
        let Suggestion::ToWave0 { key, reason } = &s[0] else {
            panic!("{s:?}");
        };
        assert_eq!(key, "api");
        assert!(
            reason.contains("src/api.rs") && reason.contains("wave 1"),
            "{reason}"
        );
    }

    #[test]
    fn serializes_coupled_concurrent_tasks() {
        let tasks = vec![
            task("x", &["src/x.rs"], &[], 30.0, 2),
            task("y", &["src/y.rs"], &[], 30.0, 2),
        ];
        let stats = churn("src/x.rs", "src/y.rs", 40);
        let s = improve(
            &tasks,
            &BTreeMap::new(),
            &stats,
            &[],
            2,
            &CostModel::default(),
        );
        assert_eq!(
            s,
            vec![Suggestion::Serialize {
                a: "x".into(),
                b: "y".into(),
                coupling: 40,
            }]
        );
        // Already ordered: nothing to add.
        let ordered = vec![tasks[0].clone(), task("y", &["src/y.rs"], &["x"], 30.0, 2)];
        let s = improve(
            &ordered,
            &BTreeMap::new(),
            &stats,
            &[],
            2,
            &CostModel::default(),
        );
        assert_eq!(s, Vec::new());
    }

    #[test]
    fn cycles_and_unknown_deps_do_not_panic() {
        let tasks = vec![
            task("a", &["src/a.rs"], &["b", "ghost"], 40.0, 2),
            task("b", &["src/b.rs"], &["a"], 4.0, 1),
            task("a", &["src/dup.rs"], &[], 1.0, 1),
        ];
        assert_eq!(run(&tasks, 2), Vec::new());
        // Unknown dependencies are ignored, so a chain with a dangling dep still merges.
        let tasks = vec![
            task("a", &["src/a.rs"], &["ghost"], 40.0, 2),
            task("b", &["src/b.rs"], &["a"], 4.0, 1),
        ];
        assert_eq!(run(&tasks, 2).len(), 1);
    }

    #[test]
    fn fuses_two_independent_ten_minute_tasks_with_no_makespan_loss() {
        let tasks = vec![
            task("a", &["src/a.rs"], &[], 10.0, 1),
            task("b", &["src/b.rs"], &[], 10.0, 1),
        ];
        // One worker runs them back to back anyway: fused, one spin-up (0.5) less; the first
        // task's merge overlapped the second's work, so the merge saves nothing.
        let s = run(&tasks, 1);
        assert_eq!(
            s,
            vec![Suggestion::FusePar {
                a: "a".into(),
                b: "b".into(),
                gain_min: 0.5,
            }],
        );
        assert_eq!(
            serde_json::to_value(&s[0]).unwrap(),
            json!({"kind": "fusePar", "a": "a", "b": "b", "gain_min": 0.5})
        );
        // Two workers run them side by side: fusing would lengthen the makespan.
        assert_eq!(run(&tasks, 2), Vec::new());
        // Dependent or long tasks are not fused.
        let dependent = vec![
            task("a", &["src/a.rs"], &[], 10.0, 1),
            task("b", &["src/b.rs"], &["a"], 10.0, 1),
        ];
        assert!(
            !run(&dependent, 1)
                .iter()
                .any(|s| matches!(s, Suggestion::FusePar { .. }))
        );
        let longer = vec![
            task("a", &["src/a.rs"], &[], 40.0, 2),
            task("b", &["src/b.rs"], &[], 40.0, 2),
        ];
        assert_eq!(run(&longer, 1), Vec::new());
        let long = vec![
            task("a", &["src/a.rs"], &[], 10.0, 1),
            task("b", &["src/b.rs"], &[], 15.0, 1),
        ];
        assert_eq!(run(&long, 1), Vec::new());
    }

    #[test]
    fn tier_missing_is_a_lint_warning() {
        use crate::planlint::{LintCode, LintContext, Severity, lint_plan};
        let mut tiered = task("a", &["src/a.rs"], &[], 10.0, 1);
        tiered.extra.insert("tier".into(), json!("cheap"));
        let bare = task("b", &["src/b.rs"], &[], 10.0, 1);
        let plan = crate::plan::PlanFile {
            request: None,
            verify: None,
            workspace: None,
            tasks: vec![tiered, bare],
            requirements: None,
            constraints: None,
            decisions: None,
        };
        let l = lint_plan(&plan, &LintContext::default());
        let hit: Vec<_> = l
            .iter()
            .filter(|l| l.code == LintCode::TierMissing)
            .collect();
        assert_eq!(hit.len(), 1, "{l:?}");
        assert_eq!(hit[0].keys, vec!["b".to_string()]);
        assert_eq!(hit[0].severity, Severity::Warn);
    }

    #[test]
    fn serializes_with_kind_tags() {
        let s = Suggestion::Split {
            key: "k".into(),
            by: SplitBy::Contract,
            gain_min: 1.5,
        };
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            json!({"kind": "split", "key": "k", "by": "contract", "gain_min": 1.5})
        );
    }

    /// A random DAG: task i depends on some earlier tasks; random modes and criteria.
    fn plan() -> impl Strategy<Value = Vec<PlannedTask>> {
        proptest::collection::vec((1u32..120, 0usize..6, any::<u8>()), 0..8).prop_map(|rows| {
            rows.iter()
                .enumerate()
                .map(|(i, &(mode, criteria, mask))| {
                    let deps: Vec<String> = (0..i)
                        .filter(|j| mask & (1u8 << j) != 0)
                        .map(|j| format!("t{j}"))
                        .collect();
                    let deps: Vec<&str> = deps.iter().map(String::as_str).collect();
                    let scope = format!("src/m{}/t{i}.rs", i % 3);
                    task(
                        &format!("t{i}"),
                        &[scope.as_str()],
                        &deps,
                        f64::from(mode),
                        criteria,
                    )
                })
                .collect()
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig { failure_persistence: None, cases: 48, ..ProptestConfig::default() })]

        #[test]
        fn deterministic_sorted_and_gains_positive(tasks in plan(), workers in 1u32..4) {
            let stats = churn("src/m0/t0.rs", "src/m1/t1.rs", 70);
            let contracts = strs(&["src/m2/t2.rs"]);
            let go = || improve(&tasks, &BTreeMap::new(), &stats, &contracts, workers, &CostModel::default());
            let s = go();
            prop_assert_eq!(&s, &go());
            let keys: Vec<_> = s.iter().map(sort_key).collect();
            let mut sorted = keys.clone();
            sorted.sort();
            prop_assert_eq!(keys, sorted);
            for x in &s {
                match x {
                    Suggestion::Merge { gain_min, .. } | Suggestion::Split { gain_min, .. } => {
                        prop_assert!(*gain_min > 0.0);
                    }
                    Suggestion::Serialize { coupling, .. } => prop_assert!(*coupling >= COUPLING_WARN),
                    Suggestion::ToWave0 { key, .. } => prop_assert_eq!(key.as_str(), "t2"),
                    Suggestion::FusePar { gain_min, .. } => prop_assert!(*gain_min >= 0.0),
                }
            }
        }
    }
}
