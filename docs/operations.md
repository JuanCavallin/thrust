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
- To pool results across machines or repos, use `thrust stats export --out <file>`: outcomes
  with no titles and hashed paths, repo-specific rows apart from the general rates. It never
  uses the network; sharing the file is up to you.
- Note the machine with each result: RAM, free memory at start, worker count, and whether the
  repo and target dirs were on a Dev Drive.
