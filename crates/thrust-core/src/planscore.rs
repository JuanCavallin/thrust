//! Planner replay against history (Tier 1): a plan's declared write scopes scored against the
//! files a real landing changed.
//!
//! The plan is what a planner wrote at the landing's base commit; `changed` is what the landing
//! (base to merge) really touched. Four measures, none of which needs a model or a clock:
//!
//! - recall: the share of changed files some task's scope covers; the rest is spillover
//!   (changed files in no scope);
//! - precision: the share of the files the scopes declare that were changed, over the base
//!   tree's files when the caller has them (`ReplayFacts::files`), else the share of scope
//!   entries that matched at least one changed file;
//! - concurrent collision: a changed file two or more tasks cover whose tasks have no
//!   dependency path between them, so they can run in the same wave;
//! - missing barrier: a changed hub file, a contract or a hot file by the architecture map's
//!   rules, that the plan leaves unordered. Contracts use `ContractsNotFirst` (the writer is
//!   not in wave 0, or does not precede a reader) and hot files use `HotFile` (two concurrent
//!   writers); both are the planner's own lints (`planlint`), run once per changed hub file. A
//!   contract an `interfaces.spec` entry stubs (`at`) has its barrier in the scaffold, which
//!   lands before any task starts, and is skipped.
//!
//! Pure: no IO, no clock. Paths are repo-relative, `\` read as `/`, and output is sorted, so a
//! replay gives the same score on any machine. Scopes are compared case-sensitively, as the
//! lints do; a task whose scope does not parse writes nothing here (`plan check` reports it).

use std::collections::BTreeSet;

use serde::Serialize;

use crate::plan::{PlanFile, check_scope};
use crate::planlint::{Analysis, lint_barrier};
use crate::scope::{RepoPath, to_repo_path};

/// What the repo, as of the landing's base, says about hub files and its tree.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReplayFacts<'a> {
    /// The architecture map's contract files.
    pub contracts: &'a [String],
    /// The architecture map's hotspots.
    pub hot_files: &'a [String],
    /// Every file of the base tree (the map's files); `None` without a map.
    pub files: Option<&'a [String]>,
}

/// What `precision` was measured over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PrecisionBasis {
    /// Files the scopes match in the base tree (and the changed files).
    Files,
    /// Scope entries (globs), for lack of a tree.
    Entries,
}

/// A changed file covered by tasks that can run at the same time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Collision {
    pub path: String,
    /// The covering tasks that are concurrent with another covering task, in plan order.
    pub tasks: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BarrierKind {
    Contract,
    Hot,
}

/// A changed hub file the plan does not order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Barrier {
    pub path: String,
    pub kind: BarrierKind,
    /// The tasks the lint names, in plan order.
    pub keys: Vec<String>,
    /// The lint messages, joined.
    pub detail: String,
}

/// The changed files a task's scope covers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TaskHits {
    pub key: String,
    pub changed: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayScore {
    pub tasks: usize,
    /// Distinct changed files scored.
    pub changed: usize,
    /// Changed-file entries that were not repo-relative paths, dropped.
    pub ignored: usize,
    /// Changed files in at least one scope.
    pub covered: usize,
    /// Covered over changed; `None` when nothing changed.
    pub recall: Option<f64>,
    pub precision: Option<f64>,
    pub precision_basis: PrecisionBasis,
    /// Changed files in no scope.
    pub spillover: Vec<String>,
    pub spillover_rate: Option<f64>,
    pub collisions: Vec<Collision>,
    /// Colliding files over changed files.
    pub collision_rate: Option<f64>,
    pub barriers: Vec<Barrier>,
    /// Changed contracts a scaffold stub covers.
    pub scaffolded: Vec<String>,
    pub per_task: Vec<TaskHits>,
    /// Something changed, and nothing spilled, collided or lacked a barrier.
    pub clean: bool,
}

fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

fn ratio(n: usize, d: usize) -> Option<f64> {
    (d > 0).then(|| r3(n as f64 / d as f64))
}

/// `a/b\c` as a repo path, `None` when it is not one.
fn repo_path(raw: &str) -> Option<RepoPath> {
    to_repo_path(&raw.replace('\\', "/")).ok()
}

