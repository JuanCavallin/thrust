//! Plan lint (spec 2026-12-15 planner, section 4): the planner's rules beyond `plan check`
//! (criteria with tests, contracts first, hot files, coupled scopes, budget, coverage,
//! interfaces, task size, estimates far from the repo's history).
//!
//! Dependencies resolve to the first task with the key (as `plan check` does); unknown keys are
//! ignored. Two tasks are concurrent when neither transitively depends on the other. Scopes are
//! compared case-sensitively; a scope that does not parse writes nothing here (`plan check`
//! already reports it). `ctx.contracts` holds contract files and what the tree already provides:
//! an entry with whitespace is an exact signature; a bare name (letters, digits, `_`, `$`: an
//! export of a contract file, as the architecture map lists them) provides any signature
//! declaring that name; any other entry is a path.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::plan::{
    InterfaceSpec, Needs, PlanFile, PlannedTask, SpecKind, WaveNode, check_scope, plan_waves,
};
use crate::scope::{RepoPath, Scope, overlaps, to_repo_path};

mod structure;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LintCode {
    CriterionWithoutTest,
    NoCriteria,
    ContractsNotFirst,
    HotFile,
    CoupledScopes,
    /// A direct dependency with no evidence in scopes, coupling or interfaces.
    FakeEdge,
    OverBudget,
    Uncovered,
    Orphan,
    MissingInterfaces,
    InterfaceMismatch,
    TooSmall,
    TooLarge,
    EstimateGap,
    /// A new Rust file whose declaring module file (`mod.rs`, `lib.rs`, `main.rs` or
    /// `<dir>.rs`) no task writes.
    ScopeMiss,
    /// A criterion's test file is outside its task's scope.
    CriterionTestOutOfScope,
    /// An in-scope source file's linked tests (the architecture map's `tests_for`) are in no
    /// task's scope.
    UnownedTests,
    /// A tests-only task with a single dependency: fold it into that dependency.
    StandaloneTestsStep,
    /// A task without a `tier`.
    TierMissing,
    /// An `interfaces.spec` entry missing a signature, location or implementer it needs.
    SpecIncomplete,
    /// An `interfaces.spec` entry whose `at` file no task's scope owns.
    SpecUnowned,
    /// A consumed interface no task produces or specifies.
    ConsumeUnproduced,
    /// A new Rust file that no declared module reaches.
    UnreachableFile,
    /// A `behavior` consume whose producer has no test.
    BehaviorUntested,
    /// An `interfaces.spec` entry `scaffold::spec::check_spec` refuses.
    SpecInvalid,
    /// A spec entry whose implementer is not a task of the plan.
    ContractUnimplemented,
    /// A stub's `at` file in more than one task's scope.
    StubMultiOwner,
    /// A stub's `at` file outside its implementer's scope.
    StubUnowned,
    /// A scope that writes a file the landed scaffold froze.
    FrozenFileInScope,
    /// A wave-0 wiring task over the scaffold caps (8 scope entries, 6 criteria).
    ScaffoldTooBig,
    /// Consecutive one-task waves, each depending on the last, in scaffold mode.
    FoundationChain,
    /// A task 3 or more tasks, and 60% or more of the plan, depend on directly.
    HighFanoutHelper,
    /// A consumer whose criterion calls a producer's stub, with a consume not `needs: behavior`.
    BehaviorDepMissing,
    /// A scope with a path past runs needed another one with (`.thrust/learned.json`), without
    /// that one.
    LearnedPair,
    /// A scope entry for a file Claude Code refuses to let a background worker edit.
    WorkerProtected,
    /// A scope with a file at 80% or more of the guide's `fileLines`, without its sibling
    /// directory.
    FileNearLimit,
    /// The same for a file already over it.
    FileTooLarge,
    /// A new file in no area of the structure guide.
    MisplacedFile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warn,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Lint {
    pub code: LintCode,
    pub severity: Severity,
    pub keys: Vec<String>,
    pub message: String,
}

/// What the lint knows about the repo. `max_tasks` 0 (the derived default) means the spec's
/// default of 32.
#[derive(Default)]
pub struct LintContext<'a> {
    /// Check dependencies for explicit evidence when scoring a planner rollout.
    pub check_fake_edges: bool,
    pub contracts: &'a [String],
    pub hot_files: &'a [String],
    pub churn: Option<&'a crate::coupling::ChurnStats>,
    /// The estimate each task is judged by; it wins over the task's own `estimate` (a planner
    /// estimate blended toward history arrives here).
    pub estimates: Option<&'a BTreeMap<String, crate::sim::Estimate>>,
    /// History-calibrated estimates by key, given once the repo has enough history: a task's
    /// own `estimate` this far from its prior is `EstimateGap`.
    pub priors: Option<&'a BTreeMap<String, crate::sim::Estimate>>,
    /// A session's spin-up in minutes: a task estimated below it (or below
    /// `TOO_SMALL_MINUTES`) is `TooSmall`. 0 when unknown.
    pub spinup_min: f64,
    pub max_tasks: usize,
    /// The repo files the architecture map lists (`None` without a map): a literal scope path
    /// not among them is a new file (`ScopeMiss`), and a criterion's `--test NAME` resolves
    /// against them.
    pub files: Option<&'a [String]>,
    /// The architecture map's source -> test links (`ArchMap::tests_for`), for `UnownedTests`.
    pub tests_for: Option<&'a BTreeMap<String, Vec<String>>>,
    /// The repo's learned needed pairs (`.thrust/learned.json`), for `LearnedPair`.
    pub learned: Option<&'a crate::learned::Learned>,
    /// The repo's structure guide, for the three structure lints.
    pub structure: Option<&'a crate::structure::Guide>,
    /// Non-blank lines of the map's non-test files; a file too large for the map counts its
    /// newlines.
    pub locs: Option<&'a BTreeMap<String, u32>>,
    /// Every tracked path, for the files `files` (the map's) leaves out.
    pub tracked: Option<&'a BTreeSet<String>>,
}

/// `max_tasks` when the context leaves it 0.
pub const DEFAULT_MAX_TASKS: usize = 32;
/// The plan's estimated total (sum of modes) above which it is over budget: 8 hours.
pub const BUDGET_MINUTES: f64 = 480.0;
/// Scope coupling at or above which concurrent tasks are `CoupledScopes`.
pub const COUPLING_WARN: u32 = 40;
/// Estimate modes below this are `TooSmall`.
pub const TOO_SMALL_MINUTES: f64 = 5.0;
/// Estimate modes above this are `TooLarge`.
pub const TOO_LARGE_MINUTES: f64 = 120.0;
/// A planner's estimate mode more than this factor away from its calibrated prior (either way)
/// is `EstimateGap`.
pub const ESTIMATE_GAP_FACTOR: f64 = 2.0;

/// Every lint of spec 4, in plan order: a lint sits at its first key's task; plan-wide lints
/// (no task key) come last.
pub fn lint_plan(plan: &crate::plan::PlanFile, ctx: &LintContext<'_>) -> Vec<Lint> {
    lint_plan_frozen(plan, ctx, &[])
}

/// [`lint_plan`] once a scaffold has landed: `frozen` holds the paths it froze
/// (`ScaffoldPlan::frozen`), which no task may write (`FrozenFileInScope`).
pub fn lint_plan_frozen(plan: &PlanFile, ctx: &LintContext<'_>, frozen: &[String]) -> Vec<Lint> {
    let a = Analysis::new(plan);
    let coupling = a.coupling_degrees(ctx.churn);
    lint_analysis(plan, ctx, frozen, &a, &coupling)
}

pub(crate) fn lint_analysis(
    plan: &PlanFile,
    ctx: &LintContext<'_>,
    frozen: &[String],
    a: &Analysis<'_>,
    coupling: &[Vec<u32>],
) -> Vec<Lint> {
    let mut out = Out::default();
    for (i, t) in plan.tasks.iter().enumerate() {
        lint_criteria(i, t, &mut out);
        lint_size(i, t, ctx, &mut out);
        lint_estimate_gap(i, t, ctx, &mut out);
        lint_tier(i, t, &mut out);
    }
    lint_scope_miss(a, ctx, &mut out);
    structure::lint_structure(a, ctx, &mut out);
    lint_criterion_tests(a, ctx, &mut out);
    lint_unowned_tests(a, ctx, &mut out);
    lint_standalone_tests(plan, &mut out);
    lint_contracts(a, ctx, &mut out);
    lint_hot_files(a, ctx, &mut out);
    lint_coupling(a, coupling, &mut out);
    if ctx.check_fake_edges {
        lint_fake_edges(plan, a, coupling, &mut out);
    }
    lint_learned(a, ctx, &mut out);
    lint_protected(a, ctx, &mut out);
    lint_budget(plan, ctx, &mut out);
    lint_coverage(plan, &mut out);
    lint_interfaces(a, ctx, &mut out);
    lint_scaffold(plan, a, frozen, &mut out);
    out.finish()
}

pub(crate) fn lint_barrier(a: &Analysis<'_>, path: &RepoPath, is_contract: bool) -> Vec<Lint> {
    let mut out = Out::default();
    let one = [path.to_string()];
    if is_contract {
        lint_contracts(
            a,
            &LintContext {
                contracts: &one,
                ..LintContext::default()
            },
            &mut out,
        );
    } else {
        lint_hot_files(
            a,
            &LintContext {
                hot_files: &one,
                ..LintContext::default()
            },
            &mut out,
        );
    }
    out.finish()
}

fn lint_fake_edges(plan: &PlanFile, a: &Analysis<'_>, coupling: &[Vec<u32>], out: &mut Out) {
    let providers = Providers::new(plan);
    for (i, task) in a.tasks.iter().enumerate() {
        let consumes = task.consume_needs();
        for dep in &task.depends_on_keys {
            let Some(j) = position(a.tasks, dep) else {
                continue;
            };
            let shared_scope = a.scopes[i]
                .as_ref()
                .zip(a.scopes[j].as_ref())
                .is_some_and(|(left, right)| overlaps(left, right));
            let coupled = coupling[i][j] >= COUPLING_WARN;
            let consumes_output = consumes
                .iter()
                .any(|(signature, _)| providers.of(i, signature).contains(&j));
            if !(shared_scope || coupled || consumes_output) {
                out.push(i, LintCode::FakeEdge, Severity::Warn, vec![a.key(i), a.key(j)],
                    format!("task {} depends on {dep} without a shared scope, co-change or consumed output", task.key));
            }
        }
    }
}

/// Lints with their sort position (task index, `usize::MAX` for plan-wide).
#[derive(Default)]
struct Out(Vec<(usize, Lint)>);

impl Out {
    fn push(
        &mut self,
        pos: usize,
        code: LintCode,
        severity: Severity,
        keys: Vec<String>,
        m: String,
    ) {
        self.0.push((
            pos,
            Lint {
                code,
                severity,
                keys,
                message: m,
            },
        ));
    }

    fn finish(mut self) -> Vec<Lint> {
        self.0.sort_by_key(|(pos, _)| *pos);
        self.0.into_iter().map(|(_, l)| l).collect()
    }
}

