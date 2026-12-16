# One Viewer Process and Machine-Wide Admission Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver what a "single resident thrust.exe" was asked for: one process per viewer, no viewer outliving its session, and session admission decided for all boards together, without adding a daemon.

**Architecture:** The viewer stops spawning a console child: it swaps its hidden console for a new visible one (`FreeConsole` + `AllocConsole`) and watches its opener on a thread. Runners already share one machine-wide SQLite DB (`~/.thrust/board.sqlite`), so admission becomes machine-wide by reading the other live runs' open sessions from `runs`/`run_sessions`. It charges memory for sessions too new to show up in free memory, and serializes admission ticks with an `admit.lock` file next to the DB.

**Tech Stack:** Rust 2024, `windows-sys` 0.61 (features already enabled: Console, ToolHelp, Threading), rusqlite via `thrust-store`, `fs4`-style `FileExt` locks as `RunnerLock` uses them.

**Spec:** this plan's Design section. It extends `docs/superpowers/specs/2026-12-15-runner-resilience-design.md` §2–3 (admission) and the Claude Code UI plan's viewer (`docs/superpowers/plans/2026-12-15-thrust-claude-code-ui.md`).

## Design

**Decision: no resident daemon.** Each request is met by a smaller mechanism:

| Asked for | Met by | Why not a daemon |
|---|---|---|
| One process per viewer | `AllocConsole` in the viewer itself (Task 1) | The second process exists only to get a console window. A daemon would still need a process per viewer for Claude's `host.process.open` pipes. |
| Clean up after a dead session | Opener watch (landed in 1812fd4), now in-process (Task 1). Runner sessions already die with their runner's Job Object. | Each piece has an owner that is alive exactly as long as needed. A daemon adds a process that can itself die or go stale. |
| Admission across boards | Shared DB + `admit.lock` (Task 2) | The DB is already machine-wide and transactional. A daemon would add IPC, a lifecycle and an upgrade path (a running daemon pins `thrust.exe`, so `cargo build --release` fails while it runs). |

Revisit a daemon only if something needs push notifications across sessions that polling the DB cannot give.

**Machine-wide admission rules** (changes to `admit::decide`):
- **Other sessions** (`others`): open sessions (`run_sessions.ended_at IS NULL`, `pid IS NOT NULL`) of other runs that are open (`runs.ended_at IS NULL`) and whose `runs.pid` is alive.
- **Warming sessions** (`warming`): open sessions of any live run, this one included, started less than `WARMUP` = 90 s ago. Their memory is not yet visible in `available`, so each one is charged `per_session`: `effective = available − warming × per_session`, used everywhere `available` was used except the step-down check.
- **Auto limit**: `max.min(cpus / 2)` is a machine-wide cap. This run's share is that cap minus `others`, floored at 0, then `min(ready + active)`. Its current `.max(1)` applies only when `others == 0`.
- **Unknown memory, auto**: `max.min(2)` is machine-wide too: minus `others`, floored at 0.
- **`Fixed(n)`** stays a per-run limit (an explicit user choice), but it is still gated by memory.
- **First session below the floor**: still always allowed, but only when `active + others == 0` (nothing runs anywhere). Otherwise it waits.
- **Waiting for other boards**: when the cap minus `others` is 0, the run returns `Wait("waiting for a slot: N sessions run on other boards")`.
- **Step-down**: unchanged (`active >= 2` in this run). Each runner steps down only its own sessions.
- **Lock**: one admission tick at a time per machine. `admit()` takes `admit.lock` (next to the DB) with a non-blocking try. If another runner holds it, the tick is skipped silently. The lock is held until this tick's `start` calls have inserted their `run_sessions` rows.

## Global Constraints

- Windows behavior is primary; unix must still compile and pass (`opener`/`AllocConsole` code stays `#[cfg(windows)]`, as `viewer.rs` already is).
- No new crate dependencies.
- `thrust ui viewer` stays the only viewer argv the plugin uses (`plugins/thrust-board-ui/hooks/viewer.ts`). Its output protocol (`ready`, `input <line>`) is unchanged. A headless task's `↗ Open in new window` uses `thrust ui session` instead (`crates/thrust/src/cli/session_window.rs`): a separate window on a plan-mode fork of the task's Claude session, which this plan does not change.
- Log lines are once per change, as the existing `Wait` reasons are (`last_wait`).
- Verify with `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace --no-fail-fast`. Use a worktree with its own `target` dir: the shared `thrust/target` is used by other sessions.

## Review Focus

