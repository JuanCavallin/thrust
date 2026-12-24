# Evidence loop: thrust learns from its runs and acts on it

Status: approved by the user on 2026-12-22, including the same-account safety assumption. The "Settings model"
and "What exists already" sections and project 0 were added after that and approved the same day.
Project 0 (settings cleanup) is built on `feat/settings-cleanup`, not merged; nothing else is built.

## Intent

Every planner and board run should leave behind what was decided, why, what was expected, what
happened and which errors to avoid. Thrust should use that record to suggest the next work and,
when allowed, do it. This applies to two subjects:

- **repo**: the project being worked in.
- **thrust**: thrust's own process (planning, prompts, runner, gates, tuning).

In this repository the loop must also know when HiPerGator (HPG) training is worth running, launch
it, record the decision, and change the next study according to the result.

The user wants full agent autonomy. This design gives it inside limits the user sets once.

## Why the current ledgers are not enough

Checked on 2026-12-22 against the board database and the source:

- Outcomes are written only by the board's merge step (`merge/runner.rs`). 52 non-merge commits
  reached `main` after the last board landing and left none. 1 of 13 boards has outcomes.
- `failures::ingest` runs only when a later task's prompt is built, so failures arrive days late.
- Failure signatures contain paths, linker output and a generic "step test failed" line.
- There are 0 decisions, 0 failure resolutions and 0 failure exposures.

## Goals

1. Every landing on `main` is recorded, whether or not a board made it.
2. Every significant choice has a written prediction that is later marked hit or miss.
3. Repeated failures become tasks without a person noticing them first.
4. In `full` mode the loop plans, runs and lands that work unattended.
5. Training launches only when code-checked conditions hold, and its result selects the next step.
6. Changes to thrust's own process need paired evidence.

## Non-goals

- Evolutionary search over thrust's source (approach C). It may follow once evidence volume allows.
- Training anything other than what a repo declares as a study.
- Replacing the board, the planner, the merge gate or `tune`. The loop drives them.

## Anti-goals

- A loop that can edit its own evaluator, gates or limits.
- Safety rules that exist only in a prompt or an unread setting.
- Keeping a change because of one noisy measurement.
- A lesson store that only grows.

## Constraints

- The project rules in `CLAUDE.md` hold: no new crate without a reason, binary under 6 MB, hooks
  never create the DB, untrusted text stays escaped, no login is read, stored or proxied, and no
  billing API key reaches an agent.
- Thrust opens no network connection for this. A study's commands are the repo's own programs, run
  as child processes in the way `verify` commands are.
- Windows is first-class: argv only, no shell with user text, Job Objects for process trees.
- The planner-training freeze holds. Anything that changes the bytes of `thrust plan prompt` or
  `plan score --reward` waits until the freeze ends.

## Approaches considered

| | What | Trade-off |
|---|---|---|
| **A. Loop inside thrust (chosen by the user, 2026-12-22)** | Feed and extend the existing ledgers, then add the log, task generation, studies and self-tuning | One source of truth and enforceable limits; more Rust, and training automation arrives fourth |
| B. Separate controller script | Reads the DB and drives the board and HPG from outside | Fastest to training; second source of truth, ledgers stay starved |
| C. Evolutionary search over thrust's code | Archive of variants, as in DGM | Highest ceiling; needs far more live runs than are available |

## What exists already

No current setting makes a board generate tasks in general. Three narrow paths do part of it: the merge queue
adds fix tasks (limit 2 per chain), re-evaluation files split proposals for stalled or twice-failed tasks, and
workers propose follow-ups. `autonomy: bounded` only adds dependency edges between tasks whose scopes overlap.

**Reuse:**

| Existing | Used for |
|---|---|
| `service/proposals.rs` | The only way loop work is filed. Accepting keeps its existing guards |
| `reeval` triggers, caps and `board.autoedit` events | Stall and failure causes, and the audit trail for automatic edits |
| `failures.rs`, `outcome.rs`, `memory.rs` | Ledgers and lessons (parts 1 and 2) |
| `learned.rs` | Scope misses stay here. The loop does not write a second copy |
| `tune.rs`, `calibrate`, `replay.rs` | Offline scoring in part 5 |
| Forecasts and `usage_pauses` | Token reservations and waiting at a plan limit |