/// The plan's dependency graph and parsed scopes (also read by `planscore`).
pub(crate) struct Analysis<'p> {
    tasks: &'p [PlannedTask],
    /// Transitive predecessors of each task (indices), excluding itself unless on a cycle.
    anc: Vec<BTreeSet<usize>>,
    pub(crate) scopes: Vec<Option<Scope>>,
}

impl<'p> Analysis<'p> {
    pub(crate) fn new(plan: &'p PlanFile) -> Self {
        let tasks = &plan.tasks[..];
        let mut first: BTreeMap<&str, usize> = BTreeMap::new();
        for (i, t) in tasks.iter().enumerate() {
            first.entry(t.key.as_str()).or_insert(i);
        }
        let direct: Vec<Vec<usize>> = tasks
            .iter()
            .map(|t| {
                t.depends_on_keys
                    .iter()
                    .filter_map(|d| first.get(d.as_str()).copied())
                    .collect()
            })
            .collect();
        let anc = (0..tasks.len())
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
            .collect();
        let scopes = tasks.iter().map(scope_of).collect();
        Analysis { tasks, anc, scopes }
    }

    fn key(&self, i: usize) -> String {
        self.tasks[i].key.clone()
    }

    pub(crate) fn concurrent(&self, i: usize, j: usize) -> bool {
        i != j && !self.anc[i].contains(&j) && !self.anc[j].contains(&i)
    }

    pub(crate) fn writes(&self, i: usize, path: &RepoPath) -> bool {
        self.scopes[i].as_ref().is_some_and(|s| s.matches(path))
    }

    /// Resolve each co-change path against the plan's scopes once per plan.
    pub(crate) fn coupling_degrees(
        &self,
        churn: Option<&crate::coupling::ChurnStats>,
    ) -> Vec<Vec<u32>> {
        let n = self.tasks.len();
        let mut degree = vec![vec![0; n]; n];
        let Some(churn) = churn.filter(|c| n > 1 && !c.pairs.is_empty()) else {
            return degree;
        };
        let mut owners = BTreeMap::new();
        for pair in &churn.pairs {
            for path in [&pair.a, &pair.b] {
                owners.entry(path).or_insert_with(|| {
                    to_repo_path(path).ok().map_or_else(Vec::new, |p| {
                        (0..n).filter(|&i| self.writes(i, &p)).collect()
                    })
                });
            }
            for &i in &owners[&pair.a] {
                for &j in &owners[&pair.b] {
                    degree[i][j] = degree[i][j].max(pair.degree);
                    degree[j][i] = degree[i][j];
                }
            }
        }
        degree
    }
}

/// The task's scope as `plan check` reads it (a read-only audit's empty scope included).
fn scope_of(t: &PlannedTask) -> Option<Scope> {
    if (t.workflow_id == "audit" || t.workflow_id == "audit_plan") && t.write_scope.is_empty() {
        return Scope::parse::<&str>(&[], false).ok();
    }
    check_scope(&t.write_scope, false).ok().map(|(_, s)| s)
}

/// A context entry read as a repo path; entries with whitespace are signatures, not files.
fn as_path(s: &str) -> Option<RepoPath> {
    if s.chars().any(char::is_whitespace) {
        return None;
    }
    to_repo_path(&s.replace('\\', "/")).ok()
}

/// A contract entry that is an exported name rather than a file or a signature.
fn is_export_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

/// A contract entry read as a repo path: neither a signature nor an export name.
fn contract_path(s: &str) -> Option<RepoPath> {
    if is_export_name(s) {
        return None;
    }
    as_path(s)
}

/// Words after which a signature names what it declares.
const DECL_WORDS: [&str; 16] = [
    "fn",
    "struct",
    "enum",
    "trait",
    "type",
    "union",
    "const",
    "static",
    "mod",
    "class",
    "interface",
    "function",
    "def",
    "func",
    "let",
    "var",
];

/// The name a signature declares (`pub fn f(x: u32)` declares `f`), when it has one.
fn declared_name(sig: &str) -> Option<&str> {
    let mut words = sig.split(|c: char| c.is_whitespace() || "(<:{;=".contains(c));
    words.find(|w| DECL_WORDS.contains(w))?;
    let next = words.find(|w| !w.is_empty())?;
    let end = next
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(next.len());
    Some(&next[..end]).filter(|n| !n.is_empty())
}

