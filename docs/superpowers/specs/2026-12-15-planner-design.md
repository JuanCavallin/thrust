# Planner: architecture map, roadmap simulator, re-evaluation loop, decisions

Date: 2026-12-15. Status: approved for implementation (board "Planner core", branch `feat/planner`).
Follow-up board (planned with this planner once it lands): `thrust-board:setup`, design skills,
runner honoring `effort`/`skills`/`agent`.

## Problem

Thrust checks a plan (`plan check`) but does not help make one. The lab's measurements set the bar:

- On the otel replay one session scored 100 and the board 60; the planner failed with
  NO_VALID_DRAFT in 27% of trials; 0/21 upstream interface tests compiled after the board run.
  Contracts must reach every task verbatim, and "one agent" must be a first-class answer.
- 19/46 first drafts failed the schema. Mechanical repair without a model call is the cheapest fix.
- A worker asked whether to escalate declined 6/6 times: code, not the model, decides when to
  expand, re-split or ask.
- Each task costs ~75-80k cache-write tokens plus a merge gate; it4 ran at 0.37 utilization with
  6 workers. The critical path, not the session count, bounds speed.
- Ambig-SWE (ICLR 2026): models rarely ask and cannot tell underspecified tasks apart. The
  trigger to ask is structural.

## Goals

1. `thrust map arch`: a deterministic, cached architecture map (import graph, PageRank, git
   co-change coupling, hotspots, tests per source, contract files, suggested scopes).
2. `thrust plan lint|repair|route|prompt|apply|reeval|subplan`, also as MCP tools, so any agent
   (planner, worker, headless) can plan with the same checks.
3. A roadmap simulator: critical path, list scheduling on N workers with a serial merge queue,
   three-point Monte Carlo, the single-vs-board verdict and an optimizer walk.
4. An event-driven re-evaluation loop that only adds or amends work, with nesting rails.
5. Decisions: ask, flag or default, classified by code; workers never block on a two-way door.

Non-goals: a model call inside `thrust` (the agent drafts; thrust checks), network, new crates,
tree-sitter, changing `plan check` output (golden parity), runner changes (follow-up board).

## Global constraints (every task)

- No new crates (spec 2026-12-14 section 3). Random numbers: inline splitmix64 in `sim::rng`.
- `thrust-core` stays pure: no IO, no clock, no env. IO lives in `crates/thrust/src/service`.
- Untrusted text (titles, notes, decision questions, file contents) appears in human output only
  inside `<untrusted-board-content>` with `<` escaped as `&lt;` (reuse the existing helper).
- No shell with user text. External tools (`git`, optional `ctags`) run with fixed argv via the
  existing process helpers; a missing optional tool is skipped silently.
- Nothing new runs in PreToolUse; gate latency is untouched.
- Deterministic output: sort maps and lists; `BTreeMap` over `HashMap` in anything serialized.
- Every new command has `--json`. Human output is short and stable (insta snapshots welcome).
- Verify for every task: `cargo xtask ci` (fmt, clippy `-D warnings`, `cargo test --workspace`).
  Use `CARGO_TARGET_DIR=<main checkout>/target/board-shared` to share build output.

## Review focus

1. Plan-file parity: `plan check` text and JSON must not change for existing plans.
2. Scheduler correctness on DAG edge cases (diamond, isolated nodes, zero-duration, 1 worker).
3. Decision and nesting rails cannot be bypassed by a worker session (role gate, caps).
4. Reeval never loops: generation cap, fix depth, idempotent actions.
5. Windows paths: everything is repo-relative with `/`.

## 1. Plan file additions

Additive and optional; `parse_plan_file` keeps accepting old files unchanged.

Top level:

```json
"requirements": [{"id": "R1", "text": "WHEN ... THE SYSTEM SHALL ..."}],
"constraints": ["no new crates"],
"decisions": [{"id": "D1", "question": "...", "options": ["a","b"], "default": "a",
               "touches": ["crates/x/src/api.rs"], "reversible": false, "blocks": ["task-key"]}]
```

Task `EXTRA_FIELDS` gain `covers` (requirement ids), `interfaces`
(`{"consumes": [string], "produces": [string]}`, exact signatures), `estimate`
(`{"low": min, "mode": min, "high": min}`) and `expand` (`{"mode": "deferred", "reason": string}`).
They are carried verbatim like the existing extras.

