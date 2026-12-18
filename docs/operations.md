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
- To free memory or stop work, use `thrust board pause` and wait for the run to exit. Never kill
  `thrust run`: that kills every session and leaves tasks to be requeued. `thrust board resume`,
  then start the run again.
- Leave `CARGO_TARGET_DIR` and `CARGO_BUILD_JOBS` unset in the run's environment. The runner
  gives each worker slot its own warm target dir (`<git dir>/thrust-target/w<slot>`) and splits
  the CPUs between the slots; a value you set is kept and shared, which fails on Windows when one
  build replaces an `.exe` another process is running.

## Workers and memory on a 16 GB machine

Each worker is one headless `claude` session plus whatever it builds. On a 16 GB Windows box
with about 6 GB free at idle, a Rust session with its builds peaked near 8 GB; a small Python
session needs far less.

- `thrust run --workers auto` (or `auto:N`) admits a session only while free memory stays above
  the reserve (`--reserve`, `THRUST_RUN_RESERVE`) plus the per-session estimate. The runner
  learns that estimate from the sessions it watches and keeps it in the board DB; asking for
  more workers does nothing without the memory.
- `--session-mem <size>` charges each session less than its real peak, so sessions overlap. Use
  it only when the work is light (`--session-mem 600M --reserve 1536M` ran 6 workers of a small
  Python fixture); for Rust work start with 2 workers.
- `thrust plan route` caps its worker counts at what this machine's admission would allow, so
  its forecast matches what the run can do.
- Close other heavy programs before a run rather than raising the worker count.

## Execution modes

`thrust run --mode sprint|overnight`, or `run.mode` in `.thrust/settings.json`, is a preset over
knobs `thrust run` already has. It fills only what you did not set. With no mode `thrust run`
is exactly what it was.

| Knob | `sprint` | `overnight` |
| --- | --- | --- |
| Sessions at once (`--workers`) | 2, today's default | 1 |
| Continuation decisions (`THRUST_CONTINUATION`, [continuation.md](continuation.md)) | off | on |
| Per-task checks (stop check, `thrust check`) | on | on |
| Merge gate | the board's full verify | the board's full verify |

The last two rows are on in every run, so a mode has nothing to set for them. `sprint` is
today's defaults under a name; `overnight` is one session at a time with the continuation
decisions on ([continuation.md](continuation.md)): each stop gets a recorded choice (resume,
fork or fresh, with its reason), and with a context knee measured (`restart.knee_tokens`) a
session that reaches it is wound down and restarted fresh with its handoff. Without a knee
nothing restarts early. Every task already gets its own session, and a requeued one starts
fresh with the last checkpoint in its prompt, in either mode.

What you set wins, strongest first:

1. `--workers` on the command line. `--mode` itself beats `run.mode` in settings.
2. `workers` in `.thrust/settings.json`, read by `thrust run` only when a mode is set. The
   `auto` that `thrust setup` writes counts as unset (setup writes every key), so ask for it
   with `--workers auto`.
3. `THRUST_CONTINUATION`, when set to anything but blank: `1` is on, any other value is off.
4. The preset.

The run's log prints one line, `mode overnight: workers 1 (preset), continuation on (preset)`,
naming each value and who decided it. An unknown mode or an unreadable `workers` in the settings
refuses the run (exit 1); `--mode fast` is a usage error (exit 2). Settings example:

```json
{ "run": { "mode": "overnight" } }
```

`overnight` was meant to use the strictest restart and stall caps, but those are constants, not
knobs: `ESCALATE_AFTER_RESTARTS` (2), `MAX_NOT_DONE_RESPAWNS` (1), `MAX_INTERRUPTIONS` (3),
`MAX_LAUNCH_RELAUNCHES` (2), `MAX_PLAN_LIMIT_REQUEUES` (5) and the stall step and replan count.
The session token and tool-call caps exist only as a field of the runner. The fix-chain limit is
per board (`thrust ui set --fix-limit`, `rails.fixLimit` is not read by the run), and it is
persistent, so a run's mode does not touch it. A mode sets none of these; make one a flag or a
registry parameter first. To compare the modes on the same plans, use the `thrust-sprint` and
`thrust-overnight` arms of [eval.md](eval.md) (`thrust-2` is the null pair of `thrust-sprint`).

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