/// A signature with whitespace runs collapsed to one space, for exact comparison.
pub(crate) fn norm_sig(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn estimate_of(t: &PlannedTask, ctx: &LintContext<'_>) -> Option<f64> {
    let e = ctx
        .estimates
        .and_then(|m| m.get(&t.key).copied())
        .or_else(|| t.estimate())?;
    e.mode.is_finite().then_some(e.mode)
}

fn lint_estimate_gap(i: usize, t: &PlannedTask, ctx: &LintContext<'_>, out: &mut Out) {
    let (Some(own), Some(prior)) = (
        t.estimate(),
        ctx.priors.and_then(|m| m.get(&t.key).copied()),
    ) else {
        return;
    };
    let (a, b) = (own.mode, prior.mode);
    if !(a.is_finite() && b.is_finite() && a > 0.0 && b > 0.0) {
        return;
    }
    if a.max(b) > ESTIMATE_GAP_FACTOR * a.min(b) {
        out.push(
            i,
            LintCode::EstimateGap,
            Severity::Warn,
            vec![t.key.clone()],
            format!(
                "task {} is planned at {a:.0} min but this repo's history suggests {b:.0} min (over {ESTIMATE_GAP_FACTOR}x apart): revisit the estimate or the task's size",
                t.key
            ),
        );
    }
}

fn lint_criteria(i: usize, t: &PlannedTask, out: &mut Out) {
    let criteria = t.criteria.as_deref().unwrap_or_default();
    if criteria.is_empty() {
        out.push(
            i,
            LintCode::NoCriteria,
            Severity::Warn,
            vec![t.key.clone()],
            format!("task {} has no acceptance criteria", t.key),
        );
    }
    for c in criteria {
        let untested = c.test.as_deref().is_none_or(|s| s.trim().is_empty());
        if untested && c.manual != Some(true) {
            out.push(
                i,
                LintCode::CriterionWithoutTest,
                Severity::Error,
                vec![t.key.clone()],
                format!(
                    "criterion {} of task {} has no test and is not marked manual",
                    c.id, t.key
                ),
            );
        }
    }
}

fn lint_size(i: usize, t: &PlannedTask, ctx: &LintContext<'_>, out: &mut Out) {
    let Some(mode) = estimate_of(t, ctx) else {
        return;
    };
    let spinup = if ctx.spinup_min.is_finite() {
        ctx.spinup_min
    } else {
        0.0
    };
    let floor = TOO_SMALL_MINUTES.max(spinup);
    if mode < floor {
        let why = if floor > TOO_SMALL_MINUTES {
            format!("under the {floor:.1} min a session takes to start")
        } else {
            format!("under {TOO_SMALL_MINUTES}")
        };
        out.push(
            i,
            LintCode::TooSmall,
            Severity::Warn,
            vec![t.key.clone()],
            format!(
                "task {} is estimated at {mode} min ({why}): merge it into a neighbour",
                t.key
            ),
        );
    } else if mode > TOO_LARGE_MINUTES {
        out.push(
            i,
            LintCode::TooLarge,
            Severity::Warn,
            vec![t.key.clone()],
            format!(
                "task {} is estimated at {mode} min (over {TOO_LARGE_MINUTES}): split it",
                t.key
            ),
        );
    }
}

/// A task writing a contract file must be in wave 0 and precede every task that reads it. A
/// reader consumes a signature the writer produces, or writes under the contract's directory
/// (where its importers live); other writers of the same file are left to `plan check`.
fn lint_contracts(a: &Analysis<'_>, ctx: &LintContext<'_>, out: &mut Out) {
    let wave_nodes: Vec<WaveNode<'_>> = a
        .tasks
        .iter()
        .zip(&a.scopes)
        .map(|(t, s)| WaveNode {
            id: &t.key,
            deps: &t.depends_on_keys,
            scope: s.as_ref(),
        })
        .collect();
    let waves = plan_waves(&wave_nodes);
    let wave0: Vec<&str> = waves
        .first()
        .map(|w| w.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let produces: Vec<BTreeSet<String>> = a
        .tasks
        .iter()
        .map(|t| t.interfaces().1.iter().map(|s| norm_sig(s)).collect())
        .collect();
    let consumes: Vec<BTreeSet<String>> = a
        .tasks
        .iter()
        .map(|t| t.interfaces().0.iter().map(|s| norm_sig(s)).collect())
        .collect();
    for contract in ctx.contracts {
        let Some(path) = contract_path(contract) else {
            continue;
        };
        let dir_scope = path
            .as_str()
            .rsplit_once('/')
            .and_then(|(dir, _)| Scope::parse(&[format!("{dir}/**")], false).ok());
        let writers: Vec<usize> = (0..a.tasks.len()).filter(|&i| a.writes(i, &path)).collect();
        for &w in &writers {
            let late = !wave0.contains(&a.tasks[w].key.as_str());
            let unordered: Vec<usize> = (0..a.tasks.len())
                .filter(|r| !writers.contains(r) && !a.anc[*r].contains(&w))
                .filter(|&r| {
                    !produces[w].is_disjoint(&consumes[r])
                        || match (&dir_scope, &a.scopes[r]) {
                            (Some(d), Some(s)) => overlaps(d, s),
                            _ => false,
                        }
                })
                .collect();
            if !late && unordered.is_empty() {
                continue;
            }
            let mut why = Vec::new();
            if late {
                why.push("is not in wave 0".to_owned());
            }
            if !unordered.is_empty() {
                let names: Vec<String> = unordered.iter().map(|&r| a.key(r)).collect();
                why.push(format!("does not precede {}", names.join(", ")));
            }
            let mut keys = vec![a.key(w)];
            keys.extend(unordered.iter().map(|&r| a.key(r)));
            out.push(
                w,
                LintCode::ContractsNotFirst,
                Severity::Error,
                keys,
                format!(
                    "task {} writes contract {} but {}",
                    a.tasks[w].key,
                    path,
                    why.join(" and ")
                ),
            );
        }
    }
}

/// Two concurrent tasks writing the same hot file; one lint per pair, naming every shared file.
fn lint_hot_files(a: &Analysis<'_>, ctx: &LintContext<'_>, out: &mut Out) {
    let mut pairs: BTreeMap<(usize, usize), Vec<String>> = BTreeMap::new();
    for hot in ctx.hot_files {
        let Some(path) = as_path(hot) else { continue };
        let writers: Vec<usize> = (0..a.tasks.len()).filter(|&i| a.writes(i, &path)).collect();
        for (x, &i) in writers.iter().enumerate() {
            for &j in &writers[x + 1..] {
                if a.concurrent(i, j) {
                    pairs.entry((i, j)).or_default().push(path.to_string());
                }
            }
        }
    }
    for ((i, j), files) in pairs {
        out.push(
            i,
            LintCode::HotFile,
            Severity::Error,
            vec![a.key(i), a.key(j)],
            format!(
                "tasks {} and {} both write hot file {} with no dependency between them",
                a.tasks[i].key,
                a.tasks[j].key,
                files.join(", ")
            ),
        );
    }
}

/// Concurrent tasks whose scopes change together (`crate::coupling::scope_coupling`, the same
/// measure `plan route` and the optimizer use).
fn lint_coupling(a: &Analysis<'_>, coupling: &[Vec<u32>], out: &mut Out) {
    for (i, degrees) in coupling.iter().enumerate() {
        for (j, &degree) in degrees.iter().enumerate().skip(i + 1) {
            if degree >= COUPLING_WARN && a.concurrent(i, j) {
                out.push(
                    i,
                    LintCode::CoupledScopes,
                    Severity::Warn,
                    vec![a.key(i), a.key(j)],
                    format!(
                        "tasks {} and {} run concurrently on scopes that change together (coupling {degree}): add a dependency or merge them",
                        a.tasks[i].key, a.tasks[j].key
                    ),
                );
            }
        }
    }
}

/// Learned pairs per task, at most this many.
const MAX_LEARNED_PER_TASK: usize = 3;

/// `LearnedPair`: a task whose scope has a path that past runs needed another with (a scope
/// miss, or files that change together), and lacks that one, unless another task of the plan
/// writes it.
fn lint_learned(a: &Analysis<'_>, ctx: &LintContext<'_>, out: &mut Out) {
    let Some(l) = ctx.learned.filter(|l| !l.pairs.is_empty()) else {
        return;
    };
    for (i, t) in a.tasks.iter().enumerate() {
        let hits = crate::learned::suggestions(l, &t.write_scope, false);
        let mut n = 0;
        for p in hits {
            let elsewhere = a.tasks.iter().enumerate().any(|(j, o)| {
                j != i && crate::learned::scope_has(&o.write_scope, &p.needed, false)
            });
            if elsewhere {
                continue;
            }
            if n == MAX_LEARNED_PER_TASK {
                break;
            }
            n += 1;
            let why = match p.source {
                crate::learned::PairSource::ScopeMiss => format!(
                    "a task touching it needed {} {} time(s) and lacked it",
                    p.needed, p.weight
                ),
                crate::learned::PairSource::CoChange => format!(
                    "it changes together with {} in git (coupling {})",
                    p.needed, p.weight
                ),
            };
            out.push(
                i,
                LintCode::LearnedPair,
                Severity::Warn,
                vec![a.key(i)],
                format!(
                    "task {} writes {} but not {}: {why}; add {} to its writeScope if it will need it",
                    t.key, p.when, p.needed, p.needed
                ),
            );
        }
    }
}

/// Directories Claude Code protects: an edit inside asks a person, and a background worker has
/// none to ask (code.claude.com/docs/en/permission-modes, "Protected paths").
const PROTECTED_DIRS: &[&str] = &[
    ".git",
    ".vscode",
    ".idea",
    ".husky",
    ".cargo",
    ".devcontainer",
    ".yarn",
    ".mvn",
    ".claude",
];
/// Files Claude Code protects anywhere, lowercase. `skill.md` is not in its documented list, but
/// workers' edits to it were refused in real runs.
const PROTECTED_FILES: &[&str] = &[
    "skill.md",
    ".gitconfig",
    ".gitmodules",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_aliases",
    ".bash_logout",
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".zlogin",
    ".zlogout",
    ".profile",
    ".envrc",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pnp.cjs",
    ".pnp.loader.mjs",
    ".pnpmfile.cjs",
    "bunfig.toml",
    ".bunfig.toml",
    ".bazelrc",
    ".bazelversion",
    ".bazeliskrc",
    ".pre-commit-config.yaml",
    "lefthook.yml",
    "lefthook.yaml",
    ".lefthook.yml",
    ".lefthook.yaml",
    "gradle-wrapper.properties",
    "maven-wrapper.properties",
    ".devcontainer.json",
    ".ripgreprc",
    "pyrightconfig.json",
    ".mcp.json",
    ".claude.json",
];

/// Whether `entry` (a path, or a glob that spells the protected part out) names a protected path.
fn names_protected(entry: &str) -> bool {
    let entry = entry.to_ascii_lowercase();
    let parts: Vec<&str> = entry.split('/').collect();
    let dir = parts.iter().enumerate().any(|(i, p)| {
        let next = parts.get(i + 1).copied();
        match *p {
            // Claude Code's own exceptions.
            ".claude" => !matches!(next, Some("worktrees" | "agent-memory")),
            ".config" => next == Some("git"),
            p => PROTECTED_DIRS.contains(&p),
        }
    });
    dir || parts.last().is_some_and(|f| PROTECTED_FILES.contains(f))
}

/// `WorkerProtected`: a scope entry that names a protected path, or a glob whose existing files
/// are all protected. A wider glob that merely includes one is left alone: the task may not need it.
fn lint_protected(a: &Analysis<'_>, ctx: &LintContext<'_>, out: &mut Out) {
    let only_protected = |entry: &str| {
        let Ok(scope) = Scope::parse(&[entry], false) else {
            return false;
        };
        let mut files = ctx
            .files
            .unwrap_or_default()
            .iter()
            .filter(|f| to_repo_path(f).is_ok_and(|p| scope.matches(&p)))
            .peekable();
        files.peek().is_some() && files.all(|f| names_protected(f))
    };
    for (i, t) in a.tasks.iter().enumerate() {
        let hits: Vec<&str> = t
            .write_scope
            .iter()
            .map(String::as_str)
            .filter(|e| names_protected(e) || only_protected(e))
            .collect();
        if hits.is_empty() {
            continue;
        }
        out.push(
            i,
            LintCode::WorkerProtected,
            Severity::Warn,
            vec![a.key(i)],
            format!(
                "task {} writes {}: Claude Code refuses background workers' edits there, so the task would block; leave that part out and make the edit yourself in an interactive session",
                t.key,
                hits.join(", ")
            ),
        );
    }
}

fn lint_budget(plan: &PlanFile, ctx: &LintContext<'_>, out: &mut Out) {
    let max = if ctx.max_tasks == 0 {
        DEFAULT_MAX_TASKS
    } else {
        ctx.max_tasks
    };
    let n = plan.tasks.len();
    if n > max {
        out.push(
            usize::MAX,
            LintCode::OverBudget,
            Severity::Warn,
            Vec::new(),
            format!("the plan has {n} tasks, over the budget of {max}: defer or merge some"),
        );
    }
    let total: f64 = plan.tasks.iter().filter_map(|t| estimate_of(t, ctx)).sum();
    if total > BUDGET_MINUTES {
        out.push(
            usize::MAX,
            LintCode::OverBudget,
            Severity::Warn,
            Vec::new(),
            format!(
                "the plan is estimated at {total} min, over the budget of {BUDGET_MINUTES} min: defer part of it to a sub-plan"
            ),
        );
    }
}

fn lint_coverage(plan: &PlanFile, out: &mut Out) {
    let Some(reqs) = plan.requirements.as_deref().filter(|r| !r.is_empty()) else {
        return;
    };
    let ids: BTreeSet<&str> = reqs.iter().map(|r| r.id.as_str()).collect();
    let mut covered: BTreeSet<String> = BTreeSet::new();
    for (i, t) in plan.tasks.iter().enumerate() {
        let covers = t.covers();
        if !covers.iter().any(|c| ids.contains(c.as_str())) {
            out.push(
                i,
                LintCode::Orphan,
                Severity::Warn,
                vec![t.key.clone()],
                format!("task {} covers no requirement", t.key),
            );
        }
        covered.extend(covers);
    }
    for r in reqs {
        if !covered.contains(&r.id) {
            out.push(
                usize::MAX,
                LintCode::Uncovered,
                Severity::Error,
                Vec::new(),
                format!("requirement {} is covered by no task", r.id),
            );
        }
    }
}

/// A dependent task should say what it consumes; every consumed signature must come from a
/// transitive predecessor's `produces` or be a contract already in the tree (an exact signature,
/// or an exported name the signature declares).
fn lint_interfaces(a: &Analysis<'_>, ctx: &LintContext<'_>, out: &mut Out) {
    let contracts: BTreeSet<String> = ctx.contracts.iter().map(|c| norm_sig(c)).collect();
    let exported: BTreeSet<&str> = ctx
        .contracts
        .iter()
        .map(|c| c.as_str())
        .filter(|c| is_export_name(c))
        .collect();
    let produces: Vec<BTreeSet<String>> = a
        .tasks
        .iter()
        .map(|t| t.interfaces().1.iter().map(|s| norm_sig(s)).collect())
        .collect();
    for (i, t) in a.tasks.iter().enumerate() {
        if !t.depends_on_keys.is_empty() && !t.extra.contains_key("interfaces") {
            out.push(
                i,
                LintCode::MissingInterfaces,
                Severity::Warn,
                vec![t.key.clone()],
                format!(
                    "task {} depends on other tasks but declares no interfaces (consumes/produces)",
                    t.key
                ),
            );
        }
        for sig in t.interfaces().0 {
            let sig = norm_sig(&sig);
            if sig.is_empty()
                || contracts.contains(&sig)
                || declared_name(&sig).is_some_and(|n| exported.contains(n))
                || a.anc[i].iter().any(|&p| produces[p].contains(&sig))
            {
                continue;
            }
            let others: Vec<usize> = (0..a.tasks.len())
                .filter(|&p| p != i && produces[p].contains(&sig))
                .collect();
            let mut keys = vec![t.key.clone()];
            let message = if others.is_empty() {
                format!(
                    "task {} consumes `{sig}`, which no predecessor produces and no contract provides",
                    t.key
                )
            } else {
                let names: Vec<String> = others.iter().map(|&p| a.key(p)).collect();
                keys.extend(names.iter().cloned());
                format!(
                    "task {} consumes `{sig}`, produced by {} which it does not depend on",
                    t.key,
                    names.join(", ")
                )
            };
            out.push(
                i,
                LintCode::InterfaceMismatch,
                Severity::Error,
                keys,
                message,
            );
        }
    }
}

/// The tiers a task may name (`plan check` validates the value).
const TIERS: &str = "local, cheap, standard or frontier";

fn lint_tier(i: usize, t: &PlannedTask, out: &mut Out) {
    if !t.extra.contains_key("tier") {
        out.push(
            i,
            LintCode::TierMissing,
            Severity::Warn,
            vec![t.key.clone()],
            format!(
                "task {} has no tier: set one ({TIERS}) so the runner picks its model deliberately",
                t.key
            ),
        );
    }
}

/// A scope entry that names one file in this repo: no glob metacharacter, no `repo:` prefix,
/// not a directory; `\` read as `/` and a leading `./` dropped.
pub(crate) fn literal_path(glob: &str) -> Option<String> {
    let g = glob.replace('\\', "/");
    if g.contains(['*', '?', '[', '{', ':']) || g.ends_with('/') {
        return None;
    }
    let mut s = g.as_str();
    while let Some(r) = s.strip_prefix("./") {
        s = r;
    }
    to_repo_path(s).ok().map(|p| p.as_str().to_owned())
}

fn dirname(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(d, _)| d)
}

fn basename(p: &str) -> &str {
    p.rsplit_once('/').map_or(p, |(_, b)| b)
}

/// The files that can declare Rust module file `path` (`mod x;`), most likely first; `None`
/// for a crate root (`lib.rs`, `main.rs`, `build.rs`, `src/bin/*`), a file outside a `src`
/// directory (integration tests, examples) or a non-Rust file.
pub fn wiring_candidates(path: &str) -> Option<Vec<String>> {
    let name = basename(path);
    if !name.ends_with(".rs") || matches!(name, "lib.rs" | "main.rs" | "build.rs") {
        return None;
    }
    let dir = dirname(path);
    let segs: Vec<&str> = dir.split('/').collect();
    let src = segs.iter().rposition(|s| *s == "src")?;
    if segs.get(src + 1) == Some(&"bin") {
        return None;
    }
    // The directory whose module file declares this one.
    let decl = if name == "mod.rs" {
        if src + 1 >= segs.len() {
            return None;
        }
        dirname(dir)
    } else {
        dir
    };
    let mut out: Vec<String> = Vec::new();
    let join = |d: &str, f: &str| {
        if d.is_empty() {
            f.to_owned()
        } else {
            format!("{d}/{f}")
        }
    };
    if basename(decl) == "src" {
        out.push(join(decl, "lib.rs"));
        out.push(join(decl, "main.rs"));
    } else {
        out.push(join(decl, "mod.rs"));
        out.push(format!("{decl}.rs"));
    }
    Some(out)
}

/// A new file (a literal scope path the map does not list) needs its declaring module file in
/// some task's scope; a new `mod.rs` in turn needs its parent's, so nested new modules are
/// checked level by level. Needs the map's file list.
fn lint_scope_miss(a: &Analysis<'_>, ctx: &LintContext<'_>, out: &mut Out) {
    let Some(files) = ctx.files else { return };
    let known: BTreeSet<&str> = files.iter().map(String::as_str).collect();
    let written = |p: &str| {
        to_repo_path(p)
            .ok()
            .is_some_and(|rp| (0..a.tasks.len()).any(|j| a.writes(j, &rp)))
    };
    let mut seen: BTreeSet<(usize, String)> = BTreeSet::new();
    for (i, t) in a.tasks.iter().enumerate() {
        for g in &t.write_scope {
            let Some(p) = literal_path(g) else { continue };
            if known.contains(p.as_str()) {
                continue;
            }
            let Some(cands) = wiring_candidates(&p) else {
                continue;
            };
            if cands.iter().any(|c| written(c)) {
                continue;
            }
            let wiring = cands
                .iter()
                .find(|c| known.contains(c.as_str()))
                .unwrap_or(&cands[0])
                .clone();
            if !seen.insert((i, wiring.clone())) {
                continue;
            }
            out.push(
                i,
                LintCode::ScopeMiss,
                Severity::Error,
                vec![t.key.clone()],
                format!(
                    "task {} adds {p}, but no task's scope writes {wiring}, which must declare it: add {wiring} to a scope",
                    t.key
                ),
            );
        }
    }
}

/// A test directory or test file name by language convention (as the architecture map tells
/// tests from sources); works on globs too (`crates/x/tests/**`).
pub fn is_test_path(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let mut segs: Vec<&str> = path.split('/').collect();
    let name = segs.pop().unwrap_or_default();
    if segs.iter().any(|s| {
        matches!(
            *s,
            "tests" | "test" | "__tests__" | "__mocks__" | "testdata" | "fixtures" | "e2e"
        )
    }) {
        return true;
    }
    name.ends_with("_test.go")
        || name.contains(".test.")
        || name.contains(".spec.")
        || (name.starts_with("test_") && name.ends_with(".py"))
        || name.ends_with("_test.py")
        || name == "conftest.py"
        || matches!(name, "tests.rs" | "test.rs")
        || name.ends_with("_tests.rs")
        || name.ends_with("_test.rs")
}

/// The test files a criterion's command runs, as groups of alternatives: a test-looking path
/// token (`tests/x.rs`, `tests/test_x.py::case`), or `--test NAME` resolved against the
/// map's files (`.../tests/NAME.rs`; several crates may have one, so any of them will do).
fn criterion_test_files(cmd: &str, files: Option<&[String]>) -> Vec<Vec<String>> {
    let tokens: Vec<&str> = cmd
        .split_whitespace()
        .map(|t| t.trim_matches(|c| c == '"' || c == '\''))
        .collect();
    let mut out = Vec::new();
    for (k, tok) in tokens.iter().enumerate() {
        if *tok == "--test" {
            let (Some(name), Some(files)) = (tokens.get(k + 1), files) else {
                continue;
            };
            let want = format!("tests/{name}.rs");
            let hits: Vec<String> = files
                .iter()
                .filter(|f| *f == &want || f.ends_with(&format!("/{want}")))
                .cloned()
                .collect();
            if !hits.is_empty() {
                out.push(hits);
            }
            continue;
        }
        if tok.starts_with('-') {
            continue;
        }
        let file = tok.split("::").next().unwrap_or_default();
        let file = match file.rsplit_once(':') {
            Some((f, line)) if line.chars().all(|c| c.is_ascii_digit()) => f,
            _ => file,
        };
        let file = file.replace('\\', "/");
        if !file.contains('/') || !basename(&file).contains('.') || !is_test_path(&file) {
            continue;
        }
        if let Some(p) = literal_path(&file) {
            out.push(vec![p]);
        }
    }
    out
}

fn lint_criterion_tests(a: &Analysis<'_>, ctx: &LintContext<'_>, out: &mut Out) {
    for (i, t) in a.tasks.iter().enumerate() {
        if a.scopes[i].is_none() {
            continue;
        }
        for c in t.criteria.iter().flatten() {
            let Some(cmd) = c.test.as_deref() else {
                continue;
            };
            for group in criterion_test_files(cmd, ctx.files) {
                let inside = group
                    .iter()
                    .filter_map(|f| to_repo_path(f).ok())
                    .any(|p| a.writes(i, &p));
                if inside {
                    continue;
                }
                out.push(
                    i,
                    LintCode::CriterionTestOutOfScope,
                    Severity::Warn,
                    vec![t.key.clone()],
                    format!(
                        "criterion {} of task {} runs {}, which is outside the task's scope: add the test file to the scope",
                        c.id,
                        t.key,
                        group.join(" or ")
                    ),
                );
            }
        }
    }
}

/// How many file names a lint message lists before "and N more".
const LIST_MAX: usize = 5;

fn listed(names: &[String]) -> String {
    if names.len() <= LIST_MAX {
        return names.join(", ");
    }
    format!(
        "{} and {} more",
        names[..LIST_MAX].join(", "),
        names.len() - LIST_MAX
    )
}

/// The tests the map links to a task's source files must be in some task's scope, or the
/// change lands with tests nobody may update.
fn lint_unowned_tests(a: &Analysis<'_>, ctx: &LintContext<'_>, out: &mut Out) {
    let Some(links) = ctx.tests_for else { return };
    let owned = |p: &RepoPath| (0..a.tasks.len()).any(|j| a.writes(j, p));
    for (i, t) in a.tasks.iter().enumerate() {
        let mut unowned: BTreeSet<String> = BTreeSet::new();
        for (src, tests) in links {
            let Ok(sp) = to_repo_path(src) else { continue };
            if !a.writes(i, &sp) {
                continue;
            }
            for test in tests {
                if let Ok(tp) = to_repo_path(test)
                    && !owned(&tp)
                {
                    unowned.insert(test.clone());
                }
            }
        }
        if unowned.is_empty() {
            continue;
        }
        let names: Vec<String> = unowned.into_iter().collect();
        out.push(
            i,
            LintCode::UnownedTests,
            Severity::Warn,
            vec![t.key.clone()],
            format!(
                "task {} changes sources whose tests ({}) are in no task's scope: add them to its scope",
                t.key,
                listed(&names)
            ),
        );
    }
}

/// Every task's scope is tests only.
fn tests_only(t: &PlannedTask) -> bool {
    !t.write_scope.is_empty() && t.write_scope.iter().all(|g| is_test_path(g))
}

/// A request about tests themselves (`add tests for`, `raise coverage`): tests-only tasks are
/// the point there.
fn test_focused(request: Option<&str>) -> bool {
    request.is_some_and(|r| {
        r.split(|c: char| !c.is_alphanumeric())
            .map(str::to_lowercase)
            .any(|w| w.starts_with("test") || w == "coverage")
    })
}

/// Shared fixtures and helpers other tests build on.
fn writes_fixtures(t: &PlannedTask) -> bool {
    t.write_scope.iter().any(|g| {
        let g = g.replace('\\', "/");
        g.split('/').any(|s| {
            matches!(
                s,
                "fixtures" | "testdata" | "common" | "support" | "helpers" | "conftest.py"
            )
        })
    })
}

fn integration_step(t: &PlannedTask) -> bool {
    let words = format!("{} {}", t.key, t.title).to_lowercase();
    words.contains("integration")
        || words.contains("e2e")
        || words.contains("end-to-end")
        || t.write_scope.iter().any(|g| {
            g.replace('\\', "/")
                .split('/')
                .any(|s| s == "e2e" || s == "integration")
        })
}

/// `(tests task, its one dependency)` for every tests-only task that should be folded into
/// the task it follows: its scope is tests only and it depends on exactly one other task of the
/// plan. Kept apart: plans whose request is about tests, tasks that write shared fixtures or
/// that other tasks depend on, the last integration step of the plan, deferred and audit tasks.
/// Indices into `plan.tasks`; a dependency resolves to the first task with the key.
pub fn standalone_tests_steps(plan: &PlanFile) -> Vec<(usize, usize)> {
    if test_focused(plan.request.as_deref()) {
        return Vec::new();
    }
    let tasks = &plan.tasks;
    let pos = |k: &str| tasks.iter().position(|t| t.key == k);
    let audit = |t: &PlannedTask| t.workflow_id == "audit" || t.workflow_id == "audit_plan";
    let last_integration = tasks
        .iter()
        .rposition(|t| tests_only(t) && integration_step(t));
    let mut out = Vec::new();
    for (i, t) in tasks.iter().enumerate() {
        if !tests_only(t) || t.deferred() || audit(t) || writes_fixtures(t) {
            continue;
        }
        if last_integration == Some(i) {
            continue;
        }
        let [dep] = &t.depends_on_keys[..] else {
            continue;
        };
        let Some(d) = pos(dep) else { continue };
        if d == i || pos(&t.key) != Some(i) || tasks[d].deferred() || audit(&tasks[d]) {
            continue;
        }
        let depended = tasks.iter().any(|o| o.depends_on_keys.contains(&t.key));
        if depended {
            continue;
        }
        out.push((i, d));
    }
    out
}

fn lint_standalone_tests(plan: &PlanFile, out: &mut Out) {
    for (i, d) in standalone_tests_steps(plan) {
        let (t, dep) = (&plan.tasks[i].key, &plan.tasks[d].key);
        out.push(
            i,
            LintCode::StandaloneTestsStep,
            Severity::Warn,
            vec![t.clone(), dep.clone()],
            format!(
                "task {t} only writes tests and follows only {dep}: fold it into {dep} so the tests land with the code (plan repair does this)"
            ),
        );
    }
}

// ---- Scaffold mode -------------------------------------------------------------------------

/// Scope entries a wave-0 wiring task (or a folded foundation chain) may have.
pub const SCAFFOLD_MAX_SCOPE: usize = 8;
/// Criteria a wave-0 wiring task (or a folded foundation chain) may have.
pub const SCAFFOLD_MAX_CRITERIA: usize = 6;
/// Direct dependents from which a task may be a `HighFanoutHelper`.
pub const FANOUT_MIN_DEPENDENTS: usize = 3;
/// Share of the plan's tasks depending on a task directly from which it is a
/// `HighFanoutHelper`.
pub const FANOUT_SHARE: f64 = 0.6;

/// A plan is in scaffold mode when some task has `interfaces.spec` entries: the scaffold stubs
/// them before any task runs.
pub fn scaffold_mode(plan: &PlanFile) -> bool {
    plan.tasks.iter().any(|t| !t.interface_spec().is_empty())
}

/// One `interfaces.spec` entry: the task declaring it, and the key of the task that owns it (its
/// `implementer`, else the declaring task).
struct Stub {
    task: usize,
    spec: InterfaceSpec,
    owner: String,
}

fn stubs(plan: &PlanFile) -> Vec<Stub> {
    let mut out = Vec::new();
    for (i, t) in plan.tasks.iter().enumerate() {
        for spec in t.interface_spec() {
            let owner = spec.implementer.clone().unwrap_or_else(|| t.key.clone());
            out.push(Stub {
                task: i,
                spec,
                owner,
            });
        }
    }
    out
}

fn kind_tag(k: SpecKind) -> &'static str {
    match k {
        SpecKind::Fn => "fn",
        SpecKind::Type => "type",
        SpecKind::Trait => "trait",
        SpecKind::CliCommand => "cliCommand",
        SpecKind::HttpRoute => "httpRoute",
    }
}

