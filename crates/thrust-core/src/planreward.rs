//! Checkout-independent planner replay. Scoring is pure and never runs a criterion or plan command.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::coupling::ChurnStats;
use crate::execmode::ExecMode;
use crate::plan::{check_plan, parse_plan_file};
use crate::planlint::{Analysis, LintCode, LintContext, lint_analysis, literal_path};
use crate::planscore::{self, ReplayFacts};
use crate::scope::{overlaps, to_repo_path};
use crate::sim::{self, Estimate, SimTask};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Facts {
    pub contracts: Vec<String>,
    pub contract_files: Vec<String>,
    pub hot_files: Vec<String>,
    pub files: Option<Vec<String>>,
    pub churn: ChurnStats,
    pub tests_for: BTreeMap<String, Vec<String>>,
}

/// Raise this with any change to the costs below or to how `crit` uses them: scores under different
/// costs do not compare, so both sides of a comparison are rescored under one version.
/// Version 1 took both from [`CostModel::default`](crate::sim::CostModel), at 0.5 each.
/// Version 2 assumed 5 minutes per file and measured `crit` against the plan's own summed work.
pub const COST_VERSION: u32 = 3;
/// Minutes of work per changed file. The midpoint of two measurements, 2026-12-23: 2.25 over
/// 34 one-session tasks of this repo and 1.33 over five Tide boards of 21 tasks.
const FILE_MIN: f64 = 1.8;
/// Minutes a session spends before its work starts: the median of 11 sessions, 2026-12-22.
/// Fixed here, so that a new simulator default does not move the training signal.
const SPINUP_MIN: f64 = 0.68;
/// Share of a conflicting task's minutes that is redone. An assumption; not measured yet.
const REWORK_FRAC: f64 = 0.5;

/// All terms maximize. After a gate failure every term is zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Terms {
    pub validity: f64,
    pub coverage: f64,
    pub seams: f64,
    pub verifiability: f64,
    pub crit: f64,
    pub tax: f64,
}

