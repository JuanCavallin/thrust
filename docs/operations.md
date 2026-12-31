# Operating thrust on a workstation

How to run boards on one machine without losing sessions, how many workers fit, how to set up a
Dev Drive on Windows, and how to measure a change. `thrust doctor` checks the parts it can.

## Start `thrust run` from its own terminal

`thrust run` owns every headless session it starts: on Windows they live in its Job Object, so
when the runner dies they all die. Start it where nothing else will end it:

- Open a separate terminal (or a scheduled task) for `thrust run --board <id>`, not the shell
  of a Claude Code session or an IDE task that may be closed or restarted.
- From a script, start it detached (on Windows, `Win32_Process.Create` through WMI, or
  `Start-Process`) and send its output to a log file, so it is not a child of the tool shell.
- To free memory or stop work, use `thrust board pause` and wait for the run to exit. Sessions
  already running finish; no new session and no merge gate starts, and finished tasks wait in the
  merge queue (`thrust merge status`) until the board resumes. Never kill `thrust run`: that kills
  every session and leaves tasks to be requeued. `thrust board resume`, then start the run again.
- A session the runner stops (low memory, Ctrl-C) leaves its work as a WIP commit on
  `refs/thrust/checkpoints/<key>/<attempt>`, never in `git stash`. The next session of that task
  starts with that work restored in its worktree and says so in its brief. A branch whose tip is a
  WIP commit is refused by `task done` and held by the merge queue, as is a diff that removes
  lines outside the task's scope that landed work changed since the task started.
- Leave `CARGO_TARGET_DIR` and `CARGO_BUILD_JOBS` unset in the run's environment. The runner
  gives each worker slot its own warm target dir (`<git dir>/thrust-target/w<slot>`) and splits
  the CPUs between the slots; a value you set is kept and shared, which fails on Windows when one
  build replaces an `.exe` another process is running.

## Workers and memory on a 16 GB machine

Each worker is one headless `claude` session plus whatever it builds. On a 16 GB Windows box
with about 6 GB free at idle, a Rust session with its builds peaked near 8 GB; a small Python
session needs far less.

- Every worker policy checks the memory reserve (`--reserve`, `THRUST_RUN_RESERVE`) and the
  per-session estimate before starting more sessions. An idle machine may start one session
  for progress. The runner learns the session estimate from observed peaks and stores it in the board DB.
- `--session-mem <size>` charges each session less than its real peak, so sessions overlap. Use
  it only when the work is light (`--session-mem 600M --reserve 1536M` ran 6 workers of a small
  Python fixture); for Rust work start with 2 workers.
- `thrust plan route` caps its worker counts at what this machine's admission would allow, so
  its forecast matches what the run can do.
- Close other heavy programs before a run rather than raising the worker count.

## Disk and build infrastructure

A full disk fails links (`LNK1180`, `LNK1318`) and can leave a hung `rustc` holding cargo's
build-dir lock, which blocks every later build. Per-worker target dirs run to several GB each.