fn position(tasks: &[PlannedTask], key: &str) -> Option<usize> {
    tasks.iter().position(|t| t.key == key)
}

/// The plan's waves as task indices (a key resolves to its first task).
fn waves_idx(tasks: &[PlannedTask], scopes: &[Option<Scope>]) -> Vec<Vec<usize>> {
    let nodes: Vec<WaveNode<'_>> = tasks
        .iter()
        .zip(scopes)
        .map(|(t, s)| WaveNode {
            id: &t.key,
            deps: &t.depends_on_keys,
            scope: s.as_ref(),
        })
        .collect();
    plan_waves(&nodes)
        .iter()
        .map(|w| w.iter().filter_map(|k| position(tasks, k)).collect())
        .collect()
}

/// How many other tasks depend on each task directly.
fn dependents(tasks: &[PlannedTask]) -> Vec<usize> {
    let mut n = vec![0; tasks.len()];
    for (j, t) in tasks.iter().enumerate() {
        let deps: BTreeSet<usize> = t
            .depends_on_keys
            .iter()
            .filter_map(|d| position(tasks, d))
            .filter(|&d| d != j)
            .collect();
        for d in deps {
            n[d] += 1;
        }
    }
    n
}

fn chains_in(tasks: &[PlannedTask], waves: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    let mut run: Vec<usize> = Vec::new();
    for w in waves {
        let single = match w[..] {
            [i] => Some(i),
            _ => None,
        };
        match single {
            Some(i)
                if run
                    .last()
                    .is_some_and(|&p| tasks[i].depends_on_keys.contains(&tasks[p].key)) =>
            {
                run.push(i);
            }
            _ => {
                if run.len() >= 2 {
                    out.push(std::mem::take(&mut run));
                }
                run.clear();
                run.extend(single);
            }
        }
    }
    if run.len() >= 2 {
        out.push(run);
    }
    out
}

