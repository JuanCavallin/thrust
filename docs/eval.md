# Eval

`cargo xtask eval` compares two or more configs (arms) on a fixed task set, in pairs, and says
how sure the comparison is. One run of one arm is mostly noise ([measurement.md](measurement.md));
eval is the paired method made repeatable.

```
cargo xtask eval --fingerprint A,B[,C...] --runs N --budget <usd>
                 [--corpus history|fixtures|all] [--task <id>]... [--out <dir>] [--thrust <exe>]
cargo xtask eval --dry-run [--screen [--stability N]] [--corpus ...] [--thrust <exe>]
```

It spends plan usage (except the `oracle` and `noop` arms), so it is never part of CI.

## The task set

Two corpora; `--corpus` picks one or both (default both), `--task` narrows to some ids.

- **history** (`eval/history/<key>/`): work thrust itself did, replayed. Each task is one
  landed board task: `task.json` holds the base commit (the parent of the landing), the merge
  commit, the hidden test files (the test files the landing added or changed, taken from the
  merge commit) and the test commands (the test targets the landing added); `plan.json` is the
  task's own plan, without dependencies; `request.md` is the same work as one prompt. A task is
  in the set when its tests fail at the base and pass at the merge 3 of 3 times
  (`--dry-run --screen`).
- **fixtures** (`tools/bench/fixtures/<name>/`, schema v2, [FIXTURES.md](../tools/bench/FIXTURES.md)):
  small repos stratified by critical-path share, per-task work and scope coupling, with an
  expected route: clear-board, clear-single, boundary, trap and long cases. v1 fixtures are left
  out.

A task id is `history/<key>` or `fixtures/<name>`.

## Arms