**Clean up (project 0):**

- `mode`, `approval` and every `rails` key in `settings.json` are written by setup and documented, but nothing
  reads them when a board is created or run. Without `--mode`, `board create` makes a `shared` board even
  where settings say `worktree`. Make explicitly written keys take effect. A missing key keeps today's default.
- `workers` in settings is ignored unless a run mode is set. Always read it.
- With no run mode, a run uses 2 workers, while the mode named `default` uses up to 8. Make no mode mean
  `default`; the memory guard still applies, and a repo can cap it with `workers`.
- Autonomy exists only per board and resets to `manual` on each new board. Add the repo default above.
- Group the test-only features (`verifier`, `THRUST_JUDGE`, `--adaptive-route`, `THRUST_SUBAGENT_HINT`)
  under `experiments` in settings. Old names keep working. An experiment that shows no gain is removed.
- Leave the planner sidecar variables and `THRUST_CTX_*` alone until the training freeze ends.

## Shape

```
landings, failures, study results
            |
            v
   ledgers --> log (choice, evidence, prediction) --> causes, ranked
      ^                                                 |
      |                                    limits and mode check (code)
      |                                                 |
 settle predictions <-- merge gate <-- board run <-- plan
      ^                                                 |
      +----------------- study run <--------------------+
```

A new foreground command, `thrust loop`, owns the cycle. There is one per repo, held by a lock.
Each tick is deterministic code: ingest, settle, rank, check limits, act. A model is used only to
write a plan, do a task, or phrase a hypothesis. Waiting never uses model tokens.

`thrust loop --once` runs one tick. `thrust loop status` prints the mode, spend against limits, what
it is waiting for, and why the last action was or was not taken.

## Modes

This extends the existing `Autonomy` setting (`manual`, `bounded`).

| | manual (default) | bounded | full (new) |
|---|---|---|---|
| Ingest, log, settle, rank | yes | yes | yes |
| File proposals with evidence | yes | yes | yes |
| Automatic ordering edges | no | yes, as today | yes |
| Scope widening (already automatic for small requests) | as today | as today | as today |
| Accept its own proposals, plan and run boards | no | no | within limits |
| Launch studies | no | no | within limits |
| Promote a tuned parameter | no | no | after the evidence gate |

In `full` mode, loop work lands on local `main` through the existing merge gate, plus the holds below.
`full` is a per-repo grant and acts only on boards the loop created. Boards the user made keep their
own per-board setting, and the loop may only file proposals on them.

**Always the user's, in every mode:** pushing or publishing, deleting data, raising limits, editing
protected paths, adding or changing a study's commands, one-way decisions, and logging in to HPG.

### Settings model

Each setting answers one question. The loop adds one value (`full`) and its limits, and no other toggle:
ingestion, lessons, studies and tuning all follow autonomy.

| Question | Setting | Values |
|---|---|---|
| Where does work happen? | board mode | `shared`, `worktree` |
| Who approves a landing? | approval | `auto`, `manual` |
| What may thrust decide alone? | autonomy | `manual`, `bounded`, `full` |
| How fast does a run go? | run mode | `default`, `overnight`, `thrifty`, `turbo` |
| What is only being tested? | experiments | each `off`, `shadow` or `on` |

Rules that keep them from conflicting:

- **One order everywhere:** command flag, then environment variable, then the board's saved value, then
  `.thrust/settings.json`, then the built-in default. Environment variables are for tests and paired
  experiments. `thrust doctor` prints each effective value and where it came from.
- **The stricter setting wins across questions.** `approval: manual` holds every landing, even in `full`.
  Protected paths are held even with `approval: auto`.