/// The plan as its board runs once the scaffold landed: without the compile-only edges.
fn after_scaffold(plan: &PlanFile) -> PlanFile {
    let mut out = plan.clone();
    for (t, d) in compile_only_edges(plan, false) {
        let dep = plan.tasks[d].key.clone();
        out.tasks[t].depends_on_keys.retain(|k| *k != dep);
    }
    out
}

/// The plan's foundation chains: maximal runs of consecutive one-task waves where each task
/// depends directly on the one before. Task indices, in wave order.
pub fn foundation_chains(plan: &PlanFile) -> Vec<Vec<usize>> {
    let plan = &after_scaffold(plan);
    let scopes: Vec<Option<Scope>> = plan.tasks.iter().map(scope_of).collect();
    chains_in(&plan.tasks, &waves_idx(&plan.tasks, &scopes))
}

/// Whether the tasks merged into one stay within the scaffold caps (distinct scope entries,
/// criteria).
pub fn within_scaffold_caps(plan: &PlanFile, idx: &[usize]) -> bool {
    let scope: BTreeSet<&str> = idx
        .iter()
        .flat_map(|&i| plan.tasks[i].write_scope.iter().map(String::as_str))
        .collect();
    let criteria: usize = idx
        .iter()
        .map(|&i| plan.tasks[i].criteria.as_ref().map_or(0, Vec::len))
        .sum();
    scope.len() <= SCAFFOLD_MAX_SCOPE && criteria <= SCAFFOLD_MAX_CRITERIA
}

/// What each task provides: the names of the stubs it owns and of the signatures it produces,
/// and those signatures (whitespace-normalized).
struct Providers {
    names: Vec<BTreeSet<String>>,
    sigs: Vec<BTreeSet<String>>,
}

impl Providers {
    fn new(plan: &PlanFile) -> Self {
        let mut out = Self::stubbed(plan);
        for (i, t) in plan.tasks.iter().enumerate() {
            for p in t.interfaces().1 {
                let p = norm_sig(&p);
                if let Some(name) = declared_name(&p) {
                    out.names[i].insert(name.to_owned());
                }
                out.sigs[i].insert(p);
            }
        }
        out
    }

    /// Only what the scaffold stubs: the `interfaces.spec` entries, by owner.
    fn stubbed(plan: &PlanFile) -> Self {
        let n = plan.tasks.len();
        let mut names = vec![BTreeSet::new(); n];
        let mut sigs = vec![BTreeSet::new(); n];
        for s in stubs(plan) {
            let Some(o) = position(&plan.tasks, &s.owner) else {
                continue;
            };
            names[o].insert(s.spec.name.clone());
            if let Some(sig) = &s.spec.sig {
                sigs[o].insert(norm_sig(sig));
            }
        }
        Providers { names, sigs }
    }

    /// The tasks other than `consumer` that provide `consume`.
    fn of(&self, consumer: usize, consume: &str) -> Vec<usize> {
        let c = norm_sig(consume);
        let name = declared_name(&c);
        (0..self.names.len())
            .filter(|&p| p != consumer)
            .filter(|&p| {
                self.sigs[p].contains(&c) || name.is_some_and(|n| self.names[p].contains(n))
            })
            .collect()
    }
}

/// Whether one of the task's criteria (its test command or its text) names one of `names`.
fn criterion_calls(t: &PlannedTask, names: &BTreeSet<String>) -> bool {
    t.criteria.iter().flatten().any(|c| {
        c.test
            .iter()
            .chain(std::iter::once(&c.text))
            .flat_map(|s| s.split(|ch: char| !(ch.is_alphanumeric() || ch == '_')))
            .any(|w| !w.is_empty() && names.contains(w))
    })
}

/// `(consumer, producer, consume)` for every consume that is not `needs: behavior` although a
/// criterion of the consumer calls a stub the producer owns.
pub fn behavior_deps_missing(plan: &PlanFile) -> Vec<(usize, usize, String)> {
    let prov = Providers::new(plan);
    let mut out = Vec::new();
    for (i, t) in plan.tasks.iter().enumerate() {
        for (c, needs) in t.consume_needs() {
            if needs == Needs::Behavior {
                continue;
            }
            for p in prov.of(i, &c) {
                if criterion_calls(t, &prov.names[p]) {
                    out.push((i, p, c.clone()));
                }
            }
        }
    }
    out
}

/// Whether the scaffold writes an item for `s` that `consume` compiles against: an entry in a
/// Rust or Go file, a type, trait or implemented signature, with the consumed name or signature.
fn stub_covers(s: &Stub, consume: &str) -> bool {
    let written = match s.spec.kind {
        SpecKind::Type | SpecKind::Trait => true,
        SpecKind::Fn => s.spec.sig.is_some() && s.spec.implementer.is_some(),
        SpecKind::CliCommand | SpecKind::HttpRoute => false,
    };
    let in_stub_language = s
        .spec
        .at
        .as_deref()
        .is_some_and(|at| at.ends_with(".rs") || at.ends_with(".go"));
    let c = norm_sig(consume);
    written
        && in_stub_language
        && (declared_name(&c) == Some(s.spec.name.as_str())
            || c == s.spec.name
            || s.spec.sig.as_deref().is_some_and(|sig| norm_sig(sig) == c))
}

/// `(task, dependency)` edges that exist only for `needs: compile` consumes, which the scaffold's
/// stubs satisfy: the task consumes something the dependency provides, every such consume needs
/// only compile and has a stub the dependency owns, no criterion of the task calls the
/// dependency's stubs, and the two scopes do not overlap (an overlap is ordered for its own
/// sake). The edges stay in the plan: they come off a board only once its scaffold has landed.
pub fn compile_only_edges(plan: &PlanFile, fold_case: bool) -> Vec<(usize, usize)> {
    let tasks = &plan.tasks;
    let prov = Providers::new(plan);
    let all_stubs = stubs(plan);
    let scopes: Vec<Option<Scope>> = tasks
        .iter()
        .map(|t| check_scope(&t.write_scope, fold_case).ok().map(|(_, s)| s))
        .collect();
    let mut out = Vec::new();
    for (i, t) in tasks.iter().enumerate() {
        let needs = t.consume_needs();
        for dk in &t.depends_on_keys {
            let Some(d) = position(tasks, dk).filter(|&d| d != i) else {
                continue;
            };
            let from_d: Vec<&(String, Needs)> = needs
                .iter()
                .filter(|(c, _)| prov.of(i, c).contains(&d))
                .collect();
            let unstubbed = from_d.iter().any(|(c, n)| {
                *n == Needs::Behavior
                    || !all_stubs
                        .iter()
                        .any(|s| s.owner == tasks[d].key && stub_covers(s, c))
            });
            if from_d.is_empty() || unstubbed || criterion_calls(t, &prov.names[d]) {
                continue;
            }
            if let (Some(x), Some(y)) = (&scopes[i], &scopes[d])
                && !overlaps(x, y)
            {
                out.push((i, d));
            }
        }
    }
    out
}

