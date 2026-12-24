# Measurement

`thrust board report [--board <id>] [--compare <board>] [--json]` is the automated retrospective
of one board. It
reads the board's store and, for scope spillover, the gate refusal record beside it: no git, no
transcripts, no network. Any session may run it, and it works on a running board, where open
intervals end at the time of the report (`at`).

This page defines each number in the report, says where it comes from, lists what the store does
not record yet, and describes the paired method for comparing two ways of doing the same work.

## Sources

| Store data | Used for |
|---|---|
| `events` of type `task.status` (`from`, `to`) | task timelines, work minutes without sessions, lost time |
| `events` of type `board.status` | the board's wall time and paused spans |
| `run_sessions`, `run_steps` | sessions, tokens by kind, startup against work, retries |
| `decisions` (`created_at` to `answered_at`) | person waits |
| `task_outcomes` | landed or failed, gate attempts, `fixOf` |
| each task's planned `estimate` (`plan_json`) | estimate error |
| `events` of type `plan.forecast` (`p50`, `p80` in minutes) | forecast against measured wall |
| `runs` (`workers`, start and end) | idle capacity, the workers of the what-ifs |
| `evidence` of kind `verify` with `gate: true`, red | red gate classes |
| `evidence` of kind `test`, `verify` (not `gate`) and `merge` with `flaky`; `gate_steps` of step `base`; `observed` events `stop-check`, `stop-check-pass` | integration drift |
| `events` of type `board.edited` (`widened`); `task_proposals` of held tasks; `gate-refusals.jsonl` beside the DB (the one file) | scope spillover |
| `judge_shadow` rows of subject `verifier.task` | the shadow verifier section (absent without rows) |
| `test_results` of the board's merge items | the flaky quarantine list |
| `gate_rules` not revoked | gate rules in force |

## Board numbers

- **wallMin**: minutes from the board's first move to `running` until it ended (`done` or
  `cancelled`), else until `at`. `null` when the board never started.
- **totals**: the outcome totals: tasks landed and failed, gate attempts, items retried at the
  gate, and the spend recorded in each outcome.
