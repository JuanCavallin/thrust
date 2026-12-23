# Runner resilience: memory-aware workers, self-clearing blocks, restart guidance

Date: 2026-12-15. Status: approved for implementation. Follow-up (out of scope): `thrust run --stay`.

## Problem

`thrust run` sessions were killed by an interactive Claude session freeing memory on a 16 GB
machine. Killing the runner (Job Object `KILL_ON_JOB_CLOSE`) ends every session; recovery on the
next start (`runner/recover.rs`) is safe, but nothing restarts it and nobody is told. The worker
count is fixed (`--workers`, default 2), so a big machine runs slowly and a small one runs out of
memory. A task blocked on something outside the board (a missing tool, low memory) stays blocked
until a person runs `task retry`.

## Goals

1. The runner never starts a session that would push the machine below a memory floor, and
   steps down (stops one session cleanly) when memory is critically low, instead of being killed.
2. `--workers auto[:max]` sizes concurrency from free memory, CPUs, ready tasks and a cap.
3. A task can be blocked with a machine-checkable condition that the runner re-checks and clears.
4. Sessions are told that a run died and how to restart it, and that the way to free memory is
   `board pause`, never killing `thrust run`.

No new crates. Two `windows-sys` features may be added (`Win32_System_SystemInformation`,
`Win32_System_ProcessStatus`, and `Win32_System_Registry` for the fresh PATH below). PreToolUse
gate latency is untouched: nothing here runs in PreToolUse.

## 1. Memory probes (`crates/thrust/src/proc/mem.rs`)

```rust
pub struct MemInfo { pub available: u64, pub total: u64 }   // bytes
pub fn system_memory() -> Option<MemInfo>;
impl TreeChild { pub fn memory_bytes(&self) -> Option<u64>; } // current, else peak, of the tree
pub fn fresh_path() -> Option<OsString>;
```

- Windows: `GlobalMemoryStatusEx` (`ullAvailPhys`, `ullTotalPhys`). Tree memory:
  `QueryInformationJobObject(JobObjectExtendedLimitInformation).PeakJobMemoryUsed` (peak commit
  of the job; good enough as an upper estimate).
- Linux: `/proc/meminfo` `MemAvailable`/`MemTotal`; tree memory = sum of `VmRSS` of processes
  whose pgid is the session's group (scan `/proc/*/stat`).
- macOS: `sysctl hw.memsize` for total; available = (free + inactive + speculative pages) ×
  page size via `host_statistics64` if `libc` exposes it, else `None`. Tree memory may be `None`.
- Any failure returns `None`; callers treat `None` as "unknown" and fall back (never block).
- `fresh_path()`: Windows reads `Path` from `HKLM\SYSTEM\CurrentControlSet\Control\Session
  Manager\Environment` and `HKCU\Environment` (expanding `%VAR%`), joined machine-then-user, so a
  tool installed after the runner started is found. Other OSes return the process `PATH`.

## 2. Admission policy (`crates/thrust/src/runner/admit.rs`, pure)

```rust
pub enum Workers { Fixed(usize), Auto { max: usize } }          // "auto" = Auto { max: 4 }
pub struct Inputs { pub mem: Option<MemInfo>, pub reserve: u64, pub per_session: u64,
                    pub cpus: usize, pub ready: usize, pub active: usize }
pub enum Decision { Claim(usize), Wait(String), StepDown(String) }
pub fn decide(w: Workers, i: &Inputs) -> Decision;
pub struct SessionMem { /* rolling mean of observed peaks, seeded */ }
```

- `floor = reserve` (default 2 GiB, `THRUST_RUN_RESERVE` or `--reserve <size>`, sizes like
  `1500M`, `2G`). `critical = reserve / 2`.
- Limit: `Fixed(n)` → n. `Auto{max}` → `max(1, min(max, cpus / 2, ready + active,
  1 + (available - floor) / per_session))` when memory is known; with unknown memory, `min(max,
  2)`.
- Memory gate (both modes): starting one more session needs `available >= floor + per_session`.
  If `active == 0` the first session is always allowed (a board must make progress), with a
  logged warning when below the floor.
- `StepDown` when `available < critical` and `active >= 2`: stop the newest session.
- `Claim(k)`: k more sessions may start now (`k = limit - active`, ≥ 0). `Wait(reason)` when
  k would be > 0 but memory prevents it; the reason is logged once per change, not every tick.
