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
  --no-fail-fast` are green at the gate-t4 merge; `cargo xtask ci` was green at 2a70036 (first pass); `cargo xtask ci` is green on the final lane merge (0bcbc7b).
- Not merged: `codex/board-ui` (uncommitted work by another tool).

## Second pass: seven lanes

After the first wave, the rest of the board ran as seven long-lived subagents ("lanes"), one
per dependency chain, each in one worktree for its whole life, committing per task and
merging `main` before each task. All of them landed on main:

1. Gate: scope-routing, gate-friction.
2. Pool and context: pool-cargo-env, pool-hardening, context (section manifest,
   `THRUST_CTX_OFF`), report context deciles.
3. Scaffold: scaffold-apply, scaffold-planner, scaffold-worker, co-change, scaffold-prove.
4. Plan quality: calib-loops, lint-backtest, preflight-context, preflight-wire, ops-export.
5. Runner and autonomy: continuation-choice, session-series, restart-policy (context knee),
   tuning-registry, canaries.
6. Bench and eval: bench-check, fixtures-strata/edge/long, replay-eval, judge-shadow.
7. Learning: learn-contracts (schema v14), failure-ledger, memory-evidence, context-ppr,
   plan-recall, tune-loop.

Every board task's code is now on `main`. Integration fixes the planner made at merge time:
four conflicts in the shared hot files (cli/mod.rs, args.rs, service/mod.rs, roles.rs,
gate/mod.rs; each resolved by keeping both sides), `--judge` in the usage text, the action
count (61), and a route test that only passed on a low-memory host.

## Board bookkeeping still to do

The board is paused and doesn't know about the direct landings. Its tasks can only be closed
through `task verify` or the merge queue, which runs a full `cargo xtask ci` per item (about
45 items at ~6 min each). Options: let the merge queue land them (slow, but the board's
record becomes accurate), or leave the board as history and start the next board from `main`.
The four `*-fix-1` tasks are obsolete: their parents' code is on main and green.

## Next steps

- Decide the board bookkeeping above.
- Turn on `worktrees.pool` in `.thrust/settings.json` and try it on the next board.
- Rerun the PreToolUse bench on an idle machine or the Windows CI runner (lane runs measured
  17-18 ms idle but 49-430 ms under parallel builds).
- Canaries for the 19 lint codes that still have none (they need an archmap or scaffold
  context), and docs/tuning.md for `tune propose` / `tune regressions`.
- Wire `tune propose` to `cargo xtask eval` results; make the context-budget and PPR knobs
  registry-backed so an accepted proposal needs no code change.
- Scaffold: replay showed -17% critical path on Tuning 1 (under the ADR 0002 20% kill bar);
  measure on a board planned with interfaces before turning it on.
- Merge `codex/board-ui` when its owner finishes; delete the merged agent worktrees and the
  old `.thrust/worktrees/*` task worktrees.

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
- gate-t2 lanes: scope routing L5 writes a one-way decision directly; L2/L3 capped at 8 per
  generation. gate-friction allows redirects in the worktree only in scope or under a scratch
  dir (narrower than its acceptance), and agent-config fixture names under `tests/fixtures/**`.
- context: the manifest is an `observed` event (no schema change); repo memory is now an
  optional spawn section, so its prompt position moved and the budget grew ~34k chars.
- preflight: context cap from `THRUST_PREFLIGHT_CONTEXT_CAP` until tuned; MCP board start and
  `board resume` skip preflight; Defender performance-mode mapping is unverified.
- restarts: only with `THRUST_CONTINUATION=1`; no knee under 30 sessions; tune promote needs
  6+ pairs, an interval excluding zero and no landed loss.
- judge: opt-in `THRUST_JUDGE=shadow`, blocks memory propose up to 45 s, CLI flags untested
  against the real `claude`.
- learning: one unproven agent memory per prompt; failure resolutions only for gate reds;
  recall guesses task kind from the first word.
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
13. Disk: per-worker target dirs (~6.5 GB each) plus old task-worktree targets filled C: to 0
    bytes mid-run (LNK1180/1318). The runner and doctor should check free disk, and workers
    should build with `CARGO_INCREMENTAL=0`.
14. A rustc hung for 50+ min after the disk filled and held cargo's build-dir lock; later
    checks waited on "Blocking waiting for file lock" with no timeout.
15. Route tests depend on live machine memory (the admission cap): pin `THRUST_TEST_MEM` in
    every test that routes.
16. Parallel lanes conflict only in the shared hot files (USAGE text, flag lists, stub list,
    action enum). Generating those from one registry would remove the merge work.