```rust
// thrust-core/src/plan.rs
pub struct Requirement { pub id: String, pub text: String }
pub struct PlanDecision { pub id: String, pub question: String, pub options: Vec<String>,
    pub default: Option<String>, pub touches: Vec<String>, pub reversible: Option<bool>,
    pub blocks: Vec<String> }
// PlanFile gains (all #[serde(skip_serializing_if = "Option::is_none")]):
pub requirements: Option<Vec<Requirement>>,
pub constraints: Option<Vec<String>>,
pub decisions: Option<Vec<PlanDecision>>,
// helpers on PlannedTask reading the extras:
impl PlannedTask {
    pub fn covers(&self) -> Vec<String>;
    pub fn estimate(&self) -> Option<crate::sim::Estimate>;
    pub fn interfaces(&self) -> (Vec<String>, Vec<String>); // (consumes, produces)
    pub fn deferred(&self) -> bool;
}
```

## 2. Architecture map (`thrust-core/src/archmap/`, `coupling.rs`; `service/archmap.rs`)

```rust
// archmap/mod.rs
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Lang { Rust, TypeScript, JavaScript, Python, Go, Other }
pub fn lang_of(path: &str) -> Lang;
pub struct SourceFile<'a> { pub path: &'a str, pub text: &'a str }
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FileFacts { pub path: String, pub lang: Lang, pub imports: Vec<String>,
    pub exports: Vec<String>, pub is_test: bool, pub loc: u32, pub complexity: u32 }
/// `imports` are repo paths resolved against `all_paths` (unresolvable imports dropped).
pub fn extract(file: &SourceFile<'_>, all_paths: &BTreeSet<String>) -> FileFacts;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ManifestKind { Cargo, Npm, GoMod, Pyproject }
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Manifest { pub path: String, pub kind: ManifestKind, pub name: Option<String>,
    pub members: Vec<String>, pub deps: Vec<String>, pub scripts: Vec<(String, String)> }
pub fn parse_manifest(path: &str, text: &str) -> Option<Manifest>; // line-based, no toml crate
pub fn pagerank(n: usize, edges: &[(usize, usize)], personalize: Option<&[f64]>,
    damping: f64, iters: u32) -> Vec<f64>;
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Module { pub root: String, pub name: String, pub files: u32,
    pub depends_on: Vec<String>, pub rank: f64 }
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ArchMap { pub files: Vec<FileFacts>, pub modules: Vec<Module>,
    pub rank: Vec<(String, f64)>, pub tests_for: BTreeMap<String, Vec<String>>,
    pub contracts: Vec<String>, pub hotspots: Vec<crate::coupling::Hotspot>,
    pub coupling: Vec<crate::coupling::Coupling>, pub manifests: Vec<Manifest> }
pub fn build(files: Vec<FileFacts>, manifests: Vec<Manifest>,
    churn: &crate::coupling::ChurnStats) -> ArchMap;
pub fn render_markdown(map: &ArchMap, budget_chars: usize) -> String;
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScopeSuggestion { pub module: String, pub globs: Vec<String> }
pub fn suggest_scopes(map: &ArchMap) -> Vec<ScopeSuggestion>;
```

Extraction is regex-free line scanning (no regex crate): Rust `use crate::`/`mod x;`/`pub fn|struct|enum|trait`;
TS/JS `import ... from '...'`/`export`; Python `import`/`from x import`; Go `import`. A file is a
test by path (`tests/`, `*_test.go`, `*.test.ts`, `test_*.py`) or `#[cfg(test)]`-only modules
are ignored. Complexity is the sum of leading-indent levels of non-blank lines (Tornhill).
Contracts are files whose exports are imported from at least 2 other modules, plus schema/API
files by name (`schema.rs`, `*.proto`, `openapi.*`, `types.ts`, `index.d.ts`). PageRank runs on
the file import graph (damping 0.85, 30 iterations); a module's rank is the sum over its files.
`render_markdown` lists modules by rank, contracts, hotspots, top couplings and test mapping,
truncated to `budget_chars` at a line boundary.