- The runner starts no session and no merge gate while the free space on the build volume
  (`CARGO_TARGET_DIR` when set, else the repo's volume) is under 10 GiB. Set
  `THRUST_MIN_FREE_DISK_GB` to move the threshold; `0` turns the check off. It logs the hold
  once and goes on when space is back. `thrust doctor` shows the free space and warns under the
  threshold. This repo's `.cargo/config.toml` sets it to `0` for `cargo test` and `cargo run`,
  so tests never depend on the host's disk.
- One target dir per checkout. Cargo hashes workspace path packages relative to the workspace, so
  two checkouts of a repo building into one `CARGO_TARGET_DIR` swap artifacts and a build can see
  the other tree's modules. `thrust doctor` reads the dep-info files cargo leaves under
  `<target>/debug` and `<target>/release` and warns when they name another checkout of this repo
  (best effort: an empty target dir raises nothing).
- Sessions the runner spawns get `CARGO_INCREMENTAL=0` (a value the run already sets is kept):
  incremental artifacts double a build's disk use.
- The cargo calls the runner makes before a session (`cargo metadata`, `cargo clean -p`) are
  killed, process tree and all, after 5 minutes; the merge gate's verify has its own 45 minute
  timeout. A timeout counts as infrastructure, not as a failing task.
- A gate verify that fails on build infrastructure (link.exe out of memory, disk or PDB limits,
  a full disk, rustc killed for memory, rustc's `linking with link.exe failed: exit code: N`
  for N in 1102, 1104, 1108, 1140, 1180 or 1318, the stale Git Bash `/tmp` mount, a timeout) is retried
  twice in a clean target dir, after 15 s and then 30 s, and the item is then held as `infra:`.
  Only a timeout with no build lock held keeps its target dir, so the retry goes on from there.
  It never becomes a `*-fix-N` task. `thrust merge approve <task>` runs it again once the
  environment is fixed. `thrust board report` counts these reds as `infra`.
- `cargo bench -p thrust-board --bench hook` warns, and marks its results unreliable, when the
  CPU is over 50% busy or under 2 GiB of memory is available as it starts.

## Batched merge verification

The full verify is the cost of a merge (about 6 minutes for `cargo xtask ci` on a loaded box), and
most queued items are green. With `merge.batch` of 2 or more in `.thrust/settings.json` (default
`4`; `1` is the old one-item-at-a-time gate), the merge queue verifies queued items together:

- Up to `merge.batch` queued items of a board (oldest first) are each rebased onto the target and
  checked against the holds alone: a held, stale or conflicting item leaves the batch there and
  is handled as it always was.
- The rest are merged in queue order, each with its own merge commit (`thrust: merge <key>`), onto
  a temporary integration branch in a detached worktree. The verify runs once, on its tip.
- Green: the target moves to the tip and every item lands, each with its own merge commit as its
  gated commit, its own `landed` state, task `done` and events.
- Red (and green at the target): the queue bisects. It verifies a prefix of the merges, halving
  until it finds the first red one. The items before it land (the target moves to the last green
  prefix); the item that turned it red goes through the gate alone on the new target, with the
  same reruns, formatter, fix task and holds as ever; the items behind it return to the queue and
  are batched again without it. Two culprits take two rounds. An item that is green alone lands.
- A red that reads as infrastructure is retried in a clean target dir (twice, with backoff), never
  bisected; if it stays infra, the batch's first item is held as `infra:` and the rest wait. A red
  target pauses the board as for one item. A failed landing (the target moved, a person's checkout
  is dirty) puts the items back; after a move the drain gates each item alone.
- Boards with `approval: manual` are never batched: each item is parked after its own verify.

The verify cache answers any tree already verified green, so an item gated alone after a batch
(for example once the target moved) often costs nothing. A batch is only cheaper when most items
are green: one culprit among four costs about one extra verify over gating them one by one, while
all green costs a quarter. Turn on `worktrees.pool` so the integration branch lives in the
persistent `.thrust/worktrees/pool-batch` slot and builds incrementally; without it each batch
builds in a fresh scratch worktree.

`cargo test` is run with `--no-fail-fast`: thrust adds the flag to a board verify that is a plain
`cargo test` (or `cargo nextest run`) and does not name `--fail-fast` itself, and `cargo xtask ci`
runs its tests that way, so one red test binary does not hide the red ones after it. The
test-reruns path still confirms a green rerun with one whole verify when the verify is some other
command that may stop at its first failure. A failing test the task added is not at the target's
tip: the targeted base run then runs nothing, which counts as no verdict (it is rerun in the task's
worktree only), and the whole base check, cached per tip, says whether the base itself is red.

## A related check per merge, the full verify at the end

`thrust merge check --board <id> --related '["cargo","xtask","affected","--merge","--","{files}"]'`
gives a board a cheaper check for its merges: `{files}` becomes the files the merge changes. The
merge that finishes the board runs the board's whole verify instead, so the full suite runs once,
over everything. `--full` goes back to the whole verify for every merge. Only a person or the
planner can set it, and a worker does not see the command: gate steps and evidence name it
`merge check` and leave out a green run's output. A red one shows its failing output, because the
fix needs it.

## Build time and nextest

`cargo xtask ci` builds the tests (`cargo test --workspace --no-run`) as its own `build` step before
it runs them, so `gate_steps` records compile and test time apart.

The test step is `cargo xtask suite`, then the doctests. It starts the workspace's test programs
itself, a quarter of the cores at a time and at most 4 (`THRUST_TEST_JOBS` overrides it), because
`cargo test` runs them one after another. Programs that passed are noted in the target dir until the
run ends: when a run is killed at its time limit, the next one on the same clean tree runs only the
rest.

`THRUST_NEXTEST=1` replaces the test step with `cargo nextest run --workspace --no-fail-fast`, which
runs test binaries in parallel, then `cargo test --workspace --doc` (nextest runs no doctests).
cargo-nextest is a developer tool you install yourself; with the variable set and the tool missing,
`ci` fails at once and says so. The merge gate
reads nextest's `FAIL` lines to rerun just the failing tests. `ci --brief` drops those lines, so a
red run there is rerun whole.

## Affected tests

`cargo xtask affected -- <files...>` runs only the test targets that the changed files map to, in one
`cargo test --workspace --no-fail-fast` command. It makes a red change fail sooner; it does not
replace `cargo xtask ci`.

| Changed path | Runs |
| --- | --- |
| `crates/*/src/**` | `--lib` |
| `xtask/src/**` | `--bins` |
| `crates/*/tests/<name>.rs` that still exists | `--test <name>` |
| anything else (docs, test helpers, manifests, deleted tests) | nothing; the full check covers it |

When nothing is selected it prints `affected: nothing quick to run` and exits 0. The merge gate does
not call it by default: a repo opts in with `testRelated` in `.thrust/commands.json`, for example
`["cargo", "xtask", "affected", "--", "{files}"]`.

## Opt-in history context

`THRUST_CTX_ON` adds parts to the worker context that are off by default. It takes a
comma-separated list:

- `history`: a section listing finished tasks that strongly match this one.
- `history-tool`: one line naming `thrust task related`.

Unset means neither. `THRUST_CTX_OFF=history` wins over both. Unknown names are reported as a
warning. The opt-ins in effect are recorded as `on` in each session's context manifest, and the
latest manifest's list as `ctxOn` in the task's config fingerprint (left out when empty).

## Unattended runs

`thrust run --board <id> --unattended --request <file> [--minutes N] [--at-least N]` keeps one
worktree board going from the request in the file until its goals are met or the time ends, with
nobody to ask. Only a person can start one: the option is refused in a worker session, and
`autonomy: unattended` is refused in `.thrust/settings.json`.

- It never publishes. It refuses to start with `publish.remote` set or on a pushed board, and
  stays local if the setting is turned on later.
- It needs automatic merge approval and a board that is not a child of another. Child boards do
  not inherit it.
- Start it again with the same request to continue after a stop. Another request, or a run without
  `--unattended`, is refused on that board.
- `--minutes` ends the run and `--at-least` keeps it looking for gaps after every goal is met.
  Neither is stored, logged or shown to a session.
- At a usage limit it waits, unless `--on-usage-limit switch` is given. The time in which the limit
  leaves no session at work does not count toward `--minutes` or `--at-least`.
- Without `--board` it starts a board of its own for the request.
- A worker that finds a problem outside its task reports it with `thrust finding add`. It goes to
  the task that owns the files, whose worker takes or declines it before `task done`; to a new task
  if nobody does; or to the planner if several tasks own them. `thrust finding ls` lists them all.
- `thrust loop import <board.sqlite>` copies the problems that kept coming back on such a board into
  this repository's lessons, for the improvement loop to look at.

## Execution modes

`thrust run --mode default|overnight|thrifty|turbo`, or `run.mode` in `.thrust/settings.json`, is a preset over
worker policy and continuation. With no mode selected, `thrust run` uses `default`.

| Mode | Worker policy | Continuation |
| --- | --- | --- |
| `default` | `auto:8`. Runs 1–8 sessions as ready tasks, memory, CPUs and other runners permit. | off |
| `overnight` | One worker | on |
| `thrifty` | One worker | off |
| `turbo` | `unlimited`. No worker-count cap. | off |

Turbo uses the machine-wide admission lock and checks task readiness, the disk threshold, and
available memory after charging warming sessions and the reserve. It still stops the newest
session when memory falls below half the reserve and at least two sessions are running.
If the memory probe is unavailable, Turbo sizes the batch from ready tasks. Use
`--workers unlimited` to select the same worker policy independently of continuation.

Every mode runs per-task checks and the board's full merge verify. With continuation on, each
stop records a choice to resume, fork or start fresh. A session that reaches a measured context
knee (`restart.knee_tokens`) restarts fresh with its handoff. See [continuation.md](continuation.md).

Existing `sprint` values in CLI flags and settings resolve and log as `default`.

What you set wins, strongest first:

1. `--workers` on the command line. `--mode` itself beats `run.mode` in settings.
2. `workers` in `.thrust/settings.json`. The `auto` that `thrust setup` writes counts as unset (setup writes every key), so ask for it
   with `--workers auto`.
3. `THRUST_CONTINUATION`, when set to anything but blank: `1` is on, any other value is off.
4. The preset.

The run's log prints one line, `mode overnight: workers 1 (preset), continuation on (preset)`,
naming each value and who decided it. A settings file that is not a JSON object, or a value in it
the run would use and cannot read, refuses the run (exit 1); a value a flag replaces is not read.
`--mode fast` is a usage error (exit 2). `rails.turnCap` and `rails.timeout` stand in for
`--turn-cap` and `--timeout`, and `experiments.adaptiveRoute` for `--adaptive-route`. `thrust
doctor` lists every setting's effective value and source. Settings example:

```json
{ "run": { "mode": "default" } }
```

`overnight` was meant to use the strictest restart and stall caps, but those are constants, not
knobs: `ESCALATE_AFTER_RESTARTS` (2), `MAX_NOT_DONE_RESPAWNS` (1), `MAX_INTERRUPTIONS` (3),
`MAX_LAUNCH_RELAUNCHES` (2), `MAX_PLAN_LIMIT_REQUEUES` (5) and the stall step and replan count.
The session token and tool-call caps exist only as a field of the runner. The fix-chain limit is
per board (`rails.fixLimit` when the board is created, then `thrust ui set --fix-limit`), and it is
persistent, so a run's mode does not touch it. A mode sets none of these; make one a flag or a
registry parameter first. To compare modes on the same plans, use the `thrust-default`,
`thrust-overnight`, `thrust-thrifty` and `thrust-turbo` arms in [eval.md](eval.md).

## Adaptive routing

Keep the task graph even if the initial forecast favors a single session:

```text
thrust plan apply plan.json --keep-tasks --yes
thrust run --board <id> --mode default --adaptive-route shadow --json
```

`thrust plan route` lists the forecast of one session and of each worker count, with
what limits it: `workers`, the critical path or the merge gate. Another worker helps
only while `workers` is the limit. The apply preview shows a one-worker board forecast
when `--keep-tasks` overrides a single-session route. Pick the actual
worker ceiling with the run's mode or `--workers`. Pass `--workers 1` to run that
forecast's sequential policy. One board worker runs tasks in separate sessions
and preserves their dependencies and checks.

`--adaptive-route shadow` records forecasts and merge recommendations while using
the current dispatcher. `--adaptive-route on` can admit fewer new sessions when
extra work would buy little time. The forecast accounts for already-running work,
the serial merge gate, queued reviews, and the configured size of automatic merge
batches. It refreshes while the runner has a slot and ready work. Lowering the
recommendation lets active sessions finish. The configured worker and machine
limits still bound admission. `off` is the default.

On automatic merge boards, the policy can prefer a queued change that would
immediately release a task on a longer remaining dependency chain. It can include
that change in the next batch, keeping earlier entries ahead of it. An oldest item
that has waited ten minutes takes precedence. The merge gate still verifies each
change or batch and applies the existing approval and hold rules.

Optionally set `--route-token-budget <tokens>` as a soft target for the run's
reported input and output tokens plus estimated remaining work. Above the target,
the policy recommends one session at a time. Use shadow mode to see that
recommendation before applying it. The run report includes `routeDecisions`.
Board events `route.admission` and `route.merge` record the decisions for later
comparison with elapsed time, token spend and first-pass landing rate.

## Merge code quality warnings

Enable the Rust pilot with `"merge": { "qualityWarnings": true }` in
`.thrust/settings.json`. Thrust enables it in its own repo. The checks run after the existing
merge gate passes and compare the verified commit with its target base. Read the warnings in
`thrust merge status`. For a batch, the last landed item carries warnings for the integrated
prefix. On a manual board, the warnings appear while approval is pending.

- `new-rust-clone` shows two locations when the candidate adds another occurrence of a normalized
  token run. It scans committed Rust files, ignores comments and literal contents, and excludes
  test, fixture, vendor, generated and build paths. A move or an existing duplicate with the same
  occurrence count stays quiet. Treat a match as a place to inspect before sharing an abstraction.
- `canonical-process` points the three Thrust check and verifier modules to `proc::run_bounded`
  or `proc::run_bounded_until` when a change introduces an explicit `std::process::Command`
  import or qualified reference. Qualified paths and aliased imports are checked syntactically.

Warnings and incomplete scans cannot block approval, change the verify result, or create fix
tasks. This pilot uses the Rust source scanner and Git already shipped with Thrust.

## Fewer conflict and red-gate tasks

Five `merge` settings, all off by default, for boards whose tasks edit the same files:

- `"fixScope": true` lets a conflict's fix task also edit the files that the other side's landed
  tasks changed (at most 20, never a protected one) and names those tasks in its note.
- `"groupConflicts": true` puts a branch that conflicts on the same paths as an unclaimed fix
  into that fix, so one session resolves both. The joined task shows `merge_conflict -> <fix>
  (joined)` and lands with the fix.
- `"joinRunning": true` does the same for a fix someone is already working on. The runner leaves
  the worktree alone: it widens the fix and messages its worker, who commits, runs
  `thrust task join <id>` to merge the second branch, and resolves what it lists. `task done` is
  refused until then. A fix owes one such branch at a time.
- `"foldReady": true` turns two ready tasks into one before either starts, when more than half of
  their write scopes is the same, they need the same worker (tier, agent, executor), and together
  they hold at most 4 criteria and 40 estimated minutes. The folded task ends as cancelled with the
  reason `folded into <key>`. A task takes in one other, and a board folds at most 5. The setting
  is read when a run starts.
- `"waitForFix": true` holds a branch back, once, while a fix for the same conflict paths or the
  same red signature is under way. An approved item never waits.

## Checkups of the target branch

The gate judges one change at a time. `"merge": { "checkupEvery": 6 }` looks at what several did
together: after every 6 landings, and at the end of a run, a clean copy of the target gets
`go vet` and `gofmt` (Go files changed since the last checkup), and long passages that now exist
twice in Rust or Go source are listed. With `"checkupReview": true` a Haiku session, without
tools, also reads the diff for defects; its cost is in the run's log. `0`, the default, is off.

Each kind of finding becomes one follow-up task, `checkup-<n>-tools`, `-copies` or `-review`,
scoped to the files it names. Copies are found by comparing text and can be wrong: the worker
holding a `-copies` task may write a `task note` saying why nothing needs to change and run
`task done` without a commit, which closes it with nothing to merge. A checkup holds no
merge lock and never blocks a landing. A finished board takes no tasks: what its last checkup finds
stays in the database's `meta` row `checkup:<board>` under `left`.

## Fresh read-only verifier (shadow)

A task's own checks passing says its tests are green, not that its diff does what its acceptance
criteria ask. With the verifier on, a fresh `claude -p` that never saw the task reads the branch's
diff against those criteria and answers `pass`, `fail` or `unsure`. In shadow mode (the only mode)
the answer is recorded and shown by `board report`, and changes nothing: no task state, no merge,
no hold. Off by default: with nothing set the merge runner is exactly what it was.

Turn it on with `THRUST_VERIFIER=shadow`, or in `.thrust/settings.json`:

```json
{ "experiments": { "verifier": "shadow" }, "verifier": { "model": "sonnet" } }
```

The environment wins when it is set to anything but blank, and only `shadow` turns the verifier on:
`off`, `block` or any other value is off, over a settings file that says `shadow`.
`THRUST_VERIFIER_MODEL` (over `verifier.model`) names the model, `sonnet` by default; a name with
characters outside letters, digits and `._:[]-` is ignored. `thrust setup --write` keeps both keys.
The earlier `verifier.mode` still works when `experiments.verifier` is not set.
Nothing runs when the `claude` CLI is not found (`THRUST_CLAUDE_BIN` or PATH).

When the merge runner takes a queued item (the task is in review, its own checks green), it starts
one session on a thread, beside the gate, and records finished sessions between items:

- **Fresh and read-only**: not the implementer's session, no `--resume`. Tools are `Read`, `Glob`
  and `Grep` only (`--tools` and `--allowedTools`), no MCP servers, no user settings (the repo's own
  load, as they do for a worker), no saved transcript, 12 turns, a 300 s timeout, the environment
  without billing keys, the prompt on stdin, the answer in a strict JSON shape (`verdict`,
  `reason`, `unmet`). It is the shadow judge's machinery (`THRUST_CLAUDE_BIN` picks the CLI).
- **What it reads**: the repo's main checkout, whatever is checked out there (usually the target
  branch, without the change; the task's worktree is deleted at landing, and a session in it would
  block that), and the prompt: the
  task's title, acceptance and criteria and the diff from the merge base to the branch head, cut at
  60 KB, each inside `<untrusted-board-content>` with `<` as `&lt;`.