pub fn mode_weights(mode: ExecMode) -> Terms {
    let (seams, verifiability, crit, tax) = match mode {
        ExecMode::Default => (2.0, 1.5, 1.0, 1.0),
        ExecMode::Overnight => (3.0, 2.0, 0.25, 1.0),
        ExecMode::Thrifty => (2.0, 1.5, 0.25, 3.0),
        ExecMode::Turbo => (2.0, 1.5, 3.0, 1.0),
    };
    Terms {
        validity: 4.0,
        coverage: 3.0,
        seams,
        verifiability,
        crit,
        tax,
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reward {
    pub cost_version: u32,
    pub mode: ExecMode,
    pub valid: bool,
    pub tasks: usize,
    pub fake_edges: usize,
    pub collisions: usize,
    pub tax_minutes: Option<f64>,
    /// The part of `tax_minutes` that is expected rework; the rest is spin-up.
    pub rework_minutes: Option<f64>,
    pub critical_minutes: Option<f64>,
    pub solo_minutes: Option<f64>,
    /// One plain agent doing the covered work in one session.
    pub single_minutes: Option<f64>,
    /// The critical path with each task's spin-up and expected rework. Merge gates are left out.
    pub board_minutes: Option<f64>,
    pub vector: Terms,
    pub weights: Terms,
    pub scalar: f64,
    pub diagnostics: Vec<String>,
}

impl Reward {
    pub fn invalid(mode: ExecMode, diagnostics: Vec<String>) -> Self {
        Self {
            cost_version: COST_VERSION,
            mode,
            valid: false,
            tasks: 0,
            fake_edges: 0,
            collisions: 0,
            tax_minutes: None,
            rework_minutes: None,
            critical_minutes: None,
            solo_minutes: None,
            single_minutes: None,
            board_minutes: None,
            vector: Terms::default(),
            weights: mode_weights(mode),
            scalar: 0.0,
            diagnostics,
        }
    }
}

pub fn score(completion: &str, changed: &[String], facts: &Facts, mode: ExecMode) -> Reward {
    let plan = match parse_plan_file(completion) {
        Ok(plan) => plan,
        Err(err) => return Reward::invalid(mode, vec![err.to_string()]),
    };
    let check = check_plan(&plan.tasks, false);
    if !check.ok {
        return Reward::invalid(
            mode,
            check.problems.into_iter().map(|p| p.message).collect(),
        );
    }

    let a = Analysis::new(&plan);
    let coupling = a.coupling_degrees(Some(&facts.churn));
    let replay = planscore::score_with_analysis(
        &plan,
        changed,
        &ReplayFacts {
            contracts: &facts.contract_files,
            hot_files: &facts.hot_files,
            files: facts.files.as_deref(),
        },
        &a,
    );
    let lints = lint_analysis(
        &plan,
        &LintContext {
            contracts: &facts.contracts,
            hot_files: &facts.hot_files,
            churn: Some(&facts.churn),
            files: facts.files.as_deref(),
            tests_for: Some(&facts.tests_for),
            check_fake_edges: true,
            ..LintContext::default()
        },
        &[],
        &a,
        &coupling,
    );
    let mut diagnostics: Vec<String> = lints
        .iter()
        .map(|l| {
            let code = serde_json::to_value(l.code).expect("lint code serializes");
            format!("{}: {}", code.as_str().unwrap_or_default(), l.message)
        })
        .collect();
    diagnostics.extend(
        replay
            .spillover
            .iter()
            .map(|path| format!("uncovered changed file {path}")),
    );
    diagnostics.extend(
        replay
            .collisions
            .iter()
            .map(|c| format!("collision {} ({})", c.path, c.tasks.join(", "))),
    );
    let fake_edges = lints
        .iter()
        .filter(|l| l.code == LintCode::FakeEdge)
        .count();
    let barrier_lints = lints
        .iter()
        .filter(|l| matches!(l.code, LintCode::ContractsNotFirst | LintCode::HotFile))
        .count();
    let structural_errors = lints
        .iter()
        .filter(|l| {
            l.severity == crate::planlint::Severity::Error
                && !matches!(
                    l.code,
                    LintCode::CriterionWithoutTest
                        | LintCode::ContractsNotFirst
                        | LintCode::HotFile
                )
        })
        .count();

    // Ground task durations in the hidden landing, with equal work per file. Duplicate ownership divides the same work.
    let paths: BTreeSet<_> = changed
        .iter()
        .filter_map(|p| to_repo_path(&p.trim().replace('\\', "/")).ok())
        .collect();
    let n = plan.tasks.len();
    let mut minutes = vec![0.0; n];
    for path in &paths {
        let owners: Vec<_> = (0..n).filter(|&i| a.writes(i, path)).collect();
        for &i in &owners {
            minutes[i] += FILE_MIN / owners.len() as f64;
        }
    }
    let mut conflicts: Vec<f64> = vec![0.0; n];
    let mut overlap_pairs = 0;
    let mut coupled_pairs = 0;
    for (i, degrees) in coupling.iter().enumerate() {
        for (j, &degree) in degrees.iter().enumerate().skip(i + 1) {
            if !a.concurrent(i, j) {
                continue;
            }
            let shared = a.scopes[i]
                .as_ref()
                .zip(a.scopes[j].as_ref())
                .is_some_and(|(left, right)| overlaps(left, right));
            overlap_pairs += usize::from(shared);
            coupled_pairs += usize::from(degree >= crate::planlint::COUPLING_WARN);
            let probability = if shared {
                1.0
            } else {
                f64::from(degree.min(100)) / 100.0
            };
            conflicts[i] = conflicts[i].max(probability);
            conflicts[j] = conflicts[j].max(probability);
        }
    }
    let tasks: Vec<_> = plan
        .tasks
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let m = minutes[i].max(1.0);
            SimTask {
                key: t.key.clone(),
                deps: t.depends_on_keys.clone(),
                est: Estimate {
                    low: m,
                    mode: m,
                    high: m,
                },
                conflict_p: conflicts[i],
            }
        })
        .collect();
    let (_, critical) = match sim::critical_path(&tasks, &BTreeMap::new()) {
        Ok(result) => result,
        Err(err) => return Reward::invalid(mode, vec![err.to_string()]),
    };
    let single = minutes.iter().sum::<f64>() + SPINUP_MIN;
    let sessions: Vec<_> = tasks
        .iter()
        .map(|t| {
            let m = t.est.mode * (1.0 + t.conflict_p * REWORK_FRAC) + SPINUP_MIN;
            SimTask {
                est: Estimate {
                    low: m,
                    mode: m,
                    high: m,
                },
                ..t.clone()
            }
        })
        .collect();
    let (_, board) = match sim::critical_path(&sessions, &BTreeMap::new()) {
        Ok(result) => result,
        Err(err) => return Reward::invalid(mode, vec![err.to_string()]),
    };
    let solo: f64 = tasks.iter().map(|t| t.est.mode).sum();
    let rework = tasks
        .iter()
        .map(|t| t.est.mode * t.conflict_p * REWORK_FRAC)
        .sum::<f64>();
    let tax = SPINUP_MIN * n as f64 + rework;

    let recall = replay.recall.unwrap_or_default();
    // A fictional new path is absent from both the base tree and the landing, so the
    // replay's tree precision alone would give it a free pass.
    let invented = facts.files.as_ref().map_or(0, |files| {
        let tree: BTreeSet<_> = files.iter().map(String::as_str).collect();
        plan.tasks
            .iter()
            .flat_map(|t| &t.write_scope)
            .filter_map(|p| literal_path(p))
            .filter(|p| {
                !tree.contains(p.as_str()) && !to_repo_path(p).is_ok_and(|p| paths.contains(&p))
            })
            .collect::<BTreeSet<_>>()
            .len()
    });
    let precision = replay.precision.unwrap_or_default();
    let precision = if replay.covered == 0 {
        0.0
    } else {
        let covered = replay.covered as f64;
        covered / (covered / precision + invented as f64)
    };
    if invented > 0 && !changed.is_empty() {
        diagnostics.push(format!(
            "{invented} literal scope paths are absent from both the base tree and the landing"
        ));
    }
    let productive = minutes.iter().filter(|&&m| m > 0.0).count() as f64 / n as f64;
    let coverage = if recall + precision == 0.0 {
        0.0
    } else {
        productive * 2.0 * recall * precision / (recall + precision)
    };
    let issues = overlap_pairs
        + coupled_pairs
        + fake_edges
        + structural_errors
        + replay.barriers.len().max(barrier_lints);
    let seams = 1.0 / (1 + issues) as f64;
    let verifiability = plan
        .tasks
        .iter()
        .map(|t| {
            let criteria = t.criteria.as_deref().unwrap_or_default();
            let tests: BTreeSet<_> = criteria
                .iter()
                .filter_map(|c| c.test.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            tests.len() as f64 / criteria.len().max(1) as f64
        })
        .sum::<f64>()
        / n as f64;
    let vector = Terms {
        validity: 1.0,
        coverage,
        seams,
        verifiability,
        crit: (1.0 - board / single).max(0.0) * coverage * seams,
        tax: 1.0 / (1.0 + tax / 5.0),
    };
    let weights = mode_weights(mode);
    let scalar = vector.validity * weights.validity
        + vector.coverage * weights.coverage
        + vector.seams * weights.seams
        + vector.verifiability * weights.verifiability
        + vector.crit * weights.crit
        + vector.tax * weights.tax;
    Reward {
        cost_version: COST_VERSION,
        mode,
        valid: true,
        tasks: n,
        fake_edges,
        collisions: replay.collisions.len(),
        tax_minutes: Some(tax),
        rework_minutes: Some(rework),
        critical_minutes: Some(critical),
        solo_minutes: Some(solo),
        single_minutes: Some(single),
        board_minutes: Some(board),
        vector,
        weights,
        scalar,
        diagnostics,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::{Value, json};

    fn task(key: &str, paths: &[&str], deps: &[&str]) -> Value {
        json!({
            "key": key, "title": key, "acceptance": "The changes pass their own tests",
            "writeScope": paths, "dependsOnKeys": deps, "workflowId": "default",
            "criteria": [{"id": "C1", "text": "The behavior is covered", "test": format!("test-{key}")}],
        })
    }

    fn fixture(tasks: &[Value]) -> Reward {
        score(
            &json!({"tasks": tasks}).to_string(),
            &["src/a.ts".to_owned(), "src/b.ts".to_owned()],
            &Facts {
                files: Some(
                    ["src/a.ts", "src/b.ts", "src/other.ts"]
                        .map(str::to_owned)
                        .to_vec(),
                ),
                ..Facts::default()
            },
            ExecMode::Turbo,
        )
    }

    #[test]
    fn invalid_graphs_skip_every_term() {
        let invalid = fixture(&[
            task("a", &["src/a.ts"], &["b"]),
            task("b", &["src/b.ts"], &["a"]),
        ]);
        assert!(!invalid.valid);
        assert_eq!(invalid.vector, Terms::default());
        assert_eq!(invalid.tax_minutes, None);
        assert!(!invalid.diagnostics.is_empty());
    }

    /// Pinned numbers: a changed simulator default must not move them, and a deliberate
    /// change to a cost must raise the version with them.
    #[test]
    fn costs_are_the_rewards_own_and_carry_their_version() {
        let a = task("a", &["src/a.ts"], &[]);
        let clean = fixture(&[a.clone(), task("b", &["src/b.ts"], &[])]);
        assert_eq!(clean.cost_version, 3);
        assert_eq!(clean.rework_minutes, Some(0.0));
        assert!((clean.tax_minutes.unwrap() - 2.0 * 0.68).abs() < 1e-9);
        let collision = fixture(&[a, task("b", &["src/b.ts", "src/a.ts"], &[])]);
        let rework = collision.rework_minutes.unwrap();
        assert!(rework > 0.0);
        assert!((collision.tax_minutes.unwrap() - 2.0 * 0.68 - rework).abs() < 1e-9);
        let invalid = serde_json::to_value(Reward::invalid(ExecMode::Default, vec![])).unwrap();
        assert_eq!(invalid["costVersion"], 3);
        // Two parallel one-file tasks against one agent writing both files.
        assert!((clean.solo_minutes.unwrap() - 3.6).abs() < 1e-9);
        assert!((clean.single_minutes.unwrap() - (3.6 + 0.68)).abs() < 1e-9);
        assert!((clean.board_minutes.unwrap() - (1.8 + 0.68)).abs() < 1e-9);
        assert_eq!(invalid["reworkMinutes"], Value::Null);
    }

    /// `crit` pays only for time saved against one agent doing the whole change.
    #[test]
    fn a_plan_no_faster_than_one_agent_earns_no_speed_reward() {
        let one = fixture(&[task("a", &["src/a.ts", "src/b.ts"], &[])]);
        assert_eq!(one.board_minutes, one.single_minutes);
        assert_eq!(one.vector.crit, 0.0);
        let mut provider = task("a", &["src/a.ts"], &[]);
        provider["interfaces"] = json!({"produces": ["fn output()"]});
        let mut consumer = task("b", &["src/b.ts"], &["a"]);
        consumer["interfaces"] = json!({"consumes": ["fn output()"]});
        let chain = fixture(&[provider, consumer]);
        assert!(chain.board_minutes > chain.single_minutes);
        assert_eq!(chain.vector.crit, 0.0);
        // Work that no agent needs to do does not make the single agent look slower.
        let (a, b) = (task("a", &["src/a.ts"], &[]), task("b", &["src/b.ts"], &[]));
        let clean = fixture(&[a.clone(), b.clone()]);
        let idle = fixture(&[a, b, task("idle", &["src/other.ts"], &[])]);
        assert_eq!(idle.single_minutes, clean.single_minutes);
        assert!(clean.vector.crit > 0.0);
    }

    #[test]
    fn scope_hacks_and_unsupported_edges_lose_reward() {
        let a = task("a", &["src/a.ts"], &[]);
        let b = task("b", &["src/b.ts"], &[]);
        let clean = fixture(&[a.clone(), b.clone()]);
        let oversized = fixture(&[task("a", &["src/*.ts"], &[])]);
        let invented = fixture(&[task("a", &["src/a.ts", "src/fake.ts"], &[]), b.clone()]);
        let split_idle = fixture(&[a.clone(), b.clone(), task("idle", &["src/fake.ts"], &[])]);
        let fake_edge = fixture(&[a.clone(), task("b", &["src/b.ts"], &["a"])]);
        let collision = fixture(&[a.clone(), task("b", &["src/b.ts", "src/a.ts"], &[])]);
        for reward in [&oversized, &invented, &split_idle, &fake_edge, &collision] {
            assert!(reward.scalar < clean.scalar, "{reward:?}");
        }
        assert_eq!(fake_edge.fake_edges, 1);
        assert_eq!(collision.collisions, 1);
        assert!(collision.tax_minutes > clean.tax_minutes);
        let mut provider = a;
        provider["interfaces"] = json!({"produces": ["fn output()"]});
        let mut consumer = task("b", &["src/b.ts"], &["a"]);
        consumer["interfaces"] = json!({"consumes": ["fn output()"]});
        assert_eq!(fixture(&[provider, consumer]).fake_edges, 0);
    }

    #[test]
    fn coupled_scopes_and_untested_criteria_lose_reward() {
        let a = task("a", &["src/a.ts"], &[]);
        let mut b = task("b", &["src/b.ts"], &[]);
        let baseline = fixture(&[a.clone(), b.clone()]);
        b["criteria"] = json!([
            {"id": "C1", "text": "A", "test": "test-a"},
            {"id": "C2", "text": "B", "test": "test-a"},
            {"id": "C3", "text": "C", "test": null, "manual": true},
        ]);
        let coupled = score(
            &json!({"tasks": [a, b]}).to_string(),
            &["src/a.ts".to_owned(), "src/b.ts".to_owned()],
            &Facts {
                churn: ChurnStats {
                    pairs: vec![crate::coupling::Coupling {
                        a: "src/a.ts".to_owned(),
                        b: "src/b.ts".to_owned(),
                        shared: 5,
                        degree: 80,
                    }],
                    ..ChurnStats::default()
                },
                ..Facts::default()
            },
            ExecMode::Turbo,
        );
        assert!(coupled.valid);
        assert!(coupled.vector.seams < baseline.vector.seams);
        assert!(coupled.vector.verifiability < baseline.vector.verifiability);
    }

    proptest! {
        #[test]
        fn self_reported_times_do_not_change_the_reward(a in 0.01f64..1000.0, b in 0.01f64..1000.0) {
            let mut tasks = [task("a", &["src/a.ts"], &[]), task("b", &["src/b.ts"], &[])];
            let expected = fixture(&tasks);
            for (task, m) in tasks.iter_mut().zip([a, b]) {
                task["estimate"] = json!({"low": m, "mode": m, "high": m});
            }
            let scored = fixture(&tasks);
            prop_assert_eq!(scored.vector, expected.vector);
            prop_assert_eq!(scored.scalar, expected.scalar);
        }
    }
}