```rust
// coupling.rs
#[derive(Clone, Debug, PartialEq)]
pub struct Commit { pub files: Vec<(String, u32)> } // path, lines added+deleted
/// Parses `git log --numstat --no-renames --format=%x1e` output (record separator per commit).
pub fn parse_numstat_log(text: &str) -> Vec<Commit>;
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Coupling { pub a: String, pub b: String, pub shared: u32, pub degree: u32 }
#[derive(Clone, Debug, PartialEq, Default, Serialize)]
pub struct ChurnStats { pub revisions: BTreeMap<String, u32>, pub churn: BTreeMap<String, u32>,
    pub pairs: Vec<Coupling> }
/// Commits touching more than `max_files_per_commit` files are skipped (bulk changes); pairs
/// below `min_shared` shared revisions are dropped. degree = shared * 100 / mean(revs a, revs b).
pub fn analyze(commits: &[Commit], min_shared: u32, max_files_per_commit: usize) -> ChurnStats;
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Hotspot { pub path: String, pub revisions: u32, pub complexity: u32, pub score: u64 }
pub fn hotspots(stats: &ChurnStats, complexity: &BTreeMap<String, u32>, top: usize) -> Vec<Hotspot>;
/// Highest coupling degree between any file matched by scope `a` and any matched by `b`
/// (globs as in `crate::glob`), 0 when none.
pub fn scope_coupling(a: &[String], b: &[String], stats: &ChurnStats) -> u32;
```

Service (`service/archmap.rs`): `pub fn arch_map(&self, repo_root: &Path, refresh: bool) -> Result<ArchMap>`
lists files with `git ls-files`, skips files over 256 KiB or with a NUL in the first 8 KiB,
reads `git log --numstat -n 500`, and caches the JSON in `arch_cache` keyed by repo key and
`git rev-parse HEAD^{tree}` (a dirty tree bypasses the cache). If `ctags` resolves on PATH, its
JSON output adds exports; otherwise skipped. CLI: `thrust map arch [--json] [--write] [--budget N]
[--refresh]`; `--write` writes `.thrust/architecture.md`.

## 3. Roadmap simulator (`thrust-core/src/sim/`, `optimize.rs`)

```rust
// sim/mod.rs
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Estimate { pub low: f64, pub mode: f64, pub high: f64 } // minutes
#[derive(Clone, Debug, PartialEq)]
pub struct SimTask { pub key: String, pub deps: Vec<String>, pub est: Estimate, pub conflict_p: f64 }
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CostModel { pub spinup_min: f64, pub spinup_tokens: u64, pub tokens_per_min: u64,
    pub merge_gate_min: f64, pub rework_frac: f64, pub lambda_min_per_mtok: f64 }
impl Default for CostModel; // 0.5, 20_000, 6_000, 3.0, 0.5, 10.0 (spin-up measured Dec 2026)
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum SimError { #[error("cycle through {0}")] Cycle(String),
    #[error("unknown dependency {0}")] UnknownDep(String) }
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Slot { pub key: String, pub worker: u32, pub start: f64, pub end: f64, pub merged: f64 }
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Schedule { pub slots: Vec<Slot>, pub makespan: f64 }
pub fn critical_path(tasks: &[SimTask], dur: &BTreeMap<String, f64>) -> Result<(Vec<String>, f64), SimError>;
/// Upward-rank list scheduling on `workers` identical workers. Each task occupies a worker for
/// spinup + duration; its merge then holds the single merge queue for merge_gate_min; dependents
/// start after the dependency's merge. Expected rework: duration * conflict_p * rework_frac.
pub fn list_schedule(tasks: &[SimTask], dur: &BTreeMap<String, f64>, workers: u32,
    cost: &CostModel) -> Result<Schedule, SimError>;
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Forecast { pub workers: u32, pub p50: f64, pub p80: f64, pub tokens: u64,
    pub utilization: f64, pub criticality: BTreeMap<String, f64> }
/// PERT-beta samples (alpha/beta from low/mode/high), `runs` iterations, seeded.
pub fn monte_carlo(tasks: &[SimTask], workers: u32, cost: &CostModel, runs: u32, seed: u64)
    -> Result<Forecast, SimError>;
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Route { Single, Board { workers: u32 }, Skeleton { workers: u32, deferred: Vec<String> } }
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RouteReport { pub route: Route, pub single: Forecast, pub boards: Vec<Forecast>,
    pub critical_path: Vec<String>, pub speedup: f64, pub reasons: Vec<String> }
pub struct RouteInput<'a> { pub tasks: &'a [SimTask], pub deferred: &'a [String],
    pub max_workers: u32, pub max_coupling: u32, pub cost: CostModel, pub runs: u32, pub seed: u64 }
pub fn route(input: &RouteInput<'_>) -> Result<RouteReport, SimError>;
// sim/rng.rs
pub struct Rng(u64); impl Rng { pub fn new(seed: u64) -> Self; pub fn next_u64(&mut self) -> u64;
    pub fn next_f64(&mut self) -> f64; pub fn beta(&mut self, a: f64, b: f64) -> f64; }
// sim/estimate.rs
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct TaskFacts { pub criteria: u32, pub scope_files: u32, pub lang: crate::archmap::Lang }
#[derive(Clone, Debug, PartialEq, Default, Serialize)]
pub struct Priors { pub median_by_criteria: BTreeMap<u32, f64>, pub samples: u32 }
pub fn calibrate(history: &[(TaskFacts, f64)]) -> Priors;
pub fn estimate(facts: &TaskFacts, priors: &Priors) -> Estimate;
```