- **Run mode never grants permission, and autonomy never changes speed.** Loop spending limits cap both.
- **Numbers are limits, not modes:** workers, timeout, turn cap, fix limit, nesting caps.
- `settings.json` may set `autonomy` to `manual` or `bounded` as the repo's default. `full` there is
  refused, because a cloned repo must not grant itself autonomy.

### Limits

Limits and the `full` grant live in `~/.thrust/autonomy.json`, keyed by repo, outside every worktree.
They are set only by `thrust loop allow`, which needs an interactive terminal. A cloned repo can
therefore never grant itself autonomy.

**Who counts as the user.** Today `merge approve` and `decision answer` accept any planner session, so
the loop's own planner could approve its held changes. Three changes close that:

- Loop-made boards, sessions and merge items are marked as such in the database.
- For a marked item, `merge approve`, `decision answer` and every `loop allow` or resume command refuse
  a call that carries a session id or comes from a process under an agent session. They need an
  interactive terminal and a typed confirmation.
- The command gate denies agent sessions those commands and direct file writes to `~/.thrust`. Normal board
  commands still work.

**What this does not stop.** Agents run as the user's own OS account. These rules stop mistakes,
drift and ordinary prompt injection. They do not stop a process that deliberately forges a terminal or
edits the database directly. Stopping that needs a separate OS account or a signed grant, which is a
larger project. This design assumes the first level is enough, which the user accepted on 2026-12-22.

`full` refuses to start until every limit is set. There are no spending defaults:

- tokens per day: uncached input, cache writes and output in full, cache reads at one tenth
- GPU-hours per week
- concurrent study jobs
- boards per day
- consecutive failures before stopping

A launch reserves its worst case (GPUs x wall time) and settles to actual use when collected. A board
reserves its forecast tokens before it starts. If it reaches the daily limit anyway, no new task or retry
starts; sessions already running finish, so a small overshoot is possible. At a limit the loop waits; at the failure limit it stops and only the user can resume it.
`thrust loop stop` ends new actions at once and lets running work finish.

### Protected paths

The merge gate refuses to auto-land a loop change that touches the evaluator or the limits. It is held
for the user's approval instead. The list is compiled in, extends `PROTECTED_FILES`,
`PROTECTED_DIRS` and `PROTECTED_TESTS`, and covers at least:

- the loop's limit, mode, approval and protected-path code
- the promotion rules: `service/tune.rs`, `service/calibrate/tuning.rs`, `thrust-core/src/tuning.rs`
- the training reward: `thrust-core/src/planreward.rs` and the cost defaults it reads
- the command gate, merge gate, roles and `xtask` checks
- `eval/` fixtures and graders
- `tools/planner-rl/reward.py`, `eval.py`, `freeze.py` and the held-out data
- `.thrust/studies.json`

A repo may add paths. It may not remove any.

A board's `verify` command is data in its plan, not a file. A loop-made board therefore cannot choose
its own: it takes the command the user approved with `thrust loop allow`, and a plan naming another is
refused.

## Part 1: Feed the ledgers

- **Landings table.** One row per first-parent commit on `main`: sha, time, changed paths, task if
  known, source (`board`, `direct`, `backfill`), and later `reverted_by` or `fixed_by`. A separate
  table is needed because `task_outcomes` is keyed by task and belongs to a board.
- **Capture.** The loop tick and the merge step read `git log` past a stored cursor. No git hook.
- **Backfill** fills landings from git and from old landed merge items. It never writes
  `task_outcomes`: rows without cost data would distort calibration and tuning evidence.
- **Eager failures.** `failures::ingest` also runs when a merge item fails and on each tick. The call
  at spawn stays as a fallback.
- **Resolutions** may cite a landing as well as a task outcome.
- **Signatures.** One normalizer removes paths, ids, numbers and hashes. A failing test's name wins
  over any generic line. A failure with only a generic line is stored as `unclassified` and is never
  shown to a worker. Existing rows are re-keyed once. Infra failures count for `thrust`, not `repo`.

## Part 2: The log

One table, `log_entries`, for both subjects:

- subject (`repo` or `thrust`), kind (`change`, `decision`, `study`, `tune`)
- the choice, the options rejected, and references to evidence rows
- prediction: metric, direction, threshold, and the date or event at which to check it
- result, verdict (`hit`, `miss`, `inconclusive`), and a lesson of at most 300 characters

A row from `decision raise` is linked, not copied. Entries are append-only; settling adds the result
once. `thrust log ls|show` reads them, and `thrust log export` writes Markdown for the repo on request.

Predictions are required for loop-made boards, study launches and tune promotions. They are optional
for ordinary worker decisions, so workers are not slowed down. Code settles them, never the agent that
made them.

**Lessons** use the existing memory items, with source `failure` or `outcome`. A lesson is retired when
the failure it warns about recurs in 3 tasks that were shown it. A retired lesson returns only with
new evidence.

**Privacy.** A `thrust` entry made while working in another repo stores classes, counts and timings,
never that repo's paths, titles or code.

## Part 3: From evidence to work

A cause becomes a candidate when one of these holds:

| Cause | Threshold |
|---|---|
| Same failure signature, unresolved | 2 different tasks |
| Same infra failure | 3 in 7 days |
| Landing reverted, or fixed within 48 hours | 2 touching the same files |
| Prediction missed | 1 |
| `live_regressions` reports a tuned parameter | 1 |
| Study result names a next step | 1 |

- Candidates are ranked by minutes lost over the last 14 days.
- Each has a stable cause key. An open, landed or dismissed cause is not filed again unless its
  evidence count has doubled since. If the duplicate check errors, nothing is filed.
- The existing proposal caps stay.
- With an open board, a candidate is a normal proposal on it. Without one, `full` mode has a headless
  planner session write a board (any number of tasks), which must pass plan check, lint and route.
- The board's prediction is that its cause does not recur in the next 10 landings.
- `thrust` causes seen in another repo are only recorded there. They become work when the loop runs in
  thrust's own checkout.

A rejected or failed attempt is kept at `refs/thrust/attempts/<id>` with its reason before its worktree
is reused.

## Part 4: Studies

A repo declares studies in `.thrust/studies.json`. A study has a hypothesis, a budget per run, four
commands, launch conditions, result rules and adjustable parameters with ranges.

| Command | Must do |
|---|---|
| `facts` | Print current metrics as JSON |
| `launch` | Submit once under the given run key and print the job id |
| `status` | Print the state for a run key |
| `collect` | Print result metrics and artifact hashes as JSON |

Exit 75 means no capacity, try later. Exit 77 means a login is needed: the loop waits, notifies the user
once, and does not count it as a failure. The user approves the commands once with `thrust loop
allow`; approval is tied to a hash of the study file and its scripts, so any change needs approval again.

**No duplicate jobs.** The run key is a hash of study, hypothesis, parameters and input manifest. The
loop writes a `launching` row first, then launches with the key as the job name. After a crash it asks
`status` for that key before anything else. The same key never runs twice unless the first run
failed for infrastructure reasons, and then once more at most.

### The HPG planner study

It launches only if every condition holds:

- `freeze.py check` passes, and the inputs or the hypothesis changed since the last run
- the live evidence for the current reward passes: at least 6 usable pairs, Spearman above 0 between
  plan reward and live speedup, and no fall in landed tasks
- a prediction is recorded and the reservation fits the GPU-hour limit
- no job with this key exists, and the group GPU check finds room

Before the first training run there is no trained planner to compare. The live evidence is then Task 8 of
the freeze plan: the `native`, `auto` and `thrust-default` arms. After it, the evidence is the candidate
against the baseline, as `eval.py` measures it. Evidence belongs to one reward version; a refit needs
new pairs.

**Changing frozen inputs.** Each manifest starts a numbered series, and results are compared only inside
a series. The loop may prepare new training data and write a manifest for a new series. It never
overwrites a manifest, and the held-out set must be identical. A reward refit touches a protected path,
so the loop prepares it and the user approves the merge. The freeze on `plan prompt` and
`plan score --reward` ends when a series is closed: its runs are collected and settled.

