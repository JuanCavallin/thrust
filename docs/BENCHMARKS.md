# Benchmarks

## PreToolUse hook latency

Every tool call in a Claude Code session runs `thrust hook PreToolUse` as a fresh process, so its
wall time is added to each call. Budget: **p95 ≤ 30 ms on Windows** (plan Global Constraints).

Run: `cargo bench -p thrust-board --bench hook` (add `THRUST_BENCH_ENFORCE=1` to exit 1 over
budget). The bench builds a repo with 5 open boards of 32 tasks each and times 200 runs per case,
after 10 warm-up runs, from process spawn to exit:

- `hook_pretooluse_noop`: a session that holds no task edits a file; the hook has no opinion.
- `hook_pretooluse_gate`: a worker edits a file inside its task's scope.

| Date | Commit | Machine | Case | p50 | p95 | max |
|---|---|---|---|---|---|---|
| 2026-12-14 | Task 12 | Windows 11, gnu toolchain, release | noop | 11.2 ms | 11.9 ms | 13.7 ms |
| 2026-12-14 | Task 12 | Windows 11, gnu toolchain, release | gate (renew only) | 14.0 ms | 14.7 ms | 16.3 ms |
| 2026-12-14 | Task 13 | Windows 11, gnu toolchain, release | noop | 11.3 ms | 11.8 ms | 13.3 ms |
| 2026-12-14 | Task 13 | Windows 11, gnu toolchain, release | gate (full decision) | 14.8 ms | 15.9 ms | 16.9 ms |
| 2026-12-14 | gate review fixes, A/B (busy machine) | Windows 11, gnu toolchain, release | gate, fixes | 15.5 ms | 21.2 ms | 30.1 ms |
| 2026-12-14 | gate review fixes, A/B (busy machine) | Windows 11, gnu toolchain, release | gate, before fixes (e56177a) | 16.2 ms | 19.3 ms | 35.0 ms |
| 2026-12-14 | gate review round 2, quiet (no builds, CPU 3-13%), run 1 of 3 | Windows 11, gnu toolchain, release | noop | 11.4 ms | 14.2 ms | 15.5 ms |
| 2026-12-14 | gate review round 2, quiet, run 1 of 3 | Windows 11, gnu toolchain, release | gate (full decision) | 15.1 ms | 18.4 ms | 20.6 ms |
| 2026-12-14 | gate review round 2, quiet, run 2 of 3 | Windows 11, gnu toolchain, release | gate (full decision) | 15.0 ms | 17.8 ms | 20.7 ms |
| 2026-12-14 | gate review round 2, quiet, run 3 of 3 | Windows 11, gnu toolchain, release | gate (full decision) | 15.1 ms | 18.9 ms | 20.5 ms |

Profile notes:

- A first version looked the repo up with `git rev-parse` plus `git config` on every call:
  p95 132 ms. Each git process costs about 40 ms on this machine. PreToolUse for any tool but
  Agent/Task now spawns no git at all.
- The gate finds the worktree by reading `.git` (directory, or the `gitdir:` file and
  `commondir` of a linked worktree) and `core.ignorecase` from the common `config`, so it spawns
  no git. It asks git only when that key matches none of the worker's boards, or when
  `GIT_DIR`/`GIT_WORK_TREE`/`GIT_COMMON_DIR` is set.
- The bench checks that the gate case reaches an explicit allow when headless, so it times the
  whole decision (DB read, lease renew, containment with realpath, scope match).
- The review-fix round was measured while other agents were compiling, so the A/B runs
  alternated the fixed build with a build of the commit before it. Paired runs were equal
  within noise, and every run swung by 5 to 10 ms. Existing write targets now cost one more
  file open (the hard-link count), and shell targets that are directories are walked (at
  most 2000 entries since round 2; past that the command is unknown). The bench's target does not exist, so neither cost shows up in it.
- Round 2's quiet runs ran the bench binary only after 15 s with no rustc, cargo or linker
  process. Each run then checked that none had started during it.
- `thrust --version` alone (process start, no DB) is about 10 ms of the totals above.