The "single" forecast is one worker, one spin-up, no merges between tasks, no conflict
rework, task durations summed. `route` evaluates N = 1..=max_workers and picks:

- `Single` when any holds: critical-path work / total work > 0.7; total work < 3 × spinup_min ×
  task count; max pairwise scope coupling >= max_coupling (default 60); or the best board P50
  is not at least 15% below single P50 after adding `lambda_min_per_mtok` × extra tokens.
- `Skeleton` when the plan has deferred keys and otherwise qualifies as `Board`.
- Otherwise `Board { workers }`, the N minimizing P50 + lambda × tokens.
Each decision appends a human-readable sentence to `reasons`.

```rust
// optimize.rs
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Suggestion { Merge { a: String, b: String, gain_min: f64 },
    Split { key: String, by: SplitBy, gain_min: f64 },
    ToWave0 { key: String, reason: String },
    Serialize { a: String, b: String, coupling: u32 } }
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitBy { Criterion, Contract, Layer }
pub fn improve(tasks: &[crate::plan::PlannedTask], est: &BTreeMap<String, Estimate>,
    churn: &crate::coupling::ChurnStats, contracts: &[String], workers: u32,
    cost: &CostModel) -> Vec<Suggestion>;
```

Merge two tasks on one chain when either is under 0.5 × the median task and the merge does not
lengthen P50; split a critical-path task over 2 × median with >= 4 criteria; move a task whose
scope contains a contract file to wave 0; add a dependency between concurrent tasks whose scope
coupling >= 40. Suggestions only; the agent applies them. `gain_min` is the P50 change from a
deterministic re-simulation (seed fixed).

## 4. Lint and repair (`thrust-core/src/planlint.rs`, `repair.rs`)

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LintCode { CriterionWithoutTest, NoCriteria, ContractsNotFirst, HotFile, CoupledScopes,
    OverBudget, Uncovered, Orphan, MissingInterfaces, InterfaceMismatch, TooSmall, TooLarge }
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity { Error, Warn }
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Lint { pub code: LintCode, pub severity: Severity, pub keys: Vec<String>, pub message: String }
#[derive(Default)]
pub struct LintContext<'a> { pub contracts: &'a [String], pub hot_files: &'a [String],
    pub churn: Option<&'a crate::coupling::ChurnStats>,
    pub estimates: Option<&'a BTreeMap<String, crate::sim::Estimate>>, pub max_tasks: usize }
