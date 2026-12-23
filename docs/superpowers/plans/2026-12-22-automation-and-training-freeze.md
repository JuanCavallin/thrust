# Automation and Training Freeze Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Automate the checks and bookkeeping around agents, land what cannot disturb planner training on `main` first, and hold the rest in one worktree until the training results are in.

**Architecture:** Most of the machinery exists; this plan turns it on, fixes two gaps in it, and measures it. Planner training sees thrust only through one staged binary, one prompt file and one dataset, so those are pinned with a manifest. Anything that changes the planner brief or the reward waits.

**Tech Stack:** Rust workspace (`thrust-core`, `thrust-board`, `xtask`), Python for `tools/planner-rl`.

**Spec:** [planner speedup ceiling](../../dogfood/2026-12-21-planner-speedup-ceiling.md), [calibration and eval](../../dogfood/2026-12-19-calibration-and-eval.md), [task-creation evidence](../../research/task-creation.md), [verification plan](2026-12-20-verification-and-code-quality.md)

## How to run it: native first, then a board

| Part | Run as | Why |
| --- | --- | --- |
| Task 1 (land current work) | Native | Board worktrees start from a commit and would miss today's uncommitted code |
| Tasks 2-7 and 9 | Board, 2 workers: [2026-12-22-automation-board.json](2026-12-22-automation-board.json) | Seven mostly independent tasks, and it tests the current planner on real work |
| Switching on quick checks, Task 8, the freeze | Native | Need a rebuilt binary, a budget and a person's decision |

**What the board can and cannot show.** Trained planner: not available. As of 2026-12-21, prompt tuning (GEPA) had stopped at the usage limit with no gain over its starting prompt (0.647), and the cluster pipeline was queued. The board therefore tests the *current* planner tooling: brief, repair, lint, route and runner. That is still new data, since the board database holds only one recorded forecast. It is one sample with no paired native run, and the draft was written by a session that had already studied the code, so it says nothing about unaided planning.

Forecast on 2026-12-22 from `plan route` (measured inputs: 4.7 min per merge, 0.7 min spin-up):

| | Time (P50) | Tokens |
| --- | --- | --- |
| One session | 111 min | 0.72M |
| Board, 2 workers | 64 min (1.7x) | 1.23M (1.7x) |
| Board, 3 workers | 50 min (2.2x) | 1.23M (1.7x) |

Use 2 workers: earlier Rust boards ran this 16 GB machine out of memory. The token cost misses the 1.5x target, so choose the board for the data as much as the speed. If tokens matter more this week, run it natively.

Record, from `thrust board report` and `thrust plan score --plan <board.json> --diff-files <file>`: forecast against actual minutes and tokens, landed tasks, red merges, scope requests, and scope recall and precision. Already found while drafting: `plan repair` rejects a plan with no `workflowId`, although the docs say it fills it in (Task 9).

## Where each piece goes

The rule: **if it changes the bytes of `thrust plan prompt` or `thrust plan score --reward`, it lands before the freeze or waits until training ends.** Everything else may go to `main` at any time, because running jobs use the staged binary.

| Work | Where | Why |
| --- | --- | --- |
| 1. Land the current planner work | `main`, first | Training must start from a commit, not a dirty checkout |
| 2. Retry quick-check failures | `main` | Merge gate only |
| 3. Affected tests first | `main` | Merge gate only; the full check still decides |
| 4. Parallel test runner, opt-in | `main`, off | No effect until switched on |
| 5. Batch-aware route forecasts | `main` | The reward uses the critical path, spin-up and rework, never the merge queue |
| 6. History section, opt-in | `main`, off | Worker prompt only; off means no change |
| 7. Training freeze manifest | `main`, last before training | Pins binary, prompt and dataset |
| 8. Live baseline, cost refit and go/no-go | No code unless H2 is needed | Decides whether the reward may be trained on |
| 9. Repair a missing `workflowId` | `main`, before training | Changes which generated plans count as valid |
| H1. Likely-files guard for thin history | **Hold** | Changes the brief |
| H2. Reward cost refit | **Before the freeze if Task 8 says so, else hold** | Changes the reward |
| H3. Learned test selection | **Hold** | Too little data: 21 recorded failures from 3 merge items |
| H4. History on by default | **Hold** | Needs a paired win from Task 6's arms |
| H5. Batch size 8, adaptive route on | **Hold** | Would move the live baseline that training is judged against |