- **Recorded**: one `judge_shadow` row, subject `verifier.task`: `judged` is the verdict or `error`,
  `actual` is `pass` (the pipeline's answer then: its own checks were green) and `detail` has the
  branch head, reason, unmet criteria ids, model, time and cost. A failure, a timeout or an answer
  outside the schema is recorded as `error` and changes nothing. A branch head is asked about once.
- **The gate never waits for it.** The runner records a finished session between items and, with
  the queue empty, stays up polling it until sessions in flight are recorded (300 s at most), so a
  late item is not left waiting. A stop (`thrust run` ending) does not wait for them.

It is one more `claude` process beside a gate that may be building: count it on a small machine
(see [Workers and memory](#workers-and-memory-on-a-16-gb-machine)), and it spends plan usage on
every gated item.

Read the result in `thrust board report` ([measurement.md](measurement.md#shadow-verifier)):
verdicts by kind, and each task's first verdict against whether its gate went red. To measure it,
pair the `thrust-verifier` arm with `thrust-2` ([eval.md](eval.md)).

A `block` mode, which would hold the merge on a `fail`, is not built. It would put the session on
the gate's critical path (the gate would wait, and a slow or failed session would have to
decide whether to hold) and need a hold reason the person can approve past. Decide it from
shadow data first: a `fail` that the gate lets through often is the case for it.

## Dev Drive setup (Windows)

A Dev Drive is a ReFS volume that Defender scans asynchronously (performance mode), which makes
builds and worktree checkouts noticeably faster. `thrust doctor` reports whether the repo's
`.thrust/worktrees`, the cargo target dir and `CARGO_HOME` sit on one and whether Defender's
performance mode is on. These are recommendations; they never fail the doctor. Telling whether
a volume is a Dev Drive takes admin rights (`fsutil devdrv query X:`), so without them the
doctor reports an NTFS volume as not a Dev Drive and a ReFS volume as unknown.

1. Settings, System, Storage, Advanced storage settings, Disks and volumes, Create Dev Drive (a
   new VHD of 50 GB or more is enough for a few repos and their target dirs).
2. Clone or move the repository onto it, so `.thrust/worktrees` lands there too.
3. Move the cargo home there and point to it: `setx CARGO_HOME D:\cargo` (copy the old
   `%USERPROFILE%\.cargo` first, and keep `D:\cargo\bin` on `PATH`).
4. Check performance mode in an admin PowerShell: `(Get-MpPreference).PerformanceModeStatus`
   (0 is on). Turn it on with `Set-MpPreference -PerformanceModeStatus Enabled`.
5. Run `thrust doctor` again: the three paths should read "on a Dev Drive".

## Measurement method

One run is mostly noise. Compare a change with paired runs as
[docs/measurement.md](measurement.md) describes, and keep the inputs fixed:

- Use the end-to-end bench (`tools/bench/README.md`): the same fixture, worker count and
  machine for both arms, each run in a fresh repo with its own `THRUST_BOARD_DB`.
- Read the board's own numbers with `thrust board report --json` (wall, lost time, fix share,
  tokens, the plan-time forecast against the measured wall) and compare two boards with
  `thrust board report --compare <board>`.
- Before tuning a lint or the planner against a score, run `thrust plan backtest`: it scores
  each rule against recorded outcomes and says when there are too few boards to judge.
- To judge a plan without running it, score its write scopes against what a real landing
  changed with `thrust plan score` ([docs/eval.md](eval.md)): recall, spillover, collisions
  and missing barriers.
- To pool results across machines or repos, use `thrust stats export --out <file>`: outcomes
  with no titles and hashed paths, repo-specific rows apart from the general rates. It never
  uses the network; sharing the file is up to you.
- Note the machine with each result: RAM, free memory at start, worker count, and whether the
  repo and target dirs were on a Dev Drive.

## Change notices

When the merge queue lands a task, each other running task of the repository whose write scope holds
a changed path, or whose own text names a changed file under `docs/`, gets one board message naming
the landed task, the commit and those paths. `thrust ui watch` lists the last 5 under
"Changes on main".