pub fn lint_plan(plan: &crate::plan::PlanFile, ctx: &LintContext<'_>) -> Vec<Lint>;
```

Rules: a criterion with `test: null` and not `manual` is an error; a task with no criteria is a
warning; a task writing a contract file that is not in wave 0 or does not precede every task
whose scope reads (imports) it is `ContractsNotFirst`; two concurrent tasks writing the same hot
file without a dependency is `HotFile`; concurrent tasks with scope coupling >= 40 is
`CoupledScopes` (warn); more than `max_tasks` (default 32) or estimated total over 8 hours is
`OverBudget`; with `requirements` present, a requirement no task `covers` is `Uncovered` (error)
and a task covering nothing is `Orphan` (warn); a task consuming a signature no earlier task
produces (and that is not already in the tree: the caller passes it as a contract) is
`InterfaceMismatch`; estimate mode < 5 min `TooSmall`, > 120 min `TooLarge`.

```rust
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Fix { pub key: Option<String>, pub what: String }
/// Mechanical fixes only: trim fields; kebab-case keys and rewrite references; drop self and
/// unknown dependencies; dedupe keys with a numeric suffix; normalize scope globs (`\` to `/`,
/// strip `./`, collapse `//`); default `workflowId`; order each SCOPE_CONFLICT pair by adding
/// a dependency from the later task (plan order) to the earlier one when that adds no cycle.
pub fn repair(plan: &mut crate::plan::PlanFile, fold_case: bool) -> Vec<Fix>;
```

CLI: `thrust plan lint <file> [--json]` exits 1 on any error lint; it reads the cached arch map
for contracts, hot files and churn when available. `thrust plan repair <file> [--write] [--json]`
prints fixes and the repaired plan's `check_plan` result. `thrust plan route <file>
[--workers-max N] [--runs N] [--seed N] [--json]` prints the route, P50/P80 per N, critical
path, speedup, reasons and `improve` suggestions. Estimates come from the task's `estimate`,
else `sim::estimate` with priors calibrated from this repo's history (task claim-to-done minutes
from events, and `run_sessions` durations). `max_workers` defaults to 4, capped by `--workers-max`.

## 5. Decisions (`thrust-core/src/clarify.rs`; `service/decision.rs`)

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Touch { Internal, Test, Docs, DependencyManifest, Security, PublicApi, Contract, Schema, Migration }
pub fn classify_path(path: &str, contracts: &[String]) -> Touch;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict { Ask, Flag, Default }
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Asker { Planner, Worker, Headless }
pub struct ClarifyCtx<'a> { pub asker: Asker, pub contracts: &'a [String],
    pub criticality: &'a BTreeMap<String, f64> }
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Classified { pub verdict: Verdict, pub touch: Touch, pub one_way: bool,
    pub score: f64, pub reason: String }
pub fn classify(d: &crate::plan::PlanDecision, ctx: &ClarifyCtx<'_>) -> Classified;
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Topic { Goal, Users, Interfaces, Data, NonGoals, Verify }
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Question { pub id: String, pub text: String, pub default: Option<String>, pub topic: Option<Topic> }
/// Coverage checklist over the request text and the (possibly empty) plan: which topics the
/// request and plan leave open.
pub fn coverage_gaps(request: &str, plan: Option<&crate::plan::PlanFile>) -> Vec<Topic>;
/// At most `max` (5) questions: Ask-verdict decisions first (by score), then gaps.
pub fn intake_questions(gaps: &[Topic], decisions: &[(crate::plan::PlanDecision, Classified)],
    max: usize) -> Vec<Question>;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Depth { Fast, Full }
/// Fast lane: one module touched, no contract touched, estimated total under 60 minutes.
pub fn triage(modules_touched: u32, contracts_touched: u32, est_total_min: f64) -> Depth;
```

Scoring: touch weight (Internal/Test/Docs 1, DependencyManifest/Security 2, PublicApi/
Contract/Schema/Migration 3); one_way = `reversible == Some(false)` or touch weight 3;
p_wrong = 0.5 with no default, else 0.2; blocked share = max criticality of `blocks` keys
(0.5 when unknown); score = p_wrong × weight × (3 if one_way else 1) / (0.5 + blocked share).
Verdict: Planner asks when score >= 1.0, else Default. Worker and Headless never Ask: Flag when
one_way and weight >= 2, else Default. `reason` says why in one sentence.

Service and CLI:

- `thrust decision raise --task <id> --question <q> --option <a> [--option <b>...]
  [--default <a>] [--touch <path>...] [--reversible yes|no] [--json]`. Classifies with the
  caller's role (worker if it holds the task). Default: records the ruling as a task note
  `ADR (proposed): <q> -> <default> | why: <reason>` and prints the choice to proceed with.
  Flag: stores a `decisions` row (status `open`), sends a message to the board's planner inbox,
  and, when one_way, blocks the task with `--until decision:<id>`; prints the decision id.
- `thrust decision answer <id> <choice> [--why <text>]` (planner only): status `answered`, note
  on the task, message to the task's session; the unblock re-check clears `decision:<id>`.
- `thrust decision ls [--board <id>] [--status open|answered|all] [--json]`.
- `thrust-core/src/unblock.rs` gains `Cond::Decision(String)` (`decision:<id>`) and
  `Cond::Board(String)` (`board:<id>`, the board is done or cancelled); `Probe` gains
  `decision_answered(&self, id: &str) -> bool` and `board_settled(&self, id: &str) -> bool`.

## 6. Nesting and the re-evaluation loop (`treecaps.rs`, `subplan.rs`, `reeval.rs`)

```rust
// treecaps.rs
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct TreeLimits { pub max_depth: u32, pub max_children: u32, pub max_descendants: u32 }
impl Default for TreeLimits; // 2, 1, 16
#[derive(Clone, Debug, PartialEq)]
pub struct BoardNode { pub id: String, pub parent_board: Option<String>, pub settled: bool }
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TreeCap { Depth, Children, Descendants, Parent }
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CapRefusal { pub cap: TreeCap, pub detail: String }
/// Depth of a new child of `parent_board` (root = 0), or the cap it would break. Children are
/// counted per parent task (`max_children` unsettled child boards per task).
pub fn check_child_board(nodes: &[BoardNode], parent_board: &str, siblings_of_task: u32,
    limits: &TreeLimits) -> Result<u32, CapRefusal>;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Envelope { pub max_generations: u32, pub max_fix_depth: u32, pub max_added_per_generation: u32 }
impl Default for Envelope; // 5, 3, 8

// subplan.rs
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SubplanCode { CriteriaNotConserved, ScopeEscapes, TooMany, UnderSplit, OverSplit, TooDeep, Invalid }
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SubplanIssue { pub code: SubplanCode, pub keys: Vec<String>, pub message: String }
/// Gates on a deferred node's sub-plan: every node criterion id is in some child's `covers`;
/// every child scope lies inside the node's scope (glob containment; add `scope::within` if absent);
/// at most 8 children; under-split (node has >= 8 criteria and one child) and over-split
/// (a child estimate under 0.25 of the node's); a deferred child beyond `max_depth`;
/// `check_plan` problems other than scope conflicts are `Invalid`.
pub fn check_subplan(node: &crate::plan::PlannedTask, children: &[crate::plan::PlannedTask],
    child_depth: u32, limits: &TreeLimits, fold_case: bool) -> Vec<SubplanIssue>;

// reeval.rs
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Trigger { Landed { task: String }, Red { task: String }, Blocked { task: String },
    Stalled { task: String, minutes: u32 }, ProposalAccepted { task: String } }
#[derive(Clone, Debug, PartialEq)]
pub struct TaskSnap { pub id: String, pub status: crate::state::TaskStatus, pub deps: Vec<String>,
    pub deferred: bool, pub attempts: u32, pub fix_depth: u32, pub has_child_board: bool }
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot { pub tasks: Vec<TaskSnap>, pub generation: u32 }
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Action { Expand { task: String }, Resplit { task: String, reason: String },
    Degrade { task: String, reason: String }, Escalate { task: String, reason: String } }
/// Pure policy, idempotent: the same snapshot and trigger give the same actions, and an action
/// already applied (a deferred task with a child board, a resplit already proposed) is not
/// repeated. Expand: a deferred task whose deps are all done and that has no child board.
/// Resplit (ADaPT): a task Red with attempts >= 2 or Stalled > 90 minutes, fix_depth below the
/// cap. Escalate: fix_depth at the cap. Degrade: generation at the cap (run as one task).
pub fn reeval(s: &Snapshot, t: &Trigger, env: &Envelope) -> Vec<Action>;
```

Schema v8 (append-only): `boards.parent_task_id TEXT`, `boards.depth INTEGER NOT NULL DEFAULT 0`,
`boards.reeval_generation INTEGER NOT NULL DEFAULT 0`; table `arch_cache(repo_key TEXT, tree TEXT,
json TEXT NOT NULL, created_at TEXT NOT NULL, PRIMARY KEY(repo_key, tree))`; table `decisions(id
TEXT PRIMARY KEY, board_id TEXT NOT NULL, task_id TEXT, question TEXT NOT NULL, options TEXT NOT
NULL, default_choice TEXT, verdict TEXT NOT NULL, one_way INTEGER NOT NULL, status TEXT NOT NULL,
answer TEXT, why TEXT, created_at TEXT NOT NULL, answered_at TEXT)`.

Service and CLI:

- `board create <plan> --parent <taskId>`: the parent task must be running and held by the
  caller (or the caller is the parent board's planner); `check_child_board` must pass; the child
  board gets `parent_task_id`, `depth`, and the parent's mode and target. `board context` and
  `board show` report the real `parentTaskId`/`depth`.
- `thrust plan subplan <taskId> <plan>`: the holder of a deferred task submits children;
  `check_subplan` gates; on pass it creates the child board (as above), blocks the parent with
  `--until board:<childId>`, and prints the child board. One rejected retry is allowed; a second
  rejection records `expansion.degraded` and the task proceeds as one task.
- `thrust plan reeval [--board <id>] [--trigger landed:<task>|red:<task>|...] [--apply] [--json]`:
  builds the snapshot, runs `reeval`, prints actions; `--apply` (planner) records each as an
  event and applies it: Expand messages the task's next claimant (board note "sub-plan first");
  Resplit files a proposal (`task propose --update`) for the planner; Escalate sends the
  planner an inbox message; Degrade clears `expand` on the task. Generation +1 per applied run;
  at the cap only Degrade/Escalate are emitted.
- The merge runner (after an item lands) and `task verify` (after a pass or a fail) call
  `Service::reeval_after(board, trigger)` with `--apply` semantics. Errors there are logged as
  events and never fail the merge or verify.

## 7. Prompt, apply and MCP

- `thrust plan prompt [--request <text>] [--board <id>] [--budget N] [--no-intake] [--json]`
  prints the planning brief an agent fills in: the plan-format rules, the required sections
  (Interfaces, Global Constraints, Review Focus, EARS criteria each with a runnable test,
  requirements and `covers`, decisions with defaults, estimates), the planning angles as
  guidance (contracts-first, risk-first, minimal), triage (Fast/Full), the architecture map
  (`render_markdown`, budget default 12000 chars), board state, related tasks
  (`task related --text`), memory hits as paths, and intake questions unless `--no-intake` or
  the caller is a worker or headless session. Untrusted parts are wrapped.
- `thrust plan apply <plan> [--yes] [--json]` picks the target: related open board tasks
  (`related` matcher on titles and scopes) => `add` to that board (new tasks get `--after`
  edges to related unfinished tasks, scopes must be disjoint from running tasks) or `replan`
  when the plan changes pending tasks there; a plan submitted by a worker for its own task =>
  child board (`--parent`); otherwise `new`. Without `--yes` it prints the choice and the exact
  commands; with `--yes` it runs them. A `Single` route creates one task.
- MCP tools (in `mcp/plan.rs`, declared in `mcp/tools.rs`): `map_arch`, `plan_prompt`,
  `plan_lint`, `plan_repair`, `plan_route`, `plan_apply`, `plan_reeval`, `plan_subplan`,
  `decision_raise`, `decision_answer`, `decision_ls`. Each takes the plan as a JSON value (not a
  path) where the CLI takes a file, and returns the CLI's `--json` shape.

## 8. Skills

- New `plugins/thrust-board/skills/plan/SKILL.md` (`thrust-board:plan`): triage, intake
  (skippable), `plan prompt`, draft, `plan repair` + `plan check` + `plan lint` until clean,
  `plan route`, apply the optimizer suggestions it agrees with, `plan apply`. The rules: one
  agent is the default; contracts first; every criterion has a runnable test; ask only what the
  brief's intake lists; record every other choice as a decision with a default.
- `board` skill: plan/new/add route through the plan skill and `plan apply` (existing board
  before new board).
- `board-worker` skill: `decision raise` for open choices (never stop on a two-way door),
  deferred tasks start with a sub-plan (`plan subplan`), ADR notes.
- `docs/plan-format.md` documents the new fields; `cargo xtask sync-skills` updates the skills.

## 9. Testing

Pure modules: unit tests and proptests (pagerank sums to 1; schedule respects deps and worker
count; makespan >= critical path; monte_carlo deterministic per seed; repair is idempotent;
reeval idempotent). Binary: integration tests per command in `crates/thrust/tests/`, using
temp repos (`tests/gitrepo`). E2E (`tests/planner_e2e.rs`): a corpus of at least 20 broken
plans in `tests/fixtures/plans/broken/` where `repair` makes at least 95% pass `check_plan`;
route fixtures where a 2-task chain routes `Single` and 6 independent 40-minute tasks route
`Board`; a scripted reeval scenario (deferred node expands, red twice resplits, cap degrades).