/// A scope entry naming a module file a new Rust file is declared in.
fn writes_module_file(t: &PlannedTask) -> bool {
    t.write_scope.iter().any(|g| {
        literal_path(g).is_some_and(|p| matches!(basename(&p), "lib.rs" | "main.rs" | "mod.rs"))
    })
}

fn lint_frozen(a: &Analysis<'_>, frozen: &[String], out: &mut Out) {
    for (i, t) in a.tasks.iter().enumerate() {
        let hits: Vec<String> = frozen
            .iter()
            .filter(|f| as_path(f).is_some_and(|p| a.writes(i, &p)))
            .cloned()
            .collect();
        if hits.is_empty() {
            continue;
        }
        out.push(
            i,
            LintCode::FrozenFileInScope,
            Severity::Error,
            vec![t.key.clone()],
            format!(
                "task {} writes {}, frozen by the scaffold: take it out of the scope",
                t.key,
                listed(&hits)
            ),
        );
    }
}

fn lint_stubs(plan: &PlanFile, a: &Analysis<'_>, out: &mut Out) {
    let mut multi: BTreeSet<String> = BTreeSet::new();
    for s in stubs(plan) {
        let decl = a.key(s.task);
        let (tag, name) = (kind_tag(s.spec.kind), &s.spec.name);
        let Some(owner) = position(a.tasks, &s.owner) else {
            out.push(
                s.task,
                LintCode::ContractUnimplemented,
                Severity::Error,
                vec![decl.clone()],
                format!(
                    "{tag} `{name}` of task {decl} names implementer {}, which is not a task of the plan",
                    s.owner
                ),
            );
            continue;
        };
        let Some(at) = s.spec.at.as_deref() else {
            continue;
        };
        let Ok(path) = to_repo_path(&at.replace('\\', "/")) else {
            continue;
        };
        let writers: Vec<usize> = (0..a.tasks.len()).filter(|&i| a.writes(i, &path)).collect();
        if writers.len() > 1 {
            if multi.insert(path.to_string()) {
                let keys: Vec<String> = writers.iter().map(|&w| a.key(w)).collect();
                out.push(
                    writers[0],
                    LintCode::StubMultiOwner,
                    Severity::Error,
                    keys.clone(),
                    format!(
                        "stub file {path} of {tag} `{name}` is in the scopes of {}: keep it in {} only",
                        keys.join(", "),
                        s.owner
                    ),
                );
            }
        } else if !writers.contains(&owner) {
            let mut keys = vec![s.owner.clone()];
            if decl != s.owner {
                keys.push(decl.clone());
            }
            out.push(
                owner,
                LintCode::StubUnowned,
                Severity::Error,
                keys,
                format!(
                    "{tag} `{name}` is stubbed at {path}, outside the scope of its implementer {}: add the file to that scope or move `at`",
                    s.owner
                ),
            );
        }
    }
}