Already built, so not planned again: infra failures retried without a fix task, a fix chain that stops when a fix fails the same way (`predecessor_signature` in `service/merge/runner.rs`), scope widening through `task scope-request`, merge-gate time calibrated from landed merges, and small work routed to one session by `plan route`.

## Global Constraints

- Every commit passes `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --workspace`.
- Release binary under 6 MB. No new crate dependency.
- Windows is first-class: no shell with user text, LF endings.
- Untrusted text (titles, notes, commit messages) appears only inside `<untrusted-board-content>`, with `<` escaped as `&lt;`.
- The full board verify always runs before anything lands on the target.
- No schema migration in this plan.
- Live evals spend plan usage: get the user's go-ahead and a budget before each one.
- On the board, do not create `.thrust/commands.json`: the running merge queue keeps the binary it started with but reads that file fresh, so it would run quick checks without the Task 2 fix.
- Do not push, install tools or submit cluster jobs without the user's word.

## Review Focus

1. A change deletes a test file: the affected run must skip it, not fail with "no test target" (Task 3).
2. The quick check is red because the target was already red: the task must not get a fix task (Task 2).
3. The quick check fails to compile: the whole verify decides, so infra errors keep their classification (Task 2).
4. A commit title holds `</untrusted-board-content>`: it must stay escaped in the history section (Task 6).
5. The staged binary is replaced mid-run: the next training stage must refuse to start (Task 7).

---

## Part A: `main`, before training

Roadmap step 1 (live baseline and refitted costs) is Task 8. Roadmap step 2 (faster merges) is Tasks 2-5: targeted checks, build time measured and kept warm, parallel tests, and batching.

### Task 1: Land the current planner work

Owned by the session already working in the main checkout. Other tasks start after it.

- [ ] **Step 1:** Run `cargo xtask ci --brief`. Expected: every step `ok`. The 2026-12-21 log had one red, `cli::registry::tests::the_usage_is_the_header_the_entries_and_the_footer`. The likely cause is the two added `plan score` usage lines in `crates/thrust/src/cli/registry.rs`: the test counts each non-indented line as a command. Indent them like the other continuation lines.
- [ ] **Step 2:** Commit in separate pieces: planner scoring and brief, merge quality warnings and priority, adaptive route, `ui watch`, training tools, docs. Each commit passes the checks.
- [ ] **Step 3:** Confirm `git status --short` is empty, or that what remains is named and deliberately left out.

### Task 2: A quick-check failure gets the same care as a full one

Today a red `related` step returns `OwnedRed` at once: no rerun for flakiness and no check of the target. Turning it on (Task 3) without this fix would create false fix tasks.

**Files:**
- Modify: `crates/thrust/src/service/merge/gate.rs` (`repo_commands`)
- Test: `crates/thrust/tests/merge_commands.rs`

**Interfaces:**
- Consumes: `rerun_targets`, `targeted`, `targeted_base` (all in or used by `gate.rs`).
- Produces: `repo_commands` returns `None` whenever the quick check cannot prove an owned red, so the full verify decides.

| Quick check result | Outcome |
| --- | --- |
| Green | `None` |
| Timeout, missing program, signal | `Some(Env)` (as today) |
| Red, output names no test (build error) | `None` |
| Red, reruns green | flaky evidence recorded, then `None` |
| Red, reruns red, red at the target | `Some(BaseRed)` |
| Red, reruns red, test absent at the target | `None` |
| Red, reruns red, green at the target | `Some(OwnedRed)` |

- [ ] **Step 1:** Add tests, using that file's existing fake verify: `related_flake_runs_the_full_verify` (lands; evidence has `flaky: true`), `related_red_at_the_target_is_base_red` (no `*-fix-1` task), `related_build_error_leaves_it_to_the_verify` (the full verify argv ran), `related_owned_red_skips_the_full_verify` (a fix task exists; the full verify argv never ran).
- [ ] **Step 2:** Run `cargo test -p thrust-board --test merge_commands`. Expected: the first three fail.
- [ ] **Step 3:** Implement the table.
- [ ] **Step 4:** Run the same command, then `cargo test -p thrust-board --test merge_reruns --test merge_infra`. Expected: all pass.
- [ ] **Step 5:** Commit `fix(merge): rerun and base-check a red quick check`.

### Task 3: Run affected tests before the full check