/// Scores `plan` against the files `changed` by the landing.
pub fn score(plan: &PlanFile, changed: &[String], facts: &ReplayFacts<'_>) -> ReplayScore {
    score_with_analysis(plan, changed, facts, &Analysis::new(plan))
}

pub(crate) fn score_with_analysis(
    plan: &PlanFile,
    changed: &[String],
    facts: &ReplayFacts<'_>,
    a: &Analysis<'_>,
) -> ReplayScore {
    let mut ignored = 0;
    let mut paths: BTreeSet<RepoPath> = BTreeSet::new();
    for raw in changed.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        match repo_path(raw) {
            Some(p) => {
                paths.insert(p);
            }
            None => ignored += 1,
        }
    }
    let paths: Vec<RepoPath> = paths.into_iter().collect();

    let n = plan.tasks.len();
    let writers = |p: &RepoPath| -> Vec<usize> { (0..n).filter(|&i| a.writes(i, p)).collect() };

    let mut spillover = Vec::new();
    let mut collisions = Vec::new();
    let mut hits = vec![0usize; n];
    for p in &paths {
        let w = writers(p);
        if w.is_empty() {
            spillover.push(p.to_string());
            continue;
        }
        for &i in &w {
            hits[i] += 1;
        }
        let racing: Vec<String> = w
            .iter()
            .filter(|&&i| w.iter().any(|&j| a.concurrent(i, j)))
            .map(|&i| plan.tasks[i].key.clone())
            .collect();
        if !racing.is_empty() {
            collisions.push(Collision {
                path: p.to_string(),
                tasks: racing,
            });
        }
    }
    let covered = paths.len() - spillover.len();

    let (precision, precision_basis) = match facts.files {
        Some(files) => {
            // The base tree plus the changed files (a new file is not in the tree).
            let tree: BTreeSet<RepoPath> = files
                .iter()
                .filter_map(|f| repo_path(f))
                .chain(paths.iter().cloned())
                .collect();
            let declared = declared_files(a, &tree);
            (ratio(covered, declared), PrecisionBasis::Files)
        }
        None => {
            let entries: BTreeSet<&str> = plan
                .tasks
                .iter()
                .flat_map(|t| t.write_scope.iter().map(String::as_str))
                .collect();
            let hit = entries
                .iter()
                .filter(|e| {
                    check_scope(&[(**e).to_owned()], false)
                        .is_ok_and(|(_, s)| paths.iter().any(|p| s.matches(p)))
                })
                .count();
            (ratio(hit, entries.len()), PrecisionBasis::Entries)
        }
    };

    // Hub files the landing changed. A scaffold stubs a contract before any task starts.
    let stubbed: BTreeSet<RepoPath> = plan
        .tasks
        .iter()
        .flat_map(|t| t.interface_spec())
        .filter_map(|s| s.at.as_deref().and_then(repo_path))
        .collect();
    let changed_hub = |list: &[String]| -> Vec<RepoPath> {
        let hub: BTreeSet<RepoPath> = list.iter().filter_map(|f| repo_path(f)).collect();
        paths.iter().filter(|p| hub.contains(p)).cloned().collect()
    };
    let mut scaffolded = Vec::new();
    let mut barriers = Vec::new();
    for (kind, hub) in [
        (BarrierKind::Contract, changed_hub(facts.contracts)),
        (BarrierKind::Hot, changed_hub(facts.hot_files)),
    ] {
        for p in hub {
            if kind == BarrierKind::Contract && stubbed.contains(&p) {
                scaffolded.push(p.to_string());
                continue;
            }
            let lints = lint_barrier(a, &p, kind == BarrierKind::Contract);
            if lints.is_empty() {
                continue;
            }
            let keys: Vec<String> = plan
                .tasks
                .iter()
                .map(|t| &t.key)
                .filter(|k| lints.iter().any(|l| l.keys.contains(k)))
                .cloned()
                .collect();
            barriers.push(Barrier {
                path: p.to_string(),
                kind,
                keys,
                detail: lints
                    .iter()
                    .map(|l| l.message.as_str())
                    .collect::<Vec<_>>()
                    .join("; "),
            });
        }
    }
    scaffolded.sort();
    scaffolded.dedup();

    let changed_n = paths.len();
    let clean =
        changed_n > 0 && spillover.is_empty() && collisions.is_empty() && barriers.is_empty();
    ReplayScore {
        tasks: n,
        changed: changed_n,
        ignored,
        covered,
        recall: ratio(covered, changed_n),
        precision,
        precision_basis,
        spillover_rate: ratio(spillover.len(), changed_n),
        collision_rate: ratio(collisions.len(), changed_n),
        spillover,
        collisions,
        barriers,
        scaffolded,
        per_task: plan
            .tasks
            .iter()
            .zip(hits)
            .map(|(t, changed)| TaskHits {
                key: t.key.clone(),
                changed,
            })
            .collect(),
        clean,
    }
}