- **tokens**: the headless sessions of the board, summed (see [Tokens](#tokens)).
- **fix**: the fix share (see [Fix share](#fix-share)).
- **lost**: task-minutes lost by cause, summed over the tasks (see [Lost time](#lost-time)).
- **estimate**: estimate error over done tasks that have an estimate (see
  [Estimate error](#estimate-error)).
- **tasks**: one entry per task, in board order.
- **forecast**, **idle**, **counterfactuals**, **cache**, **reds**, **drift**, **spillover**,
  **quarantine**, **gateRules**, **context**: see the sections below. **verifier** is present
  only when the shadow verifier ran (see below). **comparison** is set only with `--compare`.

## Task numbers

- **timeline**: the task's statuses in order, each with the time it started (`at`) and its
  minutes (`min`). The first segment starts at the task's creation in the status its first event
  moved it from. `done` and `cancelled` end the timeline and have 0 minutes; any other last
  segment runs until `at`.
- **workMin**: minutes of the task's headless sessions (each from start to end, a running
  session to `at`), retries included. A task without sessions uses its minutes in `running` per
  its timeline. This matches how `plan route` calibrates its priors.
- **outcome**, **attempts**: from the task's outcome record, when it has one.
- **fix**: the task is a fix task: its key is `<key>-fix-<n>` or its outcome has a `fixOf`.

## Tokens

Each headless session records tokens in and out (`run_sessions.tokens_in`, `tokens_out`) and its
cost.

- **input**: the whole prompt side: uncached input, cache reads and cache writes.
- **output**: output tokens.
- **cacheRead**, **cacheCreation**: the parts of `input` read from and written to the prompt
  cache. The runner sees both in the stream but `run_sessions` does not store them yet; the report
  reads them from `run_sessions.cache_read_tokens` and `cache_creation_tokens` when those columns
  exist and reports `null` otherwise. When any session lacks them they are `null` for the whole
  sum, since a partial sum over a full `input` would understate the rate.
- **cacheReadRate**: `cacheRead / input`. A high rate means sessions reuse their prompt, which
  is cheaper and faster per token.
- **startup**, **work**: a session's startup is the time before its first tool step. Its startup
  tokens are its tokens (input plus output) times that time's share of the session; the rest are
  work tokens. This is the same share `plan route` uses for its spin-up cost. Only sessions that
  ended and whose first tool step is still stored are measured: `run_steps` keeps the newest 40
  steps per session, so in a session with 40 kept steps the first one may be gone and the session
  is left out. **startupSessions** of **sessions** were measured; startup and work sum over those
  only.
- **costUsd**: the sum of the costs the sessions reported. A session reports its cost only when it
  finishes, so one that was stopped (low memory, a limit, a kill) has tokens and no cost.
- **costEstimatedUsd**: the likely cost of those ended sessions, over **costEstimatedSessions** of
  them; it is never part of costUsd. Each one's tokens, weighted by relative price (output 5x,
  cache writes 1.25x, cache reads 0.1x), times the median cost per weighted token of the same
  model's costed sessions on this machine (at least 3). A stopped session's last output may be
  uncounted, so it can run low.
- **costUnknownSessions**: ended sessions with tokens and neither: no recorded model or cache
  split, or too few costed sessions of that model.

## Fix share

A fix task is work the gate sent back: a red or a conflict that the merge runner turned into
`<key>-fix-<n>`. The fix share is what those tasks took of the board:

- **fixTasks**: how many tasks are fix tasks.
- **tokens**: fix-task tokens (input plus output) over all task tokens.
- **minutes**: fix-task work minutes over all work minutes.

A rising fix share means more work is redone after the gate, so check plans, contracts and
the fast `check` before the merge.

## Lost time

Lost time is time a task was in the system without being worked on or finished. It is counted in
**task-minutes**: two tasks waiting for 10 minutes each are 20. Each status maps to a cause:

| Cause | Counted from |
|---|---|
| `queue` | `ready` or `queued`: dependencies done, no worker yet |
| `blocked` | `blocked` |
| `failed` | `failed`, until a retry |
| `merge` | `review`: the merge queue, the gate and its retries |
| `retry` | headless sessions that ended without finishing (any outcome but `done`: a crash, a plan limit, a timeout), from start to end |

`pending` (waiting for dependencies), `running`, `done` and `cancelled` are not lost.

**Person waits are subtracted.** A minute while a decision on the task, or a decision on the
whole board, is open (from `created_at` to `answered_at`, or to `at` when unanswered) is a
minute spent waiting for a person, not lost by the system. Such minutes leave their cause and go
to **personWait**. Of the remaining minutes, those while the board was paused go to **paused**.
So each lost minute goes to exactly one of the causes, `paused` or `personWait`, and
**total** is the sum of the causes and `paused`, without `personWait`.

`retry` sessions usually overlap `running`, which is not lost, so they rarely overlap another
cause. The store does not tell a person's pause from the runner's plan-limit pause, so both count
as `paused`.

## Estimate error

A planned task may carry `estimate: {low, mode, high}` in minutes. For each **done** task with an
estimate and work minutes:

- **estimateErrorPct** (per task): `(workMin - mode) / mode`, in percent. Positive means it took
  longer than planned.
- **ratio** (board): the sum of work minutes over the sum of estimates. Above 1 the plan was
  optimistic.
- **meanAbsPct** (board): the mean of the tasks' `|estimateErrorPct|`.

The board-level `estimateMin` and `actualMin` are the two sums.

## Forecast against measured wall

`plan apply` records the plan-time forecast as a `plan.forecast` event (`p50`, `p80`, minutes).
**forecast** shows the last one beside **measuredMin** (the board's `wallMin`), **errorPct**
(`(measured - p50) / p50` in percent, positive when slower than forecast) and **withinP80**.
Boards created before the event existed have no forecast: the field is `null` and the text line
is left out. The per-task estimate error is in [Estimate error](#estimate-error).

## Idle capacity

The runner's capacity is each capped run's configured workers times its minutes, in
**worker-minutes**. A run that never closed counts until the board ended, else until `at`.
The database stores uncapped runs as `runs.workers = 0` and excludes them from idle-capacity
totals. `thrust run --json` reports `workersMax: null` for an uncapped run.
**busyMin** is the worker-minutes a headless session ran (at most the capacity at any moment).
Each idle worker-minute goes to one cause:

| Cause | When |
|---|---|
| `paused` | the board was paused |
| `admissionBound` | a task was `ready` or `queued` but did not start: memory admission, build slots, plan limits or the runner's own pacing held it back |
| `dagBound` | nothing was ready: the dependency graph held the work back |

When fewer tasks are ready than workers are idle, the rest of the idle workers are dag-bound. A
large `dagBound` asks for a wider plan (fewer, looser edges); a large `admissionBound` asks for
more memory per worker or fewer workers.

## Counterfactuals

The simulator (`thrust_core::sim::list_schedule`, the one `plan route` uses) runs the board's
tasks again on their **real durations**: each task's `workMin`, else its estimate's mode, else 0.
Cancelled tasks and edges to them are left out, conflicts count as 0. The spin-up per session is
the board's measured mean (the time to the first tool step and the startup tokens of the measured
sessions), else the simulator's defaults; the merge gate is the simulator's 3 minutes.
**baselineMin** is that simulation with the largest configured worker cap or observed
concurrency during an uncapped run, with a minimum of one worker. Each counterfactual compares a changed board with the baseline, so the model's own error
mostly cancels:

- **fuse**: every task under 15 work minutes joins another: one with a single dependency joins
  that dependency's task, ones without dependencies join each other in pairs. Each task fused
  away saves one session's spin-up tokens.
- **split**: every task on the critical path with 45 or more work minutes (L or XL) becomes two
  halves of half the time that run in parallel; its dependents wait for both. Each split costs
  one more spin-up (negative tokens saved).
- **workers**: the same board with 1 or 2 workers more or fewer (never under 1). Tokens do not
  change.

Each item has **makespanMin**, **deltaMin** (`makespan - baseline`, negative is faster) and
**tokensSaved**. Kinds with nothing to change (no short task to fuse, no large critical task) are
left out. These are what-ifs on one run's durations: a fused task may take longer than the sum of
its parts, and a split task rarely halves cleanly. Treat a large delta as a lead for the next
plan, not a promise.

## Cache by prompt prefix and gap

The prompt cache lives about 5 minutes, and only a session that starts with the same prompt
prefix can read it. **cache.byPrefix** groups the sessions by `run_sessions.prompt_prefix_hash`, which the runner
sets when it spawns a session (store v16): a hash of the task part of the first prompt, without the
worktree path, the session id and the context sections, so the sessions of one task share it.
Sessions from before v16, or from a store without the column, are `unrecorded`.
**cache.byGap** groups them by the gap since an earlier session with the same prefix last held the
cache: `first` (no earlier session), `under5m` (another was running at the start, or ended less
than 5 minutes before) and `over5m`. Each group has its **sessions**, the **measured** ones with
recorded cache reads, their **input** and **cacheRead**, and **rate** (`cacheRead / input`). A low
`under5m` rate means the prefix is not stable; a large `over5m` group means sessions start too far
apart for the cache to help.

## Context by size decile

**context** asks whether sessions do worse as their context grows. Its sessions are the board's
headless sessions with a recorded peak context (`run_sessions.peak_ctx_tokens`, store v13):
**known** counts them, **unknown** counts those where it is NULL (never read as 0). They are
ranked by peak context and cut into ten equal-count buckets; a session at rank `i` of `n` goes
in decile `i * 10 / n + 1`, and empty deciles (fewer than ten sessions) are left out. Each
decile has its **sessions**, the peak-context range **ctxMin**-**ctxMax** in tokens, and:

- **turns** and **wastedTurns**: assistant turns (`run_sessions.turns`) and wasted tool calls
  (the session's stored usage, see the outcome ledger) summed over the decile's sessions that
  record both; `null` when none does.
- **wastedRate**: `wastedTurns / turns`, `null` when unknown.
- **redRate**: the share of the decile's sessions whose task had at least one red gate run.

A wasted rate or red rate that rises with the decile says long contexts hurt; with few sessions
per decile, read it as a hint, not a result.

## Red gate classes

Each red gate verify run of the board's tasks (the `verify` evidence the merge gate writes, not
the base check of the target) gets one class from its output tail, in this order:

| Class | When |
|---|---|
| `unknown` | a cached red, or no output kept |
| `infra` | the output names an environment failure: `os error`, a missing path or file, a file in use or locked, access denied, no space, a timeout or refused connection |
| `format` | a format check: `Diff in`, `rustfmt`, `cargo fmt`, `prettier`, `would reformat`, `gofmt` |
| `ownTest` | tests panicked, all in files inside the task's write scope |
| `outsideScope` | a test panicked in a file outside the task's write scope: a test that pins behavior the task changed |
| `semantic` | anything else: a compile error, a lint, a failure without a location |

Only `semantic` and `ownTest` reds are the task's own work; the rest point at the environment,
the formatting step or the scope. A board with many `format` reds should set a fast `check` with
the formatter; many `infra` reds point at shared target dirs or stale paths; many
`outsideScope` reds ask for wider scopes. The classes read text and can be wrong: the list
(**reds.list**, oldest first, with task id and time) lets a person check them.

## Integration drift

**drift** counts tasks that were fine alone and red once joined: their own checks were green
before the merge gate, and the gate's verify on the joined tree (the branch rebased on the
target) went red. It says how much a plan's tasks break each other, apart from tasks that were
never green.

For each task that is not a fix task and has a gate verify run (**gated**):

- **own check**: the task's last own check before its first gate run: a `test` evidence (a test
  command the worker ran), a `verify` evidence that is not the gate's (`task verify`), or the
  headless Stop-hook check (`stop-check` blocked it, `stop-check-pass` passed it). It is green
  when the last of these passed. A task with none, or whose last one failed, is not drift.
  **ownGreen** counts the green ones.
- **red gate**: a red gate verify run is a red gate unless the same tree (`sha`) went green on a
  rerun (flaky), or the target's base check that followed it was red too (the target is broken;
  **baseRed** counts the own-green tasks with only such reds). Everything else is **drifted**.

**rate** is `drifted / gated`. Each drifted task gets the [red gate class](#red-gate-classes) of
the run that decided its gate (its last red run on that tree), so the split shows what kind of
drift it was: `semantic` and `ownTest` are code that does not fit together, `outsideScope` a
test that pins behavior another task changed, while `infra`, `format` and `unknown` (a cached
red) are not semantic drift and are listed apart. **byClass** has the counts, **list** each
drifted task (`taskId`, `key`, `at` of its first red run, `class`, and the `ownCheck` kind that
was green). Each task of the report carries **drifted**: `true`, `false`, or `null` before the
gate (and for fix tasks). A format red that the formatter then fixed still counts, as `format`.

The text report prints one line, with the task ids and classes below it; keys stay in the
untrusted block. `--compare` adds the `integrationDrift` metric (below).

## Scope spillover

**spillover** says how often work went outside the write scope a task was given, so a planner
can tell scopes that were drawn too narrow. It counts three signals, one event each:

- **refusals**: the PreToolUse gate denied a write "outside the writeScope of task `<id>`". They
  come from the gate refusal record (`gate-refusals.jsonl` beside the DB, what `thrust gate
  refusals` groups), the one source that is not in the store. Only denials that name a task of
  the board count; an undecided call, a protected path or a shared manifest does not. A worker
  that retries a refused write is refused each time, and each time counts.
- **proposals**: a task proposal (`task propose`) from a task the worker holds whose scope cites
  entries the task's own scope does not cover: a follow-up task (`add`), or an update of the
  task's own scope. An entry is outside when the task's scope does not list it and, for a plain
  path, does not match it; a glob that is not listed counts as outside. A proposal counts once,
  however many entries it cites. An accepted update is not counted (it is a widening, below), nor
  is a proposal about another task.
- **widenings**: a running task's scope grew (`widened` in `board.edited` events: `task update
  --scope`, `board edit`, a granted scope request). `task amend` adds a note and is not one. A
  scope request that was granted is a widening, and one that was not follows the refusal of the
  write it asked for, so requests have no signal of their own.

**tasks** is the denominator: the tasks that started (were `running` at some point), plus any
task with an event. Fix tasks count like the others. **total** is the three summed, **affected**
the tasks with at least one, and **rate** is `total / tasks`, events per started task. **topPaths**
are the most cited paths (up to 10) with how many times and by how many tasks (**count**,
**tasks**): a refusal cites its file made relative to the task's worktree or the repo's checkout
(for a shell command, the `--path` hint in the denial's reason; with neither it counts but cites
nothing), a widening or proposal the glob or path it named. A path many tasks cite is a file no
scope covers. Paths are repo-relative with `/` and not hashed.

Each task of the report carries **spillover**: its **refusals**, **proposals**, **widenings**,
**total** and its most cited **paths** (up to 5), or `null` for a task that never started and
has no event. The text report prints one line, `spill <n>` on a task with events, and the paths
inside the untrusted block. `--compare` adds the `scopeSpillover` metric (below).

## Shadow verifier

**verifier** is present only when the opt-in shadow verifier recorded a run
([operations.md](operations.md#fresh-read-only-verifier-shadow)); without one the report is what it
was, in text and in `--json`. It says what a fresh read-only session thought of each gated task's
diff, beside what the gate decided. It changes nothing on the board.

- **runs**: runs recorded, each a verdict or an error. **pass**, **fail** and **unsure** count the
  verdicts; **errors** the runs with none (the CLI failed or timed out, or answered outside the
  schema). **meanS** is the mean wall time of a run in seconds; **costUsd** the sum of the cost
  the CLI reported, over the runs that reported one (`null` if none did).
- **score**: over tasks (fix tasks left out) with a verdict, each task's **first** verdict against
  its first gate. A task is *red* when its outcome is `failed` or it needed more than one gate
  attempt, *green* when it landed on the first; `fail` is *flagged*, `pass` and `unsure` are
  *clear*. **flaggedRed** and **clearGreen** are the two agreements; **flaggedGreen** is a task the
  verifier flagged and the gate let through (a false alarm, or a defect the gate cannot see) and
  **clearRed** one it cleared and the gate did not (a miss, though a red may be infra and not the
  task's fault: read it with the red classes). **decided** counts the tasks scored, **pending**
  those with a verdict and no outcome yet.
- **list**: every run in the order it was recorded: the task, the time, the **verdict** (`pass`,
  `fail`, `unsure` or `error`), the model's one-sentence **reason**, the **unmet** criteria ids it
  named, the **error** of a run with no verdict, and the **model**, **ms** and whether the diff
  was **cut** to fit the prompt. A task of the report carries **verifier**, its latest run's
  verdict, when it has one.

A task is asked about once per branch head: a requeue of the same head does not run a second
session, a fix commit does. The text report prints one line, a second one for the score, and
`verifier <verdict>` on a task; the reasons, being the model's words, go in the untrusted block.
A handful of verdicts says little: judge it over many boards, with the `thrust-verifier` arm of
[eval.md](eval.md) paired against `thrust-2`.

## Quarantine and gate rules

- **quarantine**: tests that failed and passed in the same gate (same merge item and attempt),
  newest first, with the task of their latest such gate and how many gates they flaked in. These
  are the candidates to quarantine or fix; a test that failed in one attempt and passed in a later
  one is not listed, since the code changed between them.
- **gateRules**: learned gate rules in force (not revoked) for the board's repo: keyed by its
  root, or by a repo key its tasks' judged calls used. Each has its command **shape**, **verdict**,
  **source**, **kind** (`pinned` when its source says a person pinned it, else `promoted`) and its
  evidence (**cleanRuns**, **tasks**, **strikes**).

Test names and command shapes are process text: the text output prints them only inside the
untrusted block.

## Comparing two boards: `--compare`

`thrust board report --board <B> --compare <A>` adds **comparison**: a paired comparison of B
against A, task by task. A pair is a task of B and the task of A with the same key (fix tasks left
out), so run the same plan twice. Per pair, the difference is B minus A of:

| Metric | Per task | Better |
|---|---|---|
| `landedFirstTry` | 1 when it landed with 1 gate attempt, else 0; pairs where both have an outcome | higher |
| `costPerLanded` | its sessions' cost in USD; pairs where both landed and both costs are known | lower |
| `queueWaitMin` | its lost `queue` minutes | lower |
| `integrationDrift` | 1 when the task drifted (see [Integration drift](#integration-drift)), else 0; pairs where both reached the gate's verify | lower |
| `scopeSpillover` | its spillover events (see [Scope spillover](#scope-spillover)); pairs where both started | lower |

Each metric reports the **medianDiff** of the pairs and a **bootstrap 95% confidence interval**:
2000 resamples of the pairs with replacement, the median of each, and the 2.5th and 97.5th
percentiles of those medians. The generator is seeded with a fixed **seed**, so the same boards
give the same interval. The **verdict** is `improved` (or `worse`) only when the interval excludes
zero on the better (or worse) side, `no difference` otherwise, and `too few pairs` under 3 pairs.
A board run once per arm still varies a lot between runs: prefer the paired method below across
several runs before acting on one comparison.

## Known gaps

- Cache reads and writes are columns of `run_sessions` since store v13, `null` until the runner
  fills them (see [Tokens](#tokens)). The prompt prefix hash is stored from v16 on: older sessions
  stay `unrecorded`. It covers the task part of the prompt only, not the model or the CLI's own
  system prompt and tools, which are the same for every worker of a run.
- Startup is measured only on sessions with fewer than 40 tool steps.
- Merge items do not record when they started waiting for approval, so `merge_approval: manual`
  waits count as `merge`, not as person waits.

## Comparing two runs: the paired method

Use the report to compare two ways of doing the same work: two thrust versions, a board against
one session, two worker counts, or two planners. Runs vary a lot, because model output,
API latency and cache state all change between runs. So a single run per arm shows mostly
noise. Pair the runs so that each comparison holds everything but the change fixed.

1. **Fix the work.** Pick a set of tasks with a clear check: the same plan file (or the same
   request for a planner comparison), on the same base commit. Each pair runs it on a fresh clone
   of that commit.
2. **Run both arms back to back.** A pair is one run of arm A and one of arm B, close together
   in time and on the same machine, with the same `THRUST_` settings except the one under test.
   Alternate which arm goes first from pair to pair (ABBA...), so drift in API latency or cache
   warmth does not favor one arm.
3. **Keep the boards apart.** Each run uses its own `THRUST_BOARD_DB` (or its own repo), so
   neither board reads the other's history. This matters because priors and spin-up are calibrated
   from the repo's done tasks.
4. **Collect the reports.** After each run, save
   `thrust board report --board <id> --json` together with the arm, the pair number and the order.
5. **Compare within pairs.** For each metric, take the difference B - A per pair (or the log of
   the ratio B / A, for metrics that scale, like tokens and minutes). Report the median
   difference and its spread over the pairs, not the difference of the two arms' means.
6. **Judge with a paired test.** With n pairs, count the pairs where B beat A. A sign test (or a
   Wilcoxon signed-rank test on the differences) says how likely that count is by chance. With
   fewer than about 6 pairs, report the numbers and do not draw a conclusion.
7. **Check the work landed.** Compare only pairs where both arms landed the same tasks
   (`totals.landed`, `totals.failed`). An arm that is cheaper because it failed a task did not win.

Metrics that compare well across arms: `wallMin`, `tokens.input + tokens.output`,
`tokens.costUsd`, `tokens.cacheReadRate`, the startup share `startup / (startup + work)`,
`fix.tokens`, `lost.total` and `lost.personWait` (a person's time is a cost of its own), and
`estimate.ratio` when comparing planners. Read `lost` causes as an explanation of a
`wallMin` difference, not as an independent result.

The hook-latency A/B in [BENCHMARKS.md](BENCHMARKS.md) used the same pairing for a smaller
question: alternating builds on a busy machine.

## The plan scaffold: is it worth keeping

The plan scaffold (ADR 0002, off by default) lands a checked `chore(scaffold)` commit of stubs,
module wiring and placeholder tests before a board starts, so a consumer that only needs a
producer's signature to compile needs no dependency edge. Each outcome record's fingerprint
carries `planScaffold` (true when the board's scaffold landed, from the `scaffolds` table), so
boards with it on and off can be told apart and paired.

Metrics, per board, scaffold on against off:

- **critical path**: `board replay <board> --policy drop=compile`. The `recorded` report keeps
  every edge, the `variant` drops the compile-only ones (a consume whose every signature needs
  only `compile`); `criticalPathMin` is the longest chain by work plus gate, `criticalPath` its
  task keys. On a scaffold board those edges come off when the scaffold lands, so its own recorded critical
  path is the "on" number.
- **red rate**: red gate verifies per landed task (`reds` and `totals` in the report), and the
  fix share. A stub that compiles but panics shows up here.
- **wiring conflicts**: merge conflicts on module, manifest and registration files (`lost`
  causes, red classes).
- **wall**: `wallMin`, paired as above.

Kill criterion: keep the scaffold only if the critical path drops by 20% or more and the red rate
does not rise; otherwise turn it off and remove it.

The replay over stored boards (2026-12-17, `drop=none` against `drop=compile`, recorded worker
count, serial gate):

| Board | Tasks | Edges | Compile-only | Critical path (min) | Makespan (min) |
|---|---|---|---|---|---|
| Planner core | 27 | 32 | 0 | 306.2 -> 306.2 | 340.6 -> 340.6 |
| Tuning board 1 | 21 | 17 | 6 | 128.9 -> 107.5 (-17%) | 247.6 -> 246.3 |

Planner core's plan had no `interfaces`, so no edge is compile-only and the scaffold could not
have helped it; dropping every edge (the upper bound) gives 179.2 minutes (-41%). Tuning board 1
just misses the 20% bar on edges alone, and its makespan barely moves because three workers, not
the chain, bounded it. `tests/scaffold_e2e.rs` runs the scaffold end to end on a 3-task fixture:
two consumers run in parallel and all three land with no wiring conflict.