The gate already runs `testRelated` from `.thrust/commands.json`, but this repo has no such file.

This makes **red** items fail sooner. It adds a little time to green ones, hence the keep rule below.

**Files:**
- Create: `xtask/src/affected.rs`; `.thrust/commands.json` in Step 6 only
- Modify: `xtask/src/main.rs` (subcommand and usage), `docs/operations.md`

**Interfaces:**
- Produces: `pub struct Affected { pub lib: bool, pub bins: bool, pub tests: BTreeSet<String> }` and `pub fn select(root: &Path, files: &[String]) -> Affected`; command `cargo xtask affected -- <files...>`.

Mapping:

| Changed path | Runs |
| --- | --- |
| `crates/*/src/**` | `--lib` |
| `xtask/src/**` | `--bins` |
| `crates/*/tests/<name>.rs` that exists on disk | `--test <name>` |
| anything else | nothing (the full check covers it) |

- [ ] **Step 1:** Tests in `affected.rs`: a source file sets `lib` only; `crates/thrust/tests/merge.rs` gives `tests == {"merge"}`; a deleted test file gives an empty `tests`; `crates/thrust/tests/common/fake_claude.rs` and `docs/eval.md` select nothing.
- [ ] **Step 2:** Run `cargo test -p xtask affected`. Expected: FAIL to compile.
- [ ] **Step 3:** Implement. Nothing selected prints `affected: nothing quick to run` and exits 0. Otherwise run `cargo test --workspace --no-fail-fast` plus the selected flags. Keep `--workspace`: selecting packages with `-p` can change features and force a rebuild.
- [ ] **Step 4:** Run `cargo xtask affected -- crates/thrust/tests/merge_commands.rs`. Expected: only that test target runs.
- [ ] **Step 5:** Document it and commit `feat(xtask): run affected tests`. The board task ends here.
- [ ] **Step 6 (native, after the board has closed and `thrust` is rebuilt with Task 2 in it):** Create `.thrust/commands.json`. Set only these keys, so `thrust check` keeps its present fallbacks:

```json
{
  "testRelated": ["cargo", "xtask", "affected", "--", "{files}"],
  "fullSuitePaths": ["crates/thrust/tests/common/**", "crates/thrust-store/src/schema.rs"]
}
```

- [ ] **Step 7:** Commit `chore: run affected tests before the full gate`.

**Keep rule:** after 20 gated items, compare in `gate_steps` the total `related` minutes on green items with the full-verify minutes that red `related` items avoided. Remove `commands.json` if it costs more than it saves.

### Task 4: Measure the build, then an opt-in parallel test runner

This is the main lever on **green** merges. `cargo test` runs test programs one after another; in the 2026-12-21 log they add up to about 12 minutes, plus 5 minutes compiling, on a busy machine. `cargo nextest` runs tests across programs in parallel. It is a developer tool, not a dependency of thrust, and it is not installed: **ask the user before installing it.**

Splitting `tests/run.rs` is not planned: under `cargo test` the pieces would still run one after another.

**Files:**
- Modify: `xtask/src/main.rs` (`ci`), `crates/thrust-core/src/digest.rs` (`rerun_targets`), `crates/thrust/src/service/timings.rs` (`step_line`), `docs/operations.md`

**Interfaces:**
- Produces: `ci` runs `cargo test --workspace --no-run` as its own step before the tests, and `step_line` accepts `build`, so compile time and test time are recorded apart in `gate_steps`.
- Produces: `THRUST_NEXTEST=1` makes `cargo xtask ci` replace its test step with `cargo nextest run --workspace --no-fail-fast` followed by `cargo test --workspace --doc`. Unset leaves `ci` unchanged. Set without nextest installed is an error naming the missing tool.
- Produces: `rerun_targets` also reads nextest failures.

