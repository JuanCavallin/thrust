# Dogfood: tuning board 2 (b_9780518d), 2026-12-17

The board ran under `thrust run --workers 6` until the user paused it, then switched to direct
implementation by subagents in this session: no `thrust run` and no merge queue. Each task ran
in its own git worktree with its own `CARGO_TARGET_DIR`. The planner merged into `main` and ran
the full suite at checkpoints.

## What landed on main

- From the runner: every committed task branch (context, fake-bench, merge-after,
  preflight-core, rust-codegen, scaffold-lints, worktree-pool, skills-profile WIP). Their gate
  reds were infra (link.exe 1108/1140, stale MSYS `/tmp`), not code.
- Runner/gate fix from the `thrust-fix` worktree (applied as a patch; that worktree was left
  untouched): per-port-slot TMP that outlives the session, so Git Bash's `/tmp` mount stays
  valid; explicit allow for headless board MCP tools, including the no-task path.
- Direct subagents: gate-t2, board-replay, skills-profile (finished), store-v13, security,
  check-tools, hooks-channel, adr-scaffold, evidence-doc, autonomy-core, autonomy-apply,
  test-reruns, report, gate-t4, small-fixes, worker-start-held, release-binary.
- Verification: `cargo fmt --check`, clippy `-D warnings` and `cargo test --workspace
  --no-fail-fast` are green at the gate-t4 merge; `cargo xtask ci` is green on the final head (2a70036).
- Not merged: `codex/board-ui` (uncommitted work by another tool).

## Board bookkeeping still to do

The board is paused and doesn't know about the direct landings. To close it: fast-forward
`feat/tuning-2` to `main` (done at the final head), then close each
landed task (the merge queue sees an ancestor branch), and drop the four `*-fix-1` tasks,
whose parents' code is on main and green.

## Next steps (open tasks, by lane)

1. Gate: scope-routing, then gate-friction.
2. Merge and pool: pool-cargo-env, then pool-hardening. Turn on `worktrees.pool` in
   `.thrust/settings.json` once they land.
3. Scaffold: scaffold-apply, scaffold-planner, scaffold-worker, co-change, scaffold-prove.
4. Plan quality: calib-loops, lint-backtest, preflight-context, preflight-wire (write
   `plan.forecast` as `data.p50`/`data.p80` in minutes; board replay and report read that
   shape), ops-export.
5. Runner and autonomy: continuation-choice, session-series, restart-policy (with the context
   knee task), tuning-registry, canaries.
6. Bench and eval: bench-check, fixtures-strata/edge/long, replay-eval, judge-shadow.
7. Learning: finish context (section manifest, `THRUST_CTX_OFF`), learn-contracts (schema v14),
   failure-ledger, memory-evidence, context-ppr, plan-recall, tune-loop (last).
8. Report: build the context-size-decile view (its note was truncated in the brief).

## Decisions to look over

- check-tools: `run_check` has no dir argument and runs in the git toplevel of the cwd. A test
  falls back to the board verify, then check; build and lint fall back to check only. 30 min
  timeout, 8 MiB output cap, logs in `.thrust/out/<handle>.log` for 30 min.
- security: the memory cap is now 5 per (session, bound task), with a 20-per-session ceiling
  (spec and plan docs still say 5 per session). memguard rejects memories naming `.thrust/` or
  `CLAUDE.md`. Its protected list duplicates `gate/contain.rs`.
- hooks-channel: the first note on a task still has no writer (pinned by tests and goldens).
  Approval claims are flagged unverified. CLI-only sessions get no message delivery because
  they have no session row.
- gate-t2: the audit diffs paths, not content, so a file dirty before the call and changed
  again isn't reverted. `task done` and the Stop audit still catch out-of-scope paths.
- gate-t4: a promoted allow rule skips the audit entirely; only `gate rules rm` revokes it.
  Learned allows apply interactively too. `observe()` scans `gate_runs`, which has no
  `(repo_key, shape)` index. T3 refusals carry no repo or scope.
- autonomy-apply: the autonomy setting lives in meta (Manual by default). The stall step is
  31 min. Bounded mode caps edits at 2 per generation and 10 per board. An edit and its
  `board.autoedit` event are written in two transactions.
- test-reruns: without `--no-fail-fast` in verify, a green targeted rerun is confirmed by one
  whole verify. A test missing on the base counts green.
- report: no prompt-prefix hash is stored yet, so everything shows as "unrecorded". Pinned vs
  promoted is inferred from the rule source. Red classification is by keyword.
- release-binary: the whole release profile is now opt-level "z": 5,977,088 bytes, about
  300 KB of headroom. Hook p95 is 18 ms when the machine is idle.
- skills: board-worker is at 348 of 350 words, so any growth in the card breaks `cli_help`.

## Dogfooding findings for thrust

1. The merge queue was the bottleneck: a full `cargo xtask ci` per item, serial, on a loaded
   16 GB box. Direct subagents plus checkpoint suites landed 17 tasks in about 4 hours of
   this session, against 14 landed by the runner over the board's whole life. test-reruns
   helps the red path, but the green path still pays the whole verify.
2. Infra reds create fix chains: 4 of 7 failures were link.exe out-of-memory or the stale
   `/tmp` mount, yet each got a `*-fix-1` task. Classify infra before spawning a fix task, and
   retry instead.
3. WIP held in `git stash` gets lost. Low-memory and stop paths stash into one repo-wide stack
   (17 entries, duplicated per task, never popped on requeue). Requeued tasks restart clean
   and only find old work if a human digs out the SHA. Use the checkpoint WIP commits instead.
4. A `wip(...)` commit on a task branch looked mergeable. Merging it turned three test
   binaries red. Mark incomplete branches.
5. Merges can silently revert landed work. One agent squashed onto a stale base, and its
   commit reverted two landed tasks. The merge queue needs a hold for a diff that deletes or
   reverts lines outside the task's scope that changed since its base.
6. Shared `target/` across checkouts corrupts builds. Cargo hashes workspace path packages
   relative to the workspace, so another session building a different checkout into the
   same `target/` swapped thrust-core artifacts (source fine, build saw old modules).
   `thrust doctor` could warn when `CARGO_TARGET_DIR` is shared.
7. `cargo test --workspace` fail-fast hides later failures. Gate output should use
   `--no-fail-fast` (or nextest) so one red binary doesn't mask others.
8. Cross-cutting pins break outside the scope: the schema version as a literal in 5 tests
   (now `SCHEMA_VERSION`), and the card text in `docs/card.md`, the synced skill and 19 golden
   files. One `xtask` regenerating all card copies would help.
9. Task text goes stale (binary sizes, half-landed work). Briefs must carry notes whole: a
   truncated note lost a requirement.
10. The hook bench under load is meaningless (93 ms loaded vs 17 ms idle). Warn on load.
11. A paused board keeps its runner draining sessions and a merge gate. After the run exited,
    running tasks went back to ready with WIP only in stashes.
12. Agent worktrees started from an old commit, not main HEAD. Each brief had to begin with
    `git merge --ff-only main`.
