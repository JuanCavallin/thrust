# Measurement

`thrust board report [--board <id>] [--json]` is the automated retrospective of one board. It
reads the board's store and nothing else: no git, no transcripts, no network. Any session may run
it, and it works on a running board, where open intervals end at the time of the report (`at`).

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
- **costUsd**: the sum of the known session costs.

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

## Known gaps

- Cache reads and writes are not stored per session yet (see [Tokens](#tokens)).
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