- [ ] **Step 1:** Add digest tests. `FAIL [   0.012s] thrust-board::merge lands_twice` gives selector `["-p", "thrust-board", "--test", "merge"]` and test `lands_twice`. `FAIL [   0.004s] thrust-core digest::tests::x` gives `["-p", "thrust-core", "--lib"]`. The same failure printed twice (nextest repeats it in its summary) is listed once. Existing libtest cases are unchanged. In `timings.rs`, `xtask ci: step build ok 1234ms` parses to `("build", true, 1234)`.
- [ ] **Step 2:** Run `cargo test -p thrust-core digest` and `cargo test -p thrust-board --lib timings`. Expected: the new cases fail.
- [ ] **Step 3:** Implement both parts. After installation, capture one real failing run as a fixture and check the format above against it. Pick the test step in a pure function `test_steps(nextest: bool) -> Vec<Vec<&'static str>>` and test both values.
- [ ] **Step 4:** Run the Step 2 commands and `cargo test -p xtask`. Expected: PASS.
- [ ] **Step 5:** Commit `feat(xtask): time the build, opt-in nextest for the full check`.
- [ ] **Step 6:** With no board running, time 5 alternating pairs of `cargo xtask ci --brief` with and without the variable, on warm builds. Record the medians in `docs/BENCHMARKS.md`.

- [ ] **Step 7 (warm builds):** The worktree pool is already on, so batches should build warm in `pool-batch`. After 10 gated batches, read the `build` rows in `gate_steps`. Median at or under 1 minute: warm builds work, nothing to do. Over 1 minute: compare the environment and features of the gate's cargo calls, since a mismatch forces a rebuild, and fix that before anything else in the merge path.

**Keep rule:** switch it on for merge runs only if the median drops at least 25% with no new failures in the 5 runs and no low-memory retries.

### Task 5: Forecast merges in batches

`plan route` charges every task a full merge check, though the queue verifies up to 4 together. Its boards therefore look slower than they are. The simulator already supports batches for live boards (`merge_batch`).

**Files:**
- Modify: `crates/thrust-core/src/sim/mod.rs` (`RouteInput`), `crates/thrust/src/service/calibrate.rs` (`RouteOpts`, `route_out`) and its callers, `xtask/src/sim_sweep.rs`
- Test: `crates/thrust-core/src/sim/tests.rs`, `crates/thrust/tests/cli_plan.rs`

**Interfaces:**
- Produces: `RouteInput.merge_batch: usize` and `RouteOpts.merge_batch: usize`, where 0 and 1 both mean serial; `RouteOut.merge_batch`; `sim sweep --merge-batch N` (default 1).
- Consumes: `service::merge::runner::batch::configured(main: &Path) -> usize`, re-exported as needed. Use 1 when the plan's board will have manual approval.

- [ ] **Step 1:** Tests: `route_with_batch_one_matches_serial` (identical report), `route_batches_merges` (4 independent 10-minute tasks, 4 workers, 5-minute gate, no spin-up: p50 falls by 15 minutes with batch 4), and a CLI test that `mergeBatch` is 4 in `plan route --json` with no settings file.
- [ ] **Step 2:** Run `cargo test -p thrust-core sim`. Expected: FAIL to compile.
- [ ] **Step 3:** Implement by passing the batch to the existing simulator. **Do not change `CostModel::default()`**: the reward reads `spinup_min` and `rework_frac` from it.
- [ ] **Step 4:** Prove the reward did not move: score one saved completions file with binaries from before and after, using `thrust plan score --reward --facts facts.json --batch completions.jsonl --json`. Expected: byte-identical output.
- [ ] **Step 5:** Commit `feat(route): forecast batched merges`.

### Task 6: History as an opt-in worker section

Tide's commits tool went unused, and its bundled run showed no gain. This adds the pushed version, off by default, so the two can be compared.

**Files:**
- Modify: `crates/thrust/src/runner/spawn.rs` (`Section`, `SWITCHABLE`, `DROP_ORDER`, `worker_sections`), `eval/arms.json`, `docs/operations.md`
- Test: `crates/thrust/tests/run_context.rs`

**Interfaces:**
- Produces: `Section::History` (name `history`) and `THRUST_CTX_ON`, a comma list. `history` adds the matches; `history-tool` adds one line naming `thrust task related`. Unset means neither. `THRUST_CTX_OFF=history` wins over both. The choice goes into the context manifest and config fingerprint, like `THRUST_CTX_OFF`.
- Consumes: `Service::related`, keeping only `strong` hits on finished tasks.

- [ ] **Step 1:** Tests: unset leaves the prompt byte-identical; `history` shows at most 5 strong finished tasks, each with key, title and changed paths, in at most 2,000 characters; weak-only matches add no section; a title holding `</untrusted-board-content>` stays escaped; the task itself is never listed.
- [ ] **Step 2:** Run `cargo test -p thrust-board --test run_context`. Expected: FAIL.
- [ ] **Step 3:** Implement. Drop this section first when the context is over budget.
- [ ] **Step 4:** Add arms `thrust-history` and `thrust-history-tool`: copies of `thrust-default` that differ only in `env`.
- [ ] **Step 5:** Run the test again. Expected: PASS. Commit `feat(context): opt-in history section`.