1. **Viewer started from a terminal, not by Claude** (stdout is a console, not a pipe): `FreeConsole` would cut it off from its own output. It should exit 2 with `viewer: stdout must be a pipe` instead of hanging. *Test: Task 1, `viewer_refuses_non_pipe_stdout`.*
2. **A crashed runner left `runs.ended_at` NULL**: its dead pid must not count, or every other board under-admits forever. *Test: Task 2, `dead_runs_do_not_count_against_admission`.*
3. **Two runners tick at the same moment**: the second must skip its tick, not double-admit. *Test: Task 2, `busy_admit_lock_skips_the_tick`.*
4. **Unknown memory with other boards running**: the cap of 2 must be machine-wide. *Test: Task 2 unit test, `unknown_memory_cap_counts_other_boards`.*
5. **Other boards fill the machine while this board has ready work**: it waits with one log line, then claims when they finish. *Test: Task 2, `auto_workers_share_the_machine_with_other_boards`* (second phase).

---

### Task 1: The viewer is one process

**Files:**
- Modify: `crates/thrust/src/cli/viewer.rs`
- Test: `crates/thrust/tests/viewer.rs`

**Interfaces:**
- Consumes: `opener() -> Opener` and `enum Opener { Watch(HANDLE), Gone, Unknown }`, already in `viewer.rs` (commit 1812fd4).
- Produces: `thrust ui viewer` as a single process. `thrust ui viewer console` is removed: any extra argv returns 2.

- [ ] **Step 1: Write the failing tests** in `tests/viewer.rs` (keep the two existing opener tests):

```rust
#[test]
fn viewer_is_one_process() {
    let mut v = Command::new(cargo_bin("thrust")).args(["ui", "viewer"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().unwrap();
    let mut out = BufReader::new(v.stdout.take().unwrap());
    let mut first = String::new();
    out.read_line(&mut first).unwrap();
    assert_eq!(first.trim(), "ready");
    assert_eq!(children_of(v.id()), 0, "the viewer must not start a console child");
    drop(v.stdin.take()); // EOF on stdin ends it, as before
    assert_eq!(wait_secs(&mut v, 5).code(), Some(0));
}

#[test]
fn viewer_refuses_non_pipe_stdout() {
    let out = Command::new(cargo_bin("thrust")).args(["ui", "viewer"])
        .stdin(Stdio::piped()).stdout(Stdio::null()).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("viewer: stdout must be a pipe"));
}
```

`children_of(pid) -> usize` runs `powershell -NoProfile -Command "@(Get-CimInstance Win32_Process -Filter 'ParentProcessId=<pid>').Count"`. Integration tests cannot use `windows-sys` without a dev-dependency, and this plan adds none. `wait_secs` polls `try_wait` and panics after the limit.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p thrust-board --test viewer`
Expected: `viewer_is_one_process` fails (`left: 1, right: 0`). `viewer_refuses_non_pipe_stdout` fails (exit code is not 2).

- [ ] **Step 3: Implement in `viewer.rs`**

Do these in order in `run`:
1. Return 2 when `argv.len() != 2`.
2. Return 2 with `viewer: stdout must be a pipe` unless `GetFileType(GetStdHandle(STD_OUTPUT_HANDLE)) == FILE_TYPE_PIPE`.
3. Run `opener()`. On `Gone`, return 0.
4. Run `FreeConsole()` then `AllocConsole()`. If either fails, report `viewer: {os error}` and return 1.
5. On `Watch(h)`, start a thread that runs `WaitForSingleObject(h, INFINITE)` then `std::process::exit(0)`.
6. Run `console()` unchanged.

Delete `launch()` and the `CREATE_NEW_CONSOLE` spawn. Update the module doc: one process, a new console window, ends when stdin closes, `/close` is typed, or the opener dies.

- [ ] **Step 4: Run the tests to see them pass**

Run: `cargo test -p thrust-board --test viewer` (all 4 pass), then `claude plugin test plugins/thrust-board-ui` (42 pass).

- [ ] **Step 5: Manual check.** Open the pane's viewer in a Claude Code session: one window opens, and typing a line reaches the pane. Kill that Claude session: the window closes within 1 s, and `Get-Process thrust` shows no viewer.

- [ ] **Step 6: Commit** `fix(ui): the viewer is one process with its own console`.

### Task 2: Admission across boards

**Files:**
- Modify: `crates/thrust/src/runner/admit.rs` (inputs, rules, constants; drop the stale `#![allow(dead_code)]` and "wires this in separately" header line)
- Modify: `crates/thrust/src/runner/mod.rs` (load query, `AdmitLock`, `admit()`)
- Test: unit tests in `admit.rs`, integration tests in `crates/thrust/tests/run.rs`
- Docs: the admission paragraph in `crates/thrust/src/runner/mod.rs`'s module doc, and the `run` section of `plugins/thrust-board/skills/board/SKILL.md` (one sentence: `--workers auto` shares the machine with other boards' runs)

