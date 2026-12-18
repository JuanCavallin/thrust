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
  killed, process tree and all, after 5 minutes; the merge gate's verify has its own 20 minute
  timeout. A timeout counts as infrastructure, not as a failing task.
- A gate verify that fails on build infrastructure (link.exe out of memory, disk or PDB limits,
  a full disk, rustc killed for memory, rustc's `linking with link.exe failed: exit code: N`
  for N in 1102, 1104, 1108, 1140, 1180 or 1318, the stale Git Bash `/tmp` mount, a timeout) is retried
  twice in a clean target dir, after 15 s and then 30 s, and the item is then held as `infra:`.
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