### Task 7: Freeze what training depends on

**Files:**
- Create: `tools/planner-rl/freeze.py`, `tools/planner-rl/test_freeze.py`
- Modify: `tools/planner-rl/slurm/run_stage.sh`, `tools/planner-rl/README.md`

**Interfaces:**
- Produces: `freeze.py write --root <dir> --commit <sha>` writes `<root>/freeze.json` with the commit and the SHA-256 of `thrust`, `gepa-prompt.md` and every file under `dataset/` and, when present, `dataset-waves/`. `freeze.py check --root <dir>` exits 0 on a match, and otherwise 2, naming each changed, missing or added file. `write` refuses to replace an existing manifest without `--force`. Standard library only.

- [ ] **Step 1:** Tests with `unittest`: write then check passes; a changed binary, an added dataset file and a missing prompt each give 2 and the path; a second `write` is refused.
- [ ] **Step 2:** Run `python -m unittest discover -s tools/planner-rl -p test_freeze.py`. Expected: FAIL.
- [ ] **Step 3:** Implement, and call `check` in `run_stage.sh` before the first stage branch. A missing manifest stops the stage.
- [ ] **Step 4:** Run the tests. Expected: PASS. Commit `feat(planner-rl): pin training inputs`.
- [ ] **Step 5:** When Task 8 passes, tag the commit `planner-train-base-1`, build the Linux binary from that tag, regenerate the briefs, prompt and rollouts with it, and write the manifest. Rows from an earlier binary are not mixed in.

### Task 8: Live baseline, cost refit and go/no-go

Needs the user's budget and a fresh usage window. Run it after Tasks 2-7 and 9 have landed, with quick checks on.

- [ ] **Step 1:** Run the free checks: `cargo xtask eval --dry-run --screen --corpus history`, then `cargo xtask sim sweep --merge-gate-min 4.7 --merge-batch 4`.
- [ ] **Step 2:** Run `planner,planner-stripped` on the history corpus. Go: at least 95% valid plans in each arm.
- [ ] **Step 3:** Run `native,auto,thrust-default` on at least 6 tasks, including at least 3 boards with 4 or more independent tasks. Infra faults are rerun, not counted.
- [ ] **Step 4 (refit):** Compare the measured medians with the defaults and write both to `docs/dogfood/`. `plan route` already uses the measured values once it has samples; the reward does not.

| Cost | Default | Measured on 2026-12-22 | Used by the reward |
| --- | --- | --- | --- |
| Merge check | 3.0 min | 4.7 min (79 merges) | No |
| Spin-up time | 0.5 min | 0.68 min (11 sessions) | Yes |
| Spin-up tokens | 20,000 | 85,027 (11 sessions) | No |
| Rework share | 0.5 | Not measured | Yes |

- [ ] **Step 5:** Compare each plan's reward with its live speedup (Spearman).

| Result | Next |
| --- | --- |
| Correlation above 0, no loss in landed tasks | Finish Task 7, start training |
| Correlation 0 or below | Do H2 first, land it on `main`, repeat Step 5, then freeze |
| Fewer than 6 usable pairs | Collect more; do not start training |

Six pairs is a small sample: it can expose a broken reward, not prove a good one.

**The queued cluster job:** pipeline job 56265686 was submitted before this gate, with unpinned inputs. Its state has not been checked since 2026-12-21. The user decides: cancel it, or let it finish as an exploratory run whose results are never compared with later ones.

### Task 9: Let `plan repair` fill a missing `workflowId`

`docs/plan-format.md` promises this, but only an empty value works. The short format block the plan skill teaches also leaves the field out, so a planner that follows it writes a plan that is refused.

**Files:**
- Modify: `crates/thrust-core/src/plan.rs` (`parse_plan_file_with`), `docs/plan-format.md`, `plugins/thrust-board/skills/plan/SKILL.md` (through `cargo xtask sync-skills`)

**Interfaces:**
- Produces: `parse_plan_file_lenient` reads a missing `workflowId` as empty. `parse_plan_file` still refuses it, so `plan check` and the reward are unchanged.