**Interfaces:**
- Produces:
  - `pub const WARMUP: Duration = Duration::from_secs(90);` in `admit.rs`
  - `Inputs { …existing…, pub others: usize, pub warming: usize }`
  - `pub struct Load { pub others: usize, pub warming: usize }` and `fn machine_load(&self) -> Result<Load, RunError>` on the runner loop in `mod.rs`
  - `pub fn admit_lock_path(db: &Path) -> PathBuf` (`<db dir>/admit.lock`) and `pub struct AdmitLock`, with `pub fn try_acquire(db: &Path) -> Result<Option<AdmitLock>, RunError>`. It is shaped like `RunnerLock` but non-blocking and returns `None` when busy, with no `.lock.json` holder file.

- [ ] **Step 1: Write the failing unit tests in `admit.rs`.** Defaults for these cases: `reserve 2 GiB`, `per_session 1 GiB`, `cpus 8`, `mem Some(available, total 16 GiB)`, other fields as given.

| test | inputs | expected |
|---|---|---|
| `auto_cap_counts_other_boards` | Auto{4}, available 12G, ready 5, active 0, others 3 | `Claim(1)` |
| `other_boards_at_cap_wait` | Auto{4}, available 12G, ready 5, active 0, others 4 | `Wait` containing `"4 sessions run on other boards"` |
| `floor_bypass_needs_an_idle_machine` | Auto{4}, available 1G, ready 2, active 0, others 1 | `Wait` containing `"waiting for memory"`; with others 0: `Claim(1)` |
| `warming_sessions_reserve_memory` | Auto{3}, available 4.5G, ready 3, active 0, others 0, warming 1 | `Claim(1)`; with warming 0: `Claim(2)` |
| `fixed_ignores_other_boards_in_its_limit` | Fixed(3), available 12G, ready 3, active 0, others 5 | `Claim(3)` |
| `unknown_memory_cap_counts_other_boards` | Auto{4}, mem None, ready 3, active 0, others 1 | `Claim(1)` |

Existing tests construct `Inputs`: add `others: 0, warming: 0` to them. They must still pass unchanged.

- [ ] **Step 2: Run them to see them fail.** Run `cargo test -p thrust-board --lib runner::admit`. It should not compile (the new `Inputs` fields are missing).

- [ ] **Step 3: Implement the Design rules in `decide`.** Then run `cargo test -p thrust-board --lib runner::admit`. Expected: all pass.

- [ ] **Step 4: Write the failing integration tests in `tests/run.rs`.** Reuse `Env`, `insert_run`, `dead_pid` and the fake-claude `enter/await/leave` script from `auto_workers_wait_below_the_floor_and_claim_above_it`.
  - `auto_workers_share_the_machine_with_other_boards`: create a second board with two tasks in the same DB. Call `insert_run(env, sid, task, worktree, std::process::id(), <10 min ago>, false, 0)` once per task: `insert_run` makes one run with one session, and two live runs count the same as one run with two sessions. Run this board with `--workers auto:3`, `THRUST_TEST_CPUS=8`, `THRUST_TEST_MEM` 12 GiB and three tasks. Expect peak `live` count 1. Phase 2: set the cap so the other board fills it (`auto:2`). Expect stderr to contain `waiting for a slot` exactly once. Then end the other run's sessions in the DB from the test thread after 1 s. Expect all three tasks Done.
  - `dead_runs_do_not_count_against_admission`: the same setup, but the other run's pid is `dead_pid()`. Expect peak 3.
  - `busy_admit_lock_skips_the_tick`: the test holds `AdmitLock::try_acquire(&db)` for 2 s and then drops it. Expect no `live` entry before the drop, and all tasks Done after it.

- [ ] **Step 5: Run them to see them fail.** Run `cargo test -p thrust-board --test run auto_workers_share dead_runs busy_admit`. Expected: they fail (peak 3 where 1 is expected; claims while the lock is held).

- [ ] **Step 6: Implement the runner side in `mod.rs`.**
  - `admit()` first runs `AdmitLock::try_acquire`. On `None`, it returns `Ok(())`. It keeps the guard until the function returns.
  - It then fills `others` and `warming` from `machine_load()`. That is one read query joining `run_sessions` to `runs`, then `crate::proc::pid_alive(runs.pid)` per distinct run. `started_at` is parsed with `clock::parse_iso` and compared with `Clock::now() - WARMUP`. Rows that do not parse count as warming.
  - A failure in `machine_load` logs once (`last_wait`-style) and falls back to `others 0, warming 0`, so a DB hiccup never stalls a board.

- [ ] **Step 7: Verify.** Run `cargo test -p thrust-board --test run` (all pass, including the existing auto/step-down tests). Then run the full Global Constraints commands.

- [ ] **Step 8: Commit** `feat(runner): admission counts every board's sessions on the machine`.