/// Split each tree path once for pattern matching. On a single-repo tree,
/// anchored literals can be counted by lookup without a scan.
fn declared_files(a: &Analysis<'_>, tree: &BTreeSet<RepoPath>) -> usize {
    let single_repo = tree.iter().all(|p| p.repo().is_none());
    let mut literal = BTreeSet::new();
    let mut patterns = Vec::new();
    for glob in a.scopes.iter().flatten().flat_map(|scope| scope.globs()) {
        if single_repo && let Some(exact) = glob.exact_path().and_then(|p| repo_path(&p)) {
            literal.insert(exact);
        } else {
            patterns.push(glob);
        }
    }
    if patterns.is_empty() {
        return literal.iter().filter(|p| tree.contains(*p)).count();
    }
    tree.iter()
        .filter(|p| {
            literal.contains(p) || {
                let parts: Vec<_> = p.path().split('/').collect();
                patterns.iter().any(|g| g.matches_parts(p.repo(), &parts))
            }
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::parse_plan_file;

    fn task(key: &str, scope: &[&str], deps: &[&str]) -> serde_json::Value {
        serde_json::json!({
            "key": key, "title": key, "acceptance": "x", "writeScope": scope,
            "dependsOnKeys": deps, "workflowId": "default"
        })
    }

    fn plan(tasks: Vec<serde_json::Value>) -> PlanFile {
        parse_plan_file(&serde_json::json!({ "tasks": tasks }).to_string()).unwrap()
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn recall_precision_and_spillover() {
        let p = plan(vec![
            task("a", &["src/a/**"], &[]),
            task("b", &["src/b.rs", "docs/**"], &[]),
        ]);
        let changed = strs(&["src/a/x.rs", "src/a/y.rs", "src/b.rs", "Cargo.lock"]);
        let s = score(&p, &changed, &ReplayFacts::default());
        assert_eq!((s.changed, s.covered), (4, 3));
        assert_eq!(s.recall, Some(0.75));
        assert_eq!(s.spillover, ["Cargo.lock"]);
        assert_eq!(s.spillover_rate, Some(0.25));
        // Two of the three scope entries matched a changed file: `docs/**` did not.
        assert_eq!(s.precision_basis, PrecisionBasis::Entries);
        assert_eq!(s.precision, Some(0.667));
        assert_eq!(
            s.per_task,
            [
                TaskHits {
                    key: "a".into(),
                    changed: 2
                },
                TaskHits {
                    key: "b".into(),
                    changed: 1
                }
            ]
        );
        assert!(s.collisions.is_empty() && s.barriers.is_empty());
        assert!(!s.clean);
    }

    #[test]
    fn precision_over_the_tree_penalises_a_broad_scope() {
        let p = plan(vec![task("a", &["src/**"], &[])]);
        let tree = strs(&["src/a.rs", "src/b.rs", "src/c.rs", "src/d.rs", "README.md"]);
        let s = score(
            &p,
            &strs(&["src/a.rs", "src/new.rs"]),
            &ReplayFacts {
                files: Some(&tree),
                ..ReplayFacts::default()
            },
        );
        // The scope declares 5 files (4 in the tree and the new one); 2 were changed.
        assert_eq!(s.precision_basis, PrecisionBasis::Files);
        assert_eq!(s.precision, Some(0.4));
        assert_eq!(s.recall, Some(1.0));
        assert!(s.clean);
    }

    #[test]
    fn tree_precision_handles_anchored_paths_basename_globs_and_repo_qualifiers() {
        let p = plan(vec![task("a", &["./README.md", "mod.ts", "src/a.ts"], &[])]);
        let tree = strs(&[
            "README.md",
            "docs/README.md",
            "docs/mod.ts",
            "src/mod.ts",
            "src/a.ts",
        ]);
        let changed = strs(&["src/mod.ts", "src/a.ts"]);
        for files in [
            tree.clone(),
            tree.iter().map(|p| format!("docs:{p}")).collect(),
        ] {
            let changed = if files[0].starts_with("docs:") {
                changed.iter().map(|p| format!("docs:{p}")).collect()
            } else {
                changed.clone()
            };
            assert_eq!(
                score(
                    &p,
                    &changed,
                    &ReplayFacts {
                        files: Some(&files),
                        ..ReplayFacts::default()
                    }
                )
                .precision,
                Some(0.5)
            );
        }
    }

    #[test]
    fn a_collision_needs_two_covering_tasks_with_no_path_between_them() {
        let both = ["src/shared.rs"];
        let free = plan(vec![
            task("a", &["src/a.rs", both[0]], &[]),
            task("b", &["src/b.rs", both[0]], &[]),
        ]);
        let changed = strs(&["src/shared.rs", "src/a.rs"]);
        let s = score(&free, &changed, &ReplayFacts::default());
        assert_eq!(
            s.collisions,
            [Collision {
                path: "src/shared.rs".into(),
                tasks: strs(&["a", "b"])
            }]
        );
        assert_eq!(s.collision_rate, Some(0.5));
        // Ordered through a middle task: the overlap is serialised, so no collision.
        let ordered = plan(vec![
            task("a", &["src/a.rs", both[0]], &[]),
            task("m", &["src/m.rs"], &["a"]),
            task("b", &["src/b.rs", both[0]], &["m"]),
        ]);
        assert!(
            score(&ordered, &changed, &ReplayFacts::default())
                .collisions
                .is_empty()
        );
        // Only the concurrent ones are named: c is behind a, but races b.
        let mixed = plan(vec![
            task("a", &[both[0]], &[]),
            task("b", &[both[0]], &[]),
            task("c", &[both[0]], &["a"]),
        ]);
        let s = score(&mixed, &strs(&[both[0]]), &ReplayFacts::default());
        assert_eq!(s.collisions[0].tasks, ["a", "b", "c"]);
    }

    #[test]
    fn a_changed_contract_must_be_written_first_and_before_its_readers() {
        let contracts = strs(&["src/api/schema.rs"]);
        let facts = ReplayFacts {
            contracts: &contracts,
            ..ReplayFacts::default()
        };
        let changed = strs(&["src/api/schema.rs", "src/api/use.rs"]);
        // The writer and a reader under the contract's directory, with no order.
        let loose = plan(vec![
            task("w", &["src/api/schema.rs"], &[]),
            task("r", &["src/api/use.rs"], &[]),
        ]);
        let s = score(&loose, &changed, &facts);
        assert_eq!(s.barriers.len(), 1, "{:?}", s.barriers);
        assert_eq!(s.barriers[0].kind, BarrierKind::Contract);
        assert_eq!(s.barriers[0].path, "src/api/schema.rs");
        assert_eq!(s.barriers[0].keys, ["w", "r"]);
        assert!(!s.clean);
        // The reader waits for the writer: ordered.
        let ordered = plan(vec![
            task("w", &["src/api/schema.rs"], &[]),
            task("r", &["src/api/use.rs"], &["w"]),
        ]);
        let s = score(&ordered, &changed, &facts);
        assert!(s.barriers.is_empty() && s.clean, "{:?}", s.barriers);
        // A contract the landing did not change is not judged.
        let s = score(&loose, &strs(&["src/api/use.rs"]), &facts);
        assert!(s.barriers.is_empty());
    }

    #[test]
    fn a_scaffold_stub_is_the_barrier() {
        let contracts = strs(&["src/api/schema.rs"]);
        let facts = ReplayFacts {
            contracts: &contracts,
            ..ReplayFacts::default()
        };
        let mut w = task("w", &["src/api/schema.rs"], &[]);
        w["interfaces"] = serde_json::json!({
            "consumes": [], "produces": ["pub struct Row"],
            "spec": [{"kind": "type", "name": "Row", "at": "src/api/schema.rs",
                      "sig": "pub struct Row", "implementer": "w"}]
        });
        let p = plan(vec![w, task("r", &["src/api/use.rs"], &[])]);
        let s = score(&p, &strs(&["src/api/schema.rs", "src/api/use.rs"]), &facts);
        assert!(s.barriers.is_empty(), "{:?}", s.barriers);
        assert_eq!(s.scaffolded, ["src/api/schema.rs"]);
    }

    #[test]
    fn a_changed_hot_file_two_concurrent_tasks_write_is_a_missing_barrier() {
        let hot = strs(&["src/lib.rs"]);
        let facts = ReplayFacts {
            hot_files: &hot,
            ..ReplayFacts::default()
        };
        let changed = strs(&["src/lib.rs"]);
        let p = plan(vec![
            task("a", &["src/lib.rs"], &[]),
            task("b", &["src/lib.rs"], &[]),
        ]);
        let s = score(&p, &changed, &facts);
        assert_eq!(s.barriers.len(), 1);
        assert_eq!(s.barriers[0].kind, BarrierKind::Hot);
        assert_eq!(s.barriers[0].keys, ["a", "b"]);
        // The same plan with the second task after the first has neither.
        let p = plan(vec![
            task("a", &["src/lib.rs"], &[]),
            task("b", &["src/lib.rs"], &["a"]),
        ]);
        let s = score(&p, &changed, &facts);
        assert!(s.barriers.is_empty() && s.collisions.is_empty() && s.clean);
        // An unchanged hot file is not judged.
        let p = plan(vec![
            task("a", &["src/lib.rs"], &[]),
            task("b", &["src/lib.rs"], &[]),
        ]);
        assert!(
            score(&p, &strs(&["src/other.rs"]), &facts)
                .barriers
                .is_empty()
        );
    }

    #[test]
    fn paths_are_normalised_deduplicated_and_bad_ones_counted() {
        let p = plan(vec![task("a", &["src/**"], &[])]);
        let changed = strs(&[
            "src\\a.rs",
            "src/a.rs",
            " src/b.rs ",
            "",
            "../outside.rs",
            "/abs.rs",
        ]);
        let s = score(&p, &changed, &ReplayFacts::default());
        assert_eq!((s.changed, s.ignored, s.covered), (2, 2, 2));
        assert!(s.clean);
        // Nothing changed: nothing to rate, and not clean.
        let s = score(&p, &[], &ReplayFacts::default());
        assert_eq!((s.recall, s.spillover_rate, s.clean), (None, None, false));
    }

    #[test]
    fn a_scope_that_does_not_parse_covers_nothing_and_output_is_deterministic() {
        let mut bad = task("bad", &["src/**"], &[]);
        bad["writeScope"] = serde_json::json!(["../x"]);
        let p = plan(vec![bad, task("ok", &["b/**", "a/**"], &[])]);
        let changed = strs(&["b/2.rs", "z.rs", "a/1.rs", "y.rs"]);
        let s = score(&p, &changed, &ReplayFacts::default());
        assert_eq!(s.spillover, ["y.rs", "z.rs"]);
        assert_eq!(s.per_task[0].changed, 0);
        assert_eq!(s, score(&p, &changed, &ReplayFacts::default()));
    }

    #[test]
    fn json_is_camel_case() {
        let p = plan(vec![task("a", &["src/**"], &[])]);
        let v =
            serde_json::to_value(score(&p, &strs(&["src/a.rs"]), &ReplayFacts::default())).unwrap();
        assert_eq!(v["precisionBasis"], "entries");
        assert_eq!(v["perTask"][0]["key"], "a");
        assert_eq!(v["spilloverRate"], 0.0);
    }
}