- `SessionMem`: starts from the meta key `runner.sessionMem` if present, else 1 GiB; each ended
  session with a reading updates an exponential mean (α = 0.3) clamped to [256 MiB, 8 GiB]; the
  runner writes it back to `meta`. No schema change.

## 3. Runner wiring (`runner/mod.rs`, `runner/spawn.rs`)

- `--workers N | auto | auto:N`, `--reserve <size>`; `runs.workers` stores the max (auto: N).
- Each loop tick, before claiming, `decide` with live inputs (`system_memory()` at most once a
  second, `available_parallelism()` once). `Session::memory_bytes()` is sampled when a session
  ends and fed to `SessionMem`.
- `StepDown`: kill the newest session's tree, stash-reset its worktree and put its task back to
  ready **without counting an attempt** (the same path as a signalled stop of one session), log
  `low memory: stopped <key> (<avail> free); no new session for <n> s`, then wait before claiming
  again: 60 s, doubling with each further step-down up to 16 min, and back to 60 s after 30 calm
  minutes. The wait never holds when no session of this run is left.
- The run report and `--json` output carry `workersMax` and the step-downs.

## 4. Blocks that clear themselves

Conditions (`crates/thrust-core/src/unblock.rs`, pure parse + evaluation over a probe trait):

| Condition | Satisfied when |
|---|---|
| `needs:<program>` | the program resolves on `fresh_path()` (`proc::resolve_binary`); a plain name only, no separators |
| `mem:<size>` | `system_memory().available >= size` |
| `file:<relative path>` | the path exists under the repo root; absolute paths and `..` refused |
| `after:<RFC 3339 time or duration like 30m>` | now ≥ that time (a duration is resolved at block time) |

- No shell and no arbitrary commands: an agent-written condition can never execute code.
- Several conditions may be joined with `,` (all must hold). At most 8, each ≤ 200 chars.
- `thrust task block <id> <reason> [--until <cond>]` stores the condition (migration: `ALTER
  TABLE tasks ADD COLUMN unblock_when TEXT`). `task retry` and any other status change clear it.
- `Service::release_satisfied(board_id) -> Vec<TaskId>`: blocked tasks whose condition holds go
  back to ready, attempts not counted, event `task.unblocked` with the condition.
- Called by the runner at start and every 60 s, and by `thrust board show`. Hooks never call it.
- `board show` and the map render `blocked (until needs:uv)`; the condition is untrusted text and
  appears in human output only inside `<untrusted-board-content>`, `<` escaped.

## 5. Restart and memory guidance

- SessionStart (only at start or first sight of a board, same as the existing state line): if an
  open board has a `runs` row with `ended_at IS NULL` whose pid is dead, add one line:
  `Thrust run for board <id> stopped without cleaning up (<n> sessions interrupted). Restart with
  `<cli> run --board <id>` after asking the user; its tasks recover automatically.` Read-only:
  the hook never starts a run and never creates the DB. The same line adds: `To free memory, run
  `<cli> board pause` (running sessions finish, no new ones start) or use fewer workers; never
  kill thrust run.` Output is unchanged when no such run exists, so golden parity
  (`tests/golden/`) holds.
- Board skill and board-worker skill (outside the generated plan-format block): document
  `--workers auto`, `--reserve`, `task block --until`, and the pause-not-kill rule.

## Testing

- `admit::decide`: table tests for every branch (fixed/auto, unknown memory, first session
  below floor, step-down threshold, ready-limited, cpu-limited, cap).
- Condition parse/evaluate: table tests with a fake probe, including refused inputs (`../x`,
  `/etc/x`, `needs:a/b`, too many conditions).
- Probes: `system_memory()` is `Some` with `0 < available <= total` on Windows and Linux CI;
  a spawned child's `memory_bytes()` is `Some(>0)` on Windows and Linux.
- Integration (`tests/run.rs` with `fake-claude`): `--workers auto:3` with `THRUST_TEST_MEM`
  override (`available,total` in bytes, test builds only via an env var read by `system_memory`
  when `THRUST_TEST_MEM` is set) waits below the floor and claims above it; a step-down requeues
  without an attempt.
- `task block --until needs:<missing>` stays blocked; after the condition holds,
  `board show` moves it to ready with event `task.unblocked`.
- SessionStart with a dead-pid open run prints the restart line; with no board prints nothing
  new.