`launch` checks capacity once and returns 75, rather than waiting inside the call as
`submit_chain.sh` does today. SSH goes through the user's own connection setup, named in the local
limits file because `hpg-ssh.ps1` is not in git.

| Result | Next step |
|---|---|
| Held-out gates pass | Run the live gate, then propose promotion |
| Reward does not track live speedup | Prepare a reward refit for approval; no training until it lands and new pairs pass |
| Invalid or truncated plans | Fix data or the SFT stage |
| Fewer than 6 usable pairs | Collect live runs |
| Two misses on one hypothesis | Retire the hypothesis |

The loop may change parameters inside their declared ranges and may write a new hypothesis citing log
entries. It may not loosen a gate, reuse held-out data for training, or compare runs with different
input manifests. Promoting a trained planner to the default stays with the user in this version.

Job 56265686 predates the freeze. It is imported, if the user keeps it, as exploratory and excluded from
every comparison.

## Part 5: Improving thrust's own process

- Numeric thresholds keep the `tune promote` rule: at least 6 pairs, a 95% interval above zero, no fall in
  landed tasks, and a matching manifest.
- Today that command trusts the scores in the evidence file. For a loop promotion, thrust computes the
  pairs itself from recorded eval runs and stores their ids; a supplied file is refused.
- Repeated tries raise the bar. The k-th candidate for the same parameter or hypothesis on the same
  fixtures needs an interval of 1 - 0.05/k instead of 95%. Failed tries count. Studies follow the same
  rule on their held-out set.
- Prompt and code changes use the eval arms: 3 tasks as a screen, then at least 6 fresh pairs under the
  same rule. The screen's results are not reused as evidence.
- Live evals count against the token limit.
- `live_regressions` only reports today, and `tune revert` goes back to the default. The loop adds a revert
  to the previous value, runs it when a regression is reported, and logs a miss.
- The loop runs from a versioned copy of the binary and moves to a new one only between boards, after
  the full check passes. It keeps the previous copy for rollback. A build that adds a database migration
  is never adopted automatically, because older binaries could no longer open the shared database.

## Failure handling

- Every action writes its intent before acting and its result after, so a restart resumes or
  reconciles. It never starts over.
- Ledger write failures stop new actions. They do not stop running work.
- Unknown study state is retried for 4 checks, then reported. It is never assumed finished.
- Two loops on one repo: the second exits, naming the first.

## Testing

- The tick is a pure function from state to actions, tested with tables like `reeval`.
- A crash test at each point between intent and result, asserting one launch.
- Studies are tested with a fake command set: capacity, login, unknown, crash, duplicate.
- Gate tests that a loop change to each protected path is held, that a planner session cannot approve it,
  and that a loop-made board cannot set its own `verify`.
- A replay over the existing database, asserting the 52 direct commits appear as landings.
- No test contacts HPG.

## Order of work

These are six projects, each planned, built and useful alone:

0. **Settings cleanup** ("What exists already"). Small, and it gives autonomy one place to live.
1. **Ledgers** (part 1)
2. **Log and lessons** (part 2)
3. **Causes and `thrust loop`**, proposals only, then `full` with limits and protected paths (part 3)
4. **Studies and the HPG adapter** (part 4). Needs `freeze.py` on `main`; it is in review on the current board.
5. **Process improvement** (part 5)

`full` mode stays unavailable until limits, user-only approval, protected paths and the failure stop have
landed. Before
its first unattended run, the loop runs in proposals-only mode until the user has judged 10 of its
proposals; at least 7 must have been worth doing.

## Calls made by the author, not the user

The user chose approach A and full autonomy. These are proposals to correct:

- `full` acts only on boards the loop made
- protected changes, reward refits and trained-planner promotion wait for the user
- cache reads count at one tenth
- cause thresholds, the 10-proposal trial and the 7 of 10 bar
- repeated tries need stronger evidence

## Left to the builder

Table and column names, migration numbers (take the next free one at merge), module layout, command
output format, tick interval, and how the notification is shown.