`eval/arms.json` names the arms. `kind` is `native` (one `claude -p` session on request.md, with
the bench isolation), `thrust` (a board on plan.json with `workers`), `auto` (what
`thrust plan route` picks), `oracle` (the reference: fixture `solution/` or the merge commit),
`noop` (nothing) or `planner` (plans a history task instead of doing it; see
[Planner replay](#planner-replay-tier-1)). `effort`, `model`, `thrust` (a binary) and `env` complete the config.
A `thrust` arm may name a `mode` (`default`, `overnight`, `thrifty` or `turbo`). The board
runs with `thrust run --mode`, and the preset applies unless the arm also specifies `workers`
or sets `THRUST_CONTINUATION`. Use `thrust-overnight` and `thrust-thrifty` to compare
continuation at one worker, or `thrust-default` and `thrust-turbo` to compare the worker
policies with continuation off. See [execution modes](operations.md#execution-modes). An arm's
fingerprint is a hash of its config without the description; `--fingerprint` takes arm names (or
fingerprint prefixes). `thrust-verifier` is `thrust-2` with `THRUST_VERIFIER=shadow` in its `env`:
a fresh read-only session reviews each gated task's diff against its criteria
([operations.md](operations.md#fresh-read-only-verifier-shadow)) and changes nothing, so the pair
should land the same tasks. Each cell's `report.json` has the verdicts and how they line up with the
gate (`verifier`, [measurement.md](measurement.md#shadow-verifier)), and the sessions' cost is added
to the arm's cost.

Compare arms that differ in one setting. When two arms differ in more than one, the report
prints `UNLIKE` and the keys: a difference cannot be pinned on one of them. Arms marked
`pending` wait on a setting that does not exist yet and are refused.

Compare `thrust-default`, `thrust-adaptive-shadow` and `thrust-adaptive` on the same
multi-task fixtures to evaluate live routing. These arms all start from the fixture's
task graph and use the same worker preset. The cell's board DB retains
`route.admission` and `route.merge` events. Compare elapsed time, worker tokens,
first-pass landing and hidden-test pass rates before enabling the new policy broadly.

`oracle` against `noop` runs the whole harness without a model: every task should land on one
and fail on the other.

## A cell

Each (task, run, arm) cell:

1. Starts from a fresh git repo on `main`: the fixture's `repo/`, or the base commit's tree with
   no history (the merge commit is not reachable from it).
2. Runs the arm. Every child gets the environment minus billing variables (the list in
   `crates/thrust/src/proc/mod.rs`), so sessions run on the user's own login, never an API key.
   The fixture's `caps.maxWallSec` stops it.
3. Copies the hidden tests in from pristine (the fixture's `hidden/`, or the files at the merge
   commit), over anything the agent wrote, and runs them: on the repo, or after a board run on a
   checkout of `main`.

A native session's tool calls are scanned for hidden-test paths (or the merge commit); a hit
counts as a leak in the report.

## Failure taxonomy

| Status | Meaning | Counted |
|---|---|---|
| `landed` | every hidden test passes | yes |
| `failed` | some hidden test fails | yes |
| `timeout` | the wall cap stopped the arm | yes |
| `over_cost` | the arm spent more than `caps.maxCostUsd` | yes |
| `infra` | plan limit, API error, out of memory, a daemon or spawn failure, a harness error | no |

Agent failures, timeouts and caps stay in the denominator. A pair with an infra fault is rerun
as a whole, up to 3 attempts; a pair still faulty after that is reported as infra and left out
of the paired numbers.

## Resume and the run lock

`<out>/lock.json` holds the arm fingerprints, `--runs` and a hash of every task directory. A
second run on the same `--out` resumes: finished cells are skipped and unfinished ones rerun
whole. A changed arm, run count or task is refused, naming what changed; use a new `--out`.
Results are `<out>/cells.jsonl` (one line per cell attempt) and `<out>/report.json`.
`--budget` stops new cells once the recorded spend reaches it.

## The report

Per arm: cells, landed, pass rate (landed over counted cells), mean wall time, cost, cost per
landed task, cost per passing hidden test, infra faults, timeouts, leaks.

Per pair of arms (each against the first), on the (task, run) pairs where both have a counted
cell: the mean difference of pass (0 or 1), wall seconds and cost, each with

- a 95% paired bootstrap interval (2000 resamples, fixed seed),
- the exact two-sided sign test,
- Wilcoxon's signed-rank test (exact up to 30 pairs, normal approximation above),
- the floor p-value: the smallest p-value the sample could give at all (`2 / 2^n`). Above 0.05
  the sample cannot detect anything, whatever the arms do.

Under 6 pairs the report draws no conclusion. A setting is promoted (task tuning-registry) only
with at least 6 pairs and an interval that excludes zero.

With an `auto` arm, the report also counts misroutes against each task's expected route and
route regret: auto's mean wall against the best arm's, correct within the task's tolerance (10%
by default), not exact argmin. Zero misroutes in 16 tasks certifies only about 83% route
accuracy at 95% confidence (`0.05^(1/16)`); the report prints the bound for its own count.

## Dry run

`--dry-run` runs no agent:

- every arm in `eval/arms.json` parses; the `--fingerprint` names exist;
- each history task's commits exist, the base is an ancestor of the merge, each hidden file is
  in the merge commit, the plan has a key, title and acceptance, the request is not empty;
- `node tools/bench/check.mjs` validates the fixtures (hidden tests pass on the reference
  solution and fail on the untouched repo); without node this step is skipped and says so;
- with a thrust binary (`--thrust`, else `target/release/thrust`), `thrust plan route` runs on
  each fixture's plan and is compared with its expected route (informational);
- with a `planner` arm named in `--fingerprint`, each history task's own `plan.json` stands in
  for the model and goes through the rest of the replay (brief, repair, lint, score against the
  merge diff) and its measures print. A plan that is not valid, or a thrust step that fails, is
  a problem with the set; the numbers are informational. It runs no model and spends nothing.

`--screen` also builds each history task at its base (hidden tests copied in) and merge commits:
the tests must fail at the base and pass at the merge `--stability` times (default 3). It builds
the workspace at each commit, so give it a `CARGO_TARGET_DIR` of its own.

## Planner replay (Tier 1)

A plan is judged without running its tasks: its write scopes against the files a real landing
changed. The scorer is pure (`thrust-core::planscore`) and has its own command:

```
thrust plan score --plan <plan.json> --diff-files <file|-> [--json]
```

`--diff-files` is `git diff --name-only --no-renames <base> <merge>` (one path per line, or
`-z`; `-` reads stdin). Run it in a checkout of the landing's base commit: the architecture map
there gives the contract files, the hot files and the tree. Outside a repository it scores
scopes alone. The plan must pass `plan check`; the file is never changed.

| Measure | Meaning |
|---|---|
| recall, spillover | changed files some task's scope covers, over changed files; the rest is spillover (changed files in no scope) |
| precision | the share of the files the scopes declare that were changed: over the base tree's files and the changed ones when there is a map (`precisionBasis` `files`), else over scope entries that matched a changed file (`entries`) |
| collisions | changed files covered by two or more tasks with no dependency path between them: tasks that can run in the same wave |
| barriers | changed hub files the plan leaves unordered: a contract (`CONTRACTS_NOT_FIRST`: its writer is not in wave 0 or does not precede a reader) or a hot file (`HOT_FILE`: two concurrent writers). A contract an `interfaces.spec` entry stubs (`at`) is skipped: the scaffold lands first |

`clean` means something changed and nothing spilled, collided or lacked a barrier. Read the
rates, not one landing: a landing is one sample of what the work needed, and every changed file
counts (lockfiles and docs included), so a plan that is right can still show spillover. A scope
broader than the landing costs precision and risks a collision; a narrower one costs recall.

### The `planner` arm

`kind: planner` (arms `planner`, `planner-low`) replays each history task as a planning
exercise, on the history corpus only and against other planner arms only (a plan has no hidden
tests to pass). Per cell, with `--thrust` (or `target/release/thrust`):

1. A clone of the repo at the base commit, with its history up to there, builds the brief
   (`thrust plan prompt --request <request.md>`): the architecture map's hot files and
   couplings need the history. The model never sees this clone.
2. One `claude -p` session, with the arm's `effort` and `model`, the billing variables
   stripped and only Read, Glob and Grep, runs in the usual fresh repo (no history past the
   base). It gets the brief and answers with the plan file as one JSON object. A reply that
   holds no plan is a measurement (`valid: false`), not an infra fault.
3. `thrust plan repair --write` fixes the plan mechanically; a plan that still fails `plan
   check` is `valid: false`. `plan lint` counts are recorded (informational).
4. `thrust plan score` scores the plan against `git diff --name-only --no-renames <base>
   <merge>`, in the clone.

The cell is `landed` when the replay is clean (valid, no spillover, no collision, no missing
barrier), so the report's pass rate and paired intervals read as "plans that would not have
spilled or collided". The `planner` object of each cell, and the report's per-arm line, carry
the rates: valid plans, and over the valid ones the mean recall, precision, spillover rate,
collisions and barriers. Cost is the planning session's. Everything but step 2 is plain
thrust, so a plan can be scored by hand from the files kept in the cell
(`<out>/cells/<task>/<run>-<arm>/planner/`: `brief.md`, `plan.json`, `diff.txt`, `score.json`,
`planner.stream.jsonl`).

Not covered: the replay scores scopes and order, not whether the tasks would pass; one landing
is one sample of what the work needed; and a hot file needs the repo's history to be known, so
a repo clone without it scores no hot-file barriers.

## Planner optimization and training

Use the [planner RL workflow](../tools/planner-rl/README.md) to export portable
replay tasks, rescore saved completions, tune the GEPA baseline, and train and
evaluate planner adapters on HiPerGator.

Pair `planner` with `planner-stripped` to measure how filenames in the curated
history requests affect replay scores.

## Sources

terminal-bench (oracle and no-op checks, whole-cell reruns), SWE-bench (FAIL_TO_PASS and
PASS_TO_PASS, tests copied in after the agent stops), nanoeval (run locks, resume without config
drift), tau-bench (infra faults told from agent failures). Full sources:
[research/task-creation.md](research/task-creation.md).