fn lint_scaffold(plan: &PlanFile, a: &Analysis<'_>, frozen: &[String], out: &mut Out) {
    lint_frozen(a, frozen, out);
    if !scaffold_mode(plan) {
        return;
    }
    for p in crate::scaffold::spec::check_spec(plan) {
        let pos = p
            .tasks
            .first()
            .and_then(|k| position(a.tasks, k))
            .unwrap_or(usize::MAX);
        out.push(
            pos,
            LintCode::SpecInvalid,
            Severity::Error,
            p.tasks.clone(),
            format!("{}: {}", p.path, p.message),
        );
    }
    lint_stubs(plan, a, out);

    let stripped = after_scaffold(plan);
    let waves = waves_idx(&stripped.tasks, &a.scopes);
    let deps = dependents(&stripped.tasks);
    for &i in waves.first().into_iter().flatten() {
        let t = &a.tasks[i];
        if deps[i] == 0 && !writes_module_file(t) {
            continue;
        }
        let ns = t.write_scope.len();
        let nc = t.criteria.as_ref().map_or(0, Vec::len);
        if ns > SCAFFOLD_MAX_SCOPE || nc > SCAFFOLD_MAX_CRITERIA {
            out.push(
                i,
                LintCode::ScaffoldTooBig,
                Severity::Error,
                vec![t.key.clone()],
                format!(
                    "wave-0 wiring task {} has {ns} scope entries and {nc} criteria (at most {SCAFFOLD_MAX_SCOPE} and {SCAFFOLD_MAX_CRITERIA}): move work into the tasks that follow it",
                    t.key
                ),
            );
        }
    }
    for chain in chains_in(&stripped.tasks, &waves) {
        let keys: Vec<String> = chain.iter().map(|&i| a.key(i)).collect();
        out.push(
            chain[0],
            LintCode::FoundationChain,
            Severity::Error,
            keys.clone(),
            format!(
                "tasks {} run one at a time: in scaffold mode fold them into one wave-0 task (plan repair does when it stays within {SCAFFOLD_MAX_SCOPE} scope entries and {SCAFFOLD_MAX_CRITERIA} criteria) or mark the consumes `needs: compile`",
                keys.join(" -> ")
            ),
        );
    }
    let n = a.tasks.len();
    for (i, &d) in dependents(a.tasks).iter().enumerate() {
        if d >= FANOUT_MIN_DEPENDENTS && d as f64 >= FANOUT_SHARE * n as f64 {
            out.push(
                i,
                LintCode::HighFanoutHelper,
                Severity::Warn,
                vec![a.key(i)],
                format!(
                    "{d} of the plan's {n} tasks wait on task {}: specify what they use in `interfaces.spec` so the scaffold stubs it and they need not wait",
                    a.tasks[i].key
                ),
            );
        }
    }
    for (t, p, c) in behavior_deps_missing(plan) {
        out.push(
            t,
            LintCode::BehaviorDepMissing,
            Severity::Warn,
            vec![a.key(t), a.key(p)],
            format!(
                "a criterion of task {} calls a stub of {}, but its consume `{c}` is not `needs: behavior`: mark it so the dependency is kept",
                a.tasks[t].key, a.tasks[p].key
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coupling::{ChurnStats, Coupling};
    use crate::plan::{Criterion, Requirement};
    use crate::sim::Estimate;
    use serde_json::{Map, Value, json};

    fn task(key: &str, scope: &[&str], deps: &[&str]) -> PlannedTask {
        PlannedTask {
            key: key.into(),
            title: format!("Task {key}"),
            acceptance: "it works".into(),
            write_scope: scope.iter().map(|s| s.to_string()).collect(),
            depends_on_keys: deps.iter().map(|s| s.to_string()).collect(),
            workflow_id: "default".into(),
            criteria: Some(vec![Criterion {
                id: "c1".into(),
                text: "works".into(),
                test: Some("cargo test".into()),
                manual: None,
            }]),
            extra: Map::from_iter([("tier".to_string(), json!("standard"))]),
        }
    }

    fn with(mut t: PlannedTask, field: &str, v: Value) -> PlannedTask {
        t.extra.insert(field.into(), v);
        t
    }

    fn plan(tasks: Vec<PlannedTask>) -> PlanFile {
        PlanFile {
            request: None,
            verify: None,
            workspace: None,
            tasks,
            requirements: None,
            constraints: None,
            decisions: None,
        }
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn of(lints: &[Lint], code: LintCode) -> Vec<&Lint> {
        lints.iter().filter(|l| l.code == code).collect()
    }

    fn lint(p: &PlanFile) -> Vec<Lint> {
        lint_plan(p, &LintContext::default())
    }

    #[test]
    fn criterion_without_test() {
        let mut t = task("a", &["src/a.rs"], &[]);
        t.criteria.as_mut().unwrap().push(Criterion {
            id: "c2".into(),
            text: "looks right".into(),
            test: None,
            manual: None,
        });
        let l = lint(&plan(vec![t.clone()]));
        let hit = of(&l, LintCode::CriterionWithoutTest);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].severity, Severity::Error);
        assert_eq!(hit[0].keys, strs(&["a"]));
        assert!(hit[0].message.contains("c2"));

        // Negative: manual criteria and tested ones pass.
        t.criteria.as_mut().unwrap()[1].manual = Some(true);
        assert!(of(&lint(&plan(vec![t])), LintCode::CriterionWithoutTest).is_empty());
    }

    #[test]
    fn no_criteria() {
        let mut t = task("a", &["src/a.rs"], &[]);
        t.criteria = None;
        let l = lint(&plan(vec![t.clone()]));
        assert_eq!(of(&l, LintCode::NoCriteria)[0].severity, Severity::Warn);
        t.criteria = Some(Vec::new());
        assert_eq!(of(&lint(&plan(vec![t])), LintCode::NoCriteria).len(), 1);

        assert!(
            of(
                &lint(&plan(vec![task("a", &["src/a.rs"], &[])])),
                LintCode::NoCriteria
            )
            .is_empty()
        );
    }

    #[test]
    fn contracts_not_first() {
        let contracts = strs(&["src/api.rs"]);
        let ctx = LintContext {
            contracts: &contracts,
            ..LintContext::default()
        };
        // The contract writer waits on another task: not wave 0, and a sibling reader runs
        // concurrently with it.
        let p = plan(vec![
            task("setup", &["./build.rs"], &[]),
            task("api", &["src/api.rs"], &["setup"]),
            task("user", &["src/user.rs"], &[]),
        ]);
        let l = lint_plan(&p, &ctx);
        let hit = of(&l, LintCode::ContractsNotFirst);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].keys, strs(&["api", "user"]));
        assert!(hit[0].message.contains("wave 0"));

        // A reader found by interfaces outside the contract's directory.
        let p = plan(vec![
            with(
                task("api", &["src/api.rs"], &[]),
                "interfaces",
                json!({"produces": ["pub fn f()"]}),
            ),
            with(
                task("cli", &["bin/cli.rs"], &[]),
                "interfaces",
                json!({"consumes": ["pub fn f()"]}),
            ),
        ]);
        assert_eq!(
            of(&lint_plan(&p, &ctx), LintCode::ContractsNotFirst)[0].keys,
            strs(&["api", "cli"])
        );

        // Negative: wave 0 and every reader depends on it.
        let p = plan(vec![
            task("api", &["src/api.rs"], &[]),
            task("user", &["src/user.rs"], &["api"]),
            task("docs", &["docs/x.md"], &[]),
        ]);
        assert!(of(&lint_plan(&p, &ctx), LintCode::ContractsNotFirst).is_empty());
    }

    #[test]
    fn hot_file() {
        let hot = strs(&["src/lib.rs"]);
        let ctx = LintContext {
            hot_files: &hot,
            ..LintContext::default()
        };
        let p = plan(vec![
            task("a", &["src/lib.rs"], &[]),
            task("b", &["src/**"], &[]),
        ]);
        let l = lint_plan(&p, &ctx);
        let hit = of(&l, LintCode::HotFile);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].keys, strs(&["a", "b"]));
        assert_eq!(hit[0].severity, Severity::Error);

        let p = plan(vec![
            task("a", &["src/lib.rs"], &[]),
            task("b", &["src/**"], &["a"]),
        ]);
        assert!(of(&lint_plan(&p, &ctx), LintCode::HotFile).is_empty());
    }

    #[test]
    fn coupled_scopes() {
        let churn = ChurnStats {
            pairs: vec![Coupling {
                a: "src/a.rs".into(),
                b: "src/b.rs".into(),
                shared: 9,
                degree: 55,
            }],
            ..ChurnStats::default()
        };
        let ctx = LintContext {
            churn: Some(&churn),
            ..LintContext::default()
        };
        let p = plan(vec![
            task("b", &["src/b.rs"], &[]),
            task("a", &["src/a.rs"], &[]),
        ]);
        let l = lint_plan(&p, &ctx);
        let hit = of(&l, LintCode::CoupledScopes);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].severity, Severity::Warn);
        assert!(hit[0].message.contains("55"));

        // Negative: ordered tasks, or coupling under 40.
        let ordered = plan(vec![
            task("b", &["src/b.rs"], &[]),
            task("a", &["src/a.rs"], &["b"]),
        ]);
        assert!(of(&lint_plan(&ordered, &ctx), LintCode::CoupledScopes).is_empty());
        let weak = ChurnStats {
            pairs: vec![Coupling {
                degree: 39,
                ..churn.pairs[0].clone()
            }],
            ..ChurnStats::default()
        };
        let ctx = LintContext {
            churn: Some(&weak),
            ..LintContext::default()
        };
        assert!(of(&lint_plan(&p, &ctx), LintCode::CoupledScopes).is_empty());
    }

    #[test]
    fn over_budget() {
        let est = json!({"low": 60.0, "mode": 100.0, "high": 120.0});
        let tasks: Vec<PlannedTask> = (0..5)
            .map(|i| {
                with(
                    task(&format!("t{i}"), &[&format!("src/{i}.rs")], &[]),
                    "estimate",
                    est.clone(),
                )
            })
            .collect();
        let l = lint(&plan(tasks.clone()));
        let hit = of(&l, LintCode::OverBudget);
        assert_eq!(hit.len(), 1, "500 min is over 8 hours");
        assert!(hit[0].keys.is_empty());

        let ctx = LintContext {
            max_tasks: 4,
            ..LintContext::default()
        };
        assert_eq!(
            of(&lint_plan(&plan(tasks.clone()), &ctx), LintCode::OverBudget).len(),
            2
        );

        // Negative: 4 x 100 min, default max of 32; estimates may come from the context.
        assert!(of(&lint(&plan(tasks[..4].to_vec())), LintCode::OverBudget).is_empty());
        let plain: Vec<PlannedTask> = (0..5)
            .map(|i| task(&format!("t{i}"), &[&format!("src/{i}.rs")], &[]))
            .collect();
        let ests: BTreeMap<String, Estimate> = (0..5)
            .map(|i| {
                (
                    format!("t{i}"),
                    Estimate {
                        low: 1.0,
                        mode: 90.0,
                        high: 100.0,
                    },
                )
            })
            .collect();
        let ctx = LintContext {
            estimates: Some(&ests),
            ..LintContext::default()
        };
        assert!(of(&lint_plan(&plan(plain), &ctx), LintCode::OverBudget).is_empty());
    }

    fn with_reqs(tasks: Vec<PlannedTask>, ids: &[&str]) -> PlanFile {
        let mut p = plan(tasks);
        p.requirements = Some(
            ids.iter()
                .map(|id| Requirement {
                    id: id.to_string(),
                    text: "THE SYSTEM SHALL work".into(),
                })
                .collect(),
        );
        p
    }

    #[test]
    fn uncovered() {
        let p = with_reqs(
            vec![with(task("a", &["src/a.rs"], &[]), "covers", json!(["R1"]))],
            &["R1", "R2"],
        );
        let l = lint(&p);
        let hit = of(&l, LintCode::Uncovered);
        assert_eq!(hit.len(), 1);
        assert!(hit[0].message.contains("R2"));
        assert_eq!(hit[0].severity, Severity::Error);

        let p = with_reqs(
            vec![with(
                task("a", &["src/a.rs"], &[]),
                "covers",
                json!(["R1", "R2"]),
            )],
            &["R1", "R2"],
        );
        assert!(of(&lint(&p), LintCode::Uncovered).is_empty());
    }

    #[test]
    fn orphan() {
        let p = with_reqs(
            vec![
                with(task("a", &["src/a.rs"], &[]), "covers", json!(["R1"])),
                with(task("b", &["src/b.rs"], &[]), "covers", json!(["R9"])),
                task("c", &["src/c.rs"], &[]),
            ],
            &["R1"],
        );
        let l = lint(&p);
        let keys: Vec<&Vec<String>> = of(&l, LintCode::Orphan).iter().map(|l| &l.keys).collect();
        assert_eq!(keys, vec![&strs(&["b"]), &strs(&["c"])]);

        // Negative: without requirements nothing is an orphan.
        assert!(
            of(
                &lint(&plan(vec![task("c", &["src/c.rs"], &[])])),
                LintCode::Orphan
            )
            .is_empty()
        );
    }

    #[test]
    fn missing_interfaces() {
        let p = plan(vec![
            task("a", &["src/a.rs"], &[]),
            task("b", &["src/b.rs"], &["a"]),
        ]);
        let l = lint(&p);
        let hit = of(&l, LintCode::MissingInterfaces);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].keys, strs(&["b"]));

        let p = plan(vec![
            task("a", &["src/a.rs"], &[]),
            with(
                task("b", &["src/b.rs"], &["a"]),
                "interfaces",
                json!({"consumes": []}),
            ),
        ]);
        assert!(of(&lint(&p), LintCode::MissingInterfaces).is_empty());
    }

    #[test]
    fn interface_mismatch() {
        let produces = json!({"produces": ["pub fn  f(x: u32)\n-> u32"]});
        let consumes = json!({"consumes": ["pub fn f(x: u32) -> u32"]});
        // Producer exists but is not a predecessor; a second consumer has no producer at all.
        let p = plan(vec![
            with(
                task("a", &["src/a.rs"], &[]),
                "interfaces",
                produces.clone(),
            ),
            with(
                task("b", &["src/b.rs"], &[]),
                "interfaces",
                consumes.clone(),
            ),
            with(
                task("c", &["src/c.rs"], &["a"]),
                "interfaces",
                json!({"consumes": ["pub struct Missing"]}),
            ),
        ]);
        let l = lint(&p);
        let hit = of(&l, LintCode::InterfaceMismatch);
        assert_eq!(hit.len(), 2);
        assert_eq!(hit[0].keys, strs(&["b", "a"]));
        assert!(hit[1].message.contains("pub struct Missing"));

        // Negative: transitive predecessor (whitespace-normalized) and an in-tree contract.
        let contracts = strs(&["pub struct  Missing"]);
        let ctx = LintContext {
            contracts: &contracts,
            ..LintContext::default()
        };
        let p = plan(vec![
            with(task("a", &["src/a.rs"], &[]), "interfaces", produces),
            with(task("m", &["src/m.rs"], &["a"]), "interfaces", json!({})),
            with(task("b", &["src/b.rs"], &["m"]), "interfaces", consumes),
            with(
                task("c", &["src/c.rs"], &[]),
                "interfaces",
                json!({"consumes": ["pub struct Missing"]}),
            ),
        ]);
        assert!(of(&lint_plan(&p, &ctx), LintCode::InterfaceMismatch).is_empty());
    }

    #[test]
    fn export_names_provide_signatures_and_are_not_paths() {
        // The arch map's contract file plus its exports, as `plan lint` passes them.
        let contracts = strs(&["src/api.rs", "Store", "open_db"]);
        let ctx = LintContext {
            contracts: &contracts,
            ..LintContext::default()
        };
        let p = plan(vec![
            with(
                task("a", &["**"], &[]),
                "interfaces",
                json!({"consumes": ["pub struct Store<T>", "pub(crate) fn open_db(p: &Path)"]}),
            ),
            with(
                task("b", &["src/b.rs"], &[]),
                "interfaces",
                json!({"consumes": ["pub fn other()", "impl Store"]}),
            ),
        ]);
        let l = lint_plan(&p, &ctx);
        let hit = of(&l, LintCode::InterfaceMismatch);
        assert_eq!(hit.len(), 2, "{hit:?}");
        assert!(hit.iter().all(|h| h.keys == strs(&["b"])));
        // `**` writes src/api.rs but no file named `Store` or `open_db`.
        let cnf = of(&l, LintCode::ContractsNotFirst);
        assert!(
            cnf.iter().all(|h| h.message.contains("src/api.rs")),
            "{cnf:?}"
        );

        assert_eq!(declared_name("pub fn  f(x: u32) -> u32"), Some("f"));
        assert_eq!(declared_name("export function g<T>()"), Some("g"));
        assert_eq!(declared_name("class Foo:"), Some("Foo"));
        assert_eq!(declared_name("impl Store"), None);
    }

    #[test]
    fn too_small_and_too_large() {
        let est = |m: f64| json!({"low": m / 2.0, "mode": m, "high": m * 2.0});
        let p = plan(vec![
            with(task("s", &["src/s.rs"], &[]), "estimate", est(4.0)),
            with(task("l", &["src/l.rs"], &[]), "estimate", est(121.0)),
            with(task("ok", &["src/ok.rs"], &[]), "estimate", est(5.0)),
            with(task("ok2", &["src/ok2.rs"], &[]), "estimate", est(120.0)),
            task("none", &["src/n.rs"], &[]),
        ]);
        let l = lint(&p);
        assert_eq!(
            of(&l, LintCode::TooSmall)
                .iter()
                .map(|l| &l.keys)
                .collect::<Vec<_>>(),
            vec![&strs(&["s"])]
        );
        assert_eq!(
            of(&l, LintCode::TooLarge)
                .iter()
                .map(|l| &l.keys)
                .collect::<Vec<_>>(),
            vec![&strs(&["l"])]
        );

        // A calibrated spin-up above the constant raises the floor; context estimates win.
        let ctx = LintContext {
            spinup_min: 8.0,
            ..LintContext::default()
        };
        let l = lint_plan(&p, &ctx);
        let small = of(&l, LintCode::TooSmall);
        assert_eq!(
            small.iter().map(|l| &l.keys).collect::<Vec<_>>(),
            vec![&strs(&["s"]), &strs(&["ok"])]
        );
        assert!(
            small[1]
                .message
                .contains("8.0 min a session takes to start")
        );
        let ests = BTreeMap::from([(
            "s".to_string(),
            Estimate {
                low: 10.0,
                mode: 20.0,
                high: 40.0,
            },
        )]);
        let ctx = LintContext {
            estimates: Some(&ests),
            ..LintContext::default()
        };
        assert!(of(&lint_plan(&p, &ctx), LintCode::TooSmall).is_empty());
    }

    #[test]
    fn estimate_gap_compares_the_planner_with_the_prior() {
        let est = |m: f64| json!({"low": m / 2.0, "mode": m, "high": m * 2.0});
        let prior = |m: f64| Estimate {
            low: m / 2.0,
            mode: m,
            high: m * 2.0,
        };
        let p = plan(vec![
            with(task("low", &["src/a.rs"], &[]), "estimate", est(10.0)),
            with(task("high", &["src/b.rs"], &[]), "estimate", est(90.0)),
            with(task("near", &["src/c.rs"], &[]), "estimate", est(20.0)),
            with(task("edge", &["src/d.rs"], &[]), "estimate", est(60.0)),
            task("own", &["src/e.rs"], &[]),
        ]);
        let priors: BTreeMap<String, Estimate> = [
            ("low", 30.0),
            ("high", 30.0),
            ("near", 30.0),
            ("edge", 30.0),
            ("own", 300.0),
        ]
        .into_iter()
        .map(|(k, m)| (k.to_string(), prior(m)))
        .collect();
        assert!(of(&lint(&p), LintCode::EstimateGap).is_empty(), "no priors");
        let ctx = LintContext {
            priors: Some(&priors),
            ..LintContext::default()
        };
        let l = lint_plan(&p, &ctx);
        let gap = of(&l, LintCode::EstimateGap);
        // 10 vs 30 and 90 vs 30 are over 2x; 20 vs 30 and exactly 2x are not; a task without
        // its own estimate has nothing to compare.
        assert_eq!(
            gap.iter().map(|l| &l.keys).collect::<Vec<_>>(),
            vec![&strs(&["low"]), &strs(&["high"])]
        );
        assert_eq!(gap[0].severity, Severity::Warn);
        assert!(
            gap[0].message.contains("planned at 10 min"),
            "{}",
            gap[0].message
        );
        assert!(
            gap[0].message.contains("suggests 30 min"),
            "{}",
            gap[0].message
        );
    }

    #[test]
    fn lints_come_in_plan_order() {
        let mut a = task("a", &["src/a.rs"], &[]);
        a.criteria = None;
        let p = with_reqs(
            vec![
                a,
                with(task("b", &["src/b.rs"], &["a"]), "covers", json!(["R1"])),
            ],
            &["R1", "R2"],
        );
        let l = lint(&p);
        let firsts: Vec<Option<&str>> = l
            .iter()
            .map(|l| l.keys.first().map(String::as_str))
            .collect();
        assert_eq!(firsts, vec![Some("a"), Some("a"), Some("b"), None]);
        assert_eq!(l.last().unwrap().code, LintCode::Uncovered);
    }

    fn tested(mut t: PlannedTask, test: &str) -> PlannedTask {
        t.criteria.as_mut().unwrap()[0].test = Some(test.into());
        t
    }

    #[test]
    fn tier_missing() {
        let mut t = task("a", &["src/a.rs"], &[]);
        assert!(of(&lint(&plan(vec![t.clone()])), LintCode::TierMissing).is_empty());
        t.extra.remove("tier");
        let l = lint(&plan(vec![t]));
        let hit = of(&l, LintCode::TierMissing);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].severity, Severity::Warn);
        assert_eq!(hit[0].keys, strs(&["a"]));
    }

    #[test]
    fn wiring_candidates_follow_rust_modules() {
        let w = |p: &str| wiring_candidates(p);
        assert_eq!(
            w("src/foo/b.rs"),
            Some(strs(&["src/foo/mod.rs", "src/foo.rs"]))
        );
        assert_eq!(w("src/b.rs"), Some(strs(&["src/lib.rs", "src/main.rs"])));
        assert_eq!(
            w("crates/x/src/foo/mod.rs"),
            Some(strs(&["crates/x/src/lib.rs", "crates/x/src/main.rs"]))
        );
        assert_eq!(
            w("src/a/b/mod.rs"),
            Some(strs(&["src/a/mod.rs", "src/a.rs"]))
        );
        for root in [
            "src/lib.rs",
            "src/main.rs",
            "build.rs",
            "src/bin/tool.rs",
            "tests/it.rs",
            "src/mod.rs",
            "src/a.py",
        ] {
            assert_eq!(w(root), None, "{root}");
        }
    }

    #[test]
    fn scope_miss_needs_the_declaring_module_in_a_scope() {
        let files = strs(&["src/lib.rs", "src/foo/mod.rs", "src/foo/a.rs"]);
        let ctx = LintContext {
            files: Some(&files),
            ..LintContext::default()
        };
        // A new file whose mod.rs no task writes.
        let p = plan(vec![task("b", &["src/foo/b.rs"], &[])]);
        let l = lint_plan(&p, &ctx);
        let hit = of(&l, LintCode::ScopeMiss);
        assert_eq!(hit.len(), 1, "{l:?}");
        assert_eq!(hit[0].severity, Severity::Error);
        assert!(
            hit[0].message.contains("src/foo/mod.rs"),
            "{}",
            hit[0].message
        );
        // Any task may write it; an existing file needs no wiring; without a map nothing is new.
        let p = plan(vec![
            task("b", &["src/foo/b.rs"], &[]),
            task("w", &["src/foo/mod.rs"], &[]),
        ]);
        assert!(of(&lint_plan(&p, &ctx), LintCode::ScopeMiss).is_empty());
        let p = plan(vec![task("a", &["src/foo/a.rs"], &[])]);
        assert!(of(&lint_plan(&p, &ctx), LintCode::ScopeMiss).is_empty());
        let p = plan(vec![task("b", &["src/foo/b.rs"], &[])]);
        assert!(of(&lint(&p), LintCode::ScopeMiss).is_empty());
        // A new module directory: its mod.rs is in scope, but lib.rs (which later tasks need to
        // reach it) is not.
        let p = plan(vec![task("m", &["src/bar/mod.rs", "src/bar/x.rs"], &[])]);
        let l = lint_plan(&p, &ctx);
        let hit = of(&l, LintCode::ScopeMiss);
        assert_eq!(hit.len(), 1, "{l:?}");
        assert!(hit[0].message.contains("src/lib.rs"), "{}", hit[0].message);
    }

    #[test]
    fn criterion_test_out_of_scope() {
        let files = strs(&["crates/a/tests/props.rs", "crates/b/tests/props.rs"]);
        let ctx = LintContext {
            files: Some(&files),
            ..LintContext::default()
        };
        let p = plan(vec![
            tested(
                task("a", &["crates/a/src/**"], &[]),
                "cargo test -p a --test props",
            ),
            tested(
                task("b", &["src/b.rs"], &[]),
                "pytest tests/test_b.py::test_one",
            ),
            tested(
                task("c", &["crates/b/tests/**", "src/c.rs"], &[]),
                "cargo test --test props",
            ),
            tested(task("d", &["src/d.rs"], &[]), "cargo test -p d optimize::"),
        ]);
        let l = lint_plan(&p, &ctx);
        let hit = of(&l, LintCode::CriterionTestOutOfScope);
        assert_eq!(
            hit.iter().map(|h| &h.keys).collect::<Vec<_>>(),
            vec![&strs(&["a"]), &strs(&["b"])],
            "{hit:?}"
        );
        assert!(hit[0].message.contains("crates/a/tests/props.rs"));
        assert!(hit[1].message.contains("tests/test_b.py"));
        // Without a map `--test NAME` resolves to nothing.
        let hit = lint(&p);
        assert_eq!(of(&hit, LintCode::CriterionTestOutOfScope).len(), 1);
    }

    #[test]
    fn unowned_linked_tests() {
        let links = BTreeMap::from([
            (
                "src/a.rs".to_string(),
                strs(&["tests/a.rs", "src/a/tests.rs"]),
            ),
            ("src/z.rs".to_string(), strs(&["tests/z.rs"])),
        ]);
        let ctx = LintContext {
            tests_for: Some(&links),
            ..LintContext::default()
        };
        let p = plan(vec![
            task("a", &["src/a.rs"], &[]),
            task("t", &["src/a/tests.rs"], &[]),
        ]);
        let l = lint_plan(&p, &ctx);
        let hit = of(&l, LintCode::UnownedTests);
        assert_eq!(hit.len(), 1, "{l:?}");
        assert_eq!(hit[0].keys, strs(&["a"]));
        assert!(hit[0].message.contains("tests/a.rs"));
        assert!(!hit[0].message.contains("src/a/tests.rs"));
        let p = plan(vec![task("a", &["src/a.rs", "tests/**", "src/a/**"], &[])]);
        assert!(of(&lint_plan(&p, &ctx), LintCode::UnownedTests).is_empty());
    }

    #[test]
    fn standalone_tests_step() {
        let p = plan(vec![
            task("core", &["src/core.rs"], &[]),
            task("core-tests", &["tests/core.rs"], &["core"]),
        ]);
        let l = lint(&p);
        let hit = of(&l, LintCode::StandaloneTestsStep);
        assert_eq!(hit.len(), 1, "{l:?}");
        assert_eq!(hit[0].keys, strs(&["core-tests", "core"]));
        assert_eq!(hit[0].severity, Severity::Warn);
        assert_eq!(standalone_tests_steps(&p), vec![(1, 0)]);

        // Exceptions: a test-focused request, shared fixtures, a task others depend on, the
        // final integration step, two dependencies.
        let mut focused = p.clone();
        focused.request = Some("Add tests for the core".into());
        assert!(standalone_tests_steps(&focused).is_empty());
        let keep = |tasks: Vec<PlannedTask>| standalone_tests_steps(&plan(tasks)).is_empty();
        let core = || task("core", &["src/core.rs"], &[]);
        assert!(keep(vec![
            core(),
            task("fx", &["tests/fixtures/**"], &["core"])
        ]));
        assert!(keep(vec![
            core(),
            task("t", &["tests/a.rs"], &["core"]),
            task("u", &["src/u.rs"], &["t"]),
        ]));
        assert!(keep(vec![
            core(),
            task("integration", &["tests/it.rs"], &["core"])
        ]));
        assert!(keep(vec![
            core(),
            task("o", &["src/o.rs"], &[]),
            task("t", &["tests/a.rs"], &["core", "o"]),
        ]));
        // Only the last integration step is kept.
        let two = plan(vec![
            core(),
            task("e2e-a", &["tests/e2e/a.rs"], &["core"]),
            task("e2e-b", &["tests/e2e/b.rs"], &["core"]),
        ]);
        assert_eq!(standalone_tests_steps(&two), vec![(1, 0)]);
    }

    #[test]
    fn serializes_codes_screaming() {
        for (code, want) in [
            (LintCode::ScopeMiss, "SCOPE_MISS"),
            (
                LintCode::CriterionTestOutOfScope,
                "CRITERION_TEST_OUT_OF_SCOPE",
            ),
            (LintCode::UnownedTests, "UNOWNED_TESTS"),
            (LintCode::StandaloneTestsStep, "STANDALONE_TESTS_STEP"),
            (LintCode::TierMissing, "TIER_MISSING"),
        ] {
            assert_eq!(serde_json::to_value(code).unwrap(), want);
        }
        let l = Lint {
            code: LintCode::ContractsNotFirst,
            severity: Severity::Warn,
            keys: vec![],
            message: String::new(),
        };
        let v = serde_json::to_value(&l).unwrap();
        assert_eq!(v["code"], "CONTRACTS_NOT_FIRST");
        assert_eq!(v["severity"], "warn");
    }
}