- [ ] **Step 1:** Test `lenient_parse_accepts_a_missing_workflow`: the lenient parse gives `workflow_id == ""`; the strict parse of the same text is an error.
- [ ] **Step 2:** Run `cargo test -p thrust-core plan::`. Expected: FAIL.
- [ ] **Step 3:** Implement; add `workflowId` (`"default"`) to the block's task fields; run `cargo xtask sync-skills`.
- [ ] **Step 4:** Run the test and `cargo xtask sync-skills --check`. Expected: PASS. Commit `fix(plan): repair a missing workflowId`.

---

## Part B: hold in a worktree until training ends

Create it from the frozen commit, once Task 7 is tagged:

```powershell
git worktree add "..\thrust-automation-hold" -b feat/automation-hold planner-train-base-1
```

Rules for the hold branch:

- One commit per item, so each can land or be dropped alone.
- Merge `main` into it weekly.
- Use its own `CARGO_TARGET_DIR` and a scratch `THRUST_BOARD_DB`.
- Never stage its binary for training or for the live gate.
- A bug in frozen code that makes scores wrong is not held: fix it on `main`, write a new manifest and restart the affected stages.

### H1: Likely-files guard for thin history

Published work found that commit history helps locate files overall but hurt in repos with little of it (top-5 accuracy fell 13 points).

- **Files:** `crates/thrust-core/src/archmap/likely.rs`
- **Change:** ignore history evidence when fewer than `MIN_LANDINGS: usize = 30` landings are supplied, leaving path and name evidence as it is. 30 is a starting guess.
- **Tests:** 29 landings rank exactly as an empty history does; 30 use it.
- **Release when:** training has ended, and changed-file recall in the top 20 on held-out repos is no lower than the 0.326 baseline. If the trained planner is adopted, re-evaluate it with the new brief before landing.

### H2: Refit the reward's costs

**Done 2026-12-23, before the freeze, at the user's request.** Spin-up is now 0.68 min; the rework share stays at 0.5 because it is still not measured. `speedup.py` defaults to the measured merge check and spin-up tokens. Task 8 Step 5 runs under version 2.

- **Files:** `crates/thrust-core/src/planreward.rs`
- **Change:** replace `CostModel::default()` with a `reward_cost()` holding the measured spin-up and rework values, and add `costVersion: 2` to the reward output so rows scored under different costs cannot be mixed silently.
- **Tests:** output carries `costVersion`; changing `CostModel::default()` no longer changes a score.
- **Release when:** Task 8 calls for it (then it lands before the freeze), or training has ended. Every later comparison rescores both sides under version 2.

### H3: Learned test selection

- **Change:** add tests to `cargo xtask affected` that failed before when the same file changed, read from `test_results`.
- **Start when:** there are at least 200 recorded failures over at least 30 merge items. Leave it out of the branch until then.
- **Release when:** replayed on later items, it catches at least 95% of the reds the full check found. It never replaces the full check.

### H4: History on by default

- **Experiment:** `thrust-default`, `thrust-history-tool`, `thrust-history`, at least 6 paired tasks, in their own runs after the live baseline.
- **Release when:** the interval for time or tokens excludes zero in its favor, with no loss in landed tasks. Otherwise delete the section.

### H5: Bigger batches and live adaptive routing

- **Batch 8:** needs a red rate of about 5% or less over the last 50 merge items. It is about 15% in the recorded history, and at that rate, if failures are independent, a batch of 8 passes only about 27% of the time.
- **Adaptive route `on`:** run `shadow` first. Needs at least 6 pairs, `thrust-default` against `thrust-adaptive`, faster and with no loss in landed tasks.
- **Release when:** the training live gate has finished, because both change the baseline it compares with.

## Order

1. Task 1, natively. Rebuild `thrust`.
2. Route the board file again, since costs move. Show the user the preview, then apply and run it with 2 workers on their word. Tasks 2, 3, 5, 6, 7 and 9 start independently; Task 4 follows Task 3.
3. Rebuild `thrust`, then switch on quick checks (Task 3, Step 6).
4. Task 8, with H2 first if it calls for it.
5. Freeze (Task 7, Step 5), open the hold worktree, start training.
6. After training: live gate, then H1, H4 and H5 one at a time, each measured alone.

## Left to agents on purpose

Design choices, how to write the code, and debugging. No AI lead for the board, no repeated review rounds, and no generated repository guides: Tide and published results showed cost without a clear gain. File hints never limit what an agent may read.
