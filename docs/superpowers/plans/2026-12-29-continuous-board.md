# Continuous, unattended board: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `thrust run --unattended` keeps one board going from a request until its goals are met or time ends, with no person needed.

**Architecture:** A new module, `service/unattended/`, holds the run's state, request goals, findings and hold reviews. The runner drives it through one background controller, which calls a planner or a read-only reviewer through the existing `service/judge.rs`. Existing paths apply the results: `plan apply --board` for new tasks, `Service::edit` for changes, and the merge gate for landing.

**Tech stack:** Rust workspace, SQLite (rusqlite), the existing fake Claude for tests, Python for `tools/study`.

**Spec:** `docs/superpowers/specs/2026-12-29-continuous-board-design.md` (approved 2026-12-29)

## Global constraints

- Without `--unattended`, behavior does not change, except the folder name and stub signatures (spec section 8).
- `--unattended` is refused from `.thrust/settings.json`, when `THRUST_HEADLESS` or `THRUST_SESSION` is set, and when `publish.remote` is set.
- No prompt mentions a time limit, a score, hidden tests, the browser project or past mistakes.
- Request, titles, notes, diffs and findings go into prompts and output as untrusted data, with `<` escaped.
- Limits: 60 unfinished tasks, 3 attempts per problem, 2 mechanical retries, 90 minutes without a merge, 10 minutes between goal reviews, 30 minutes of wind-down.
- Not touched: `weaken.rs`, `planreward.rs`, `eval/`, `xtask/`, `tools/bench/`, protected `tools/planner-rl` files, `looprun.rs`, `loop_filed`, the loop's permission file.
- Protected files this does touch: `service/merge/`, `proposals.rs`, `decision.rs`, `board.rs`, `roles.rs`, `settings.rs`, `causes.rs` (service and core), `cli/mod.rs`, `cli/decision.rs`. `protected.rs` keeps listing them, and gains `service/unattended/`.
- No new crates. Release binary under 6 MB.
- No Rust builds or tests while a grading is running.
- No commits unless the user asks. After each task, save `git diff` plus untracked files to the scratchpad as a restore point.
- Every task ends with `cargo fmt --check`, clippy with `-D warnings`, and the tests of the files it touched. The last task runs `cargo xtask ci`.

## Review focus

1. A run killed during a review or planning call: the next start repeats that call once and applies nothing twice (Task 7).
2. A malformed, late or empty model reply: nothing is applied, it is retried 3 times with growing waits, and workers continue (Task 7).
3. `main` moves between a reviewer's clearance and the landing: an identical diff lands, a changed one is reviewed again (Task 3).
4. A goal's quote that differs from the request only in line endings or spacing is accepted; an invented quote is refused (Task 5).
5. A finding that names a missing, renamed or out-of-repository path: the first two go to the planner, the last is refused (Task 8).

## Files

| File | Responsibility |
|---|---|
| `crates/thrust/src/service/unattended/mod.rs` | Turning a run on, its state, limits |
| `…/unattended/goals.rs` | Request goals and their evidence |
| `…/unattended/findings.rs` | Recording, routing and answering findings |
| `…/unattended/holds.rs` | Clearances and the hold reviewer |
| `…/unattended/ask.rs` | Prompts, reply schemas and parsing |
| `…/unattended/apply.rs` | Applying a planner reply |
| `crates/thrust/src/runner/controller.rs` | When to call whom; the background thread |
| `crates/thrust-store/src/schema.rs` | Migration v25 |
| `tools/study/wave.py`, `tools/study/watch.py` | One board per run; the alert window |

---

### Task 1: Folder clash and stub signatures

**Files:** `service/merge/mod.rs:211`, `service/task.rs:443`, `thrust-core/src/scaffold/{sig,rust,spec}.rs`; tests `worktree_mode.rs`, `scaffold_spec.rs`, `scaffold_codegen.rs`, and the tests that hard-code `.thrust/worktrees/<key>`.

**Produces:** `make_task_worktree(git, board_id: &str, key: &str, branch: &str, base: &str)`; folder `.thrust/worktrees/<board_short>-<key>`; `RustSig.has_body: bool`.

- [ ] Failing test `two_boards_with_the_same_task_key_both_start`: board A leaves its folder behind, board B starts the same key, and both folders exist.
- [ ] Failing test `a_recorded_folder_with_the_old_name_is_reused`.
- [ ] Failing tests: `pub struct P { pub x: f32, pub cb: fn(u8) -> u8 }` and `pub enum E { A, B { n: u8 } }` parse and render exactly once. `pub fn f() { 1 }`, `pub struct S { x: u8 } fn g() {}` and `pub trait T { fn a(); }` are still refused.
- [ ] Implement. When a spec gives both `fields` and a body, refuse with `give fields or a body, not both`.
- [ ] Run those test files; all pass.

### Task 2: The unattended run and its storage

**Files:** `schema.rs`, `service/unattended/mod.rs`, `runner/mod.rs` (`RunFlags`, `RunOptions`), `service/settings.rs:165`, `docs/help`; tests `thrust-store/tests/store.rs`, new `tests/unattended.rs`.

**Produces:**
- Migration v25: tables `request_goals`, `findings`, `hold_reviews`, `controller_calls`, `imported_failures`, and nullable `merge_items.hold_kind`.
- `struct Unattended { request: String, planner_session: String }`, stored as meta `run.unattended:<board>`.
- `Service::unattended(&self, board: &str) -> Result<Option<Unattended>>`, `Service::start_unattended(&self, board: &str, request: &str) -> Result<Unattended>`.
- Flags `--unattended --request <file> [--minutes N] [--at-least N]`. The two times stay in the runner's memory and are never stored or logged.

- [ ] Failing tests: v24 migrates to v25 with data kept; start is refused in each case under Global constraints; a restart with the same request keeps the state, and with another request is refused; child boards don't inherit it.
- [ ] Implement; the settings refusal reads `autonomy: unattended is an option of thrust run, not a setting`.
- [ ] Run the tests; all pass.

### Task 3: Typed holds and clearances

**Files:** `service/merge/{holds,runner,queue}.rs`, `unattended/holds.rs`; tests `merge_holds.rs`, `merge_batch.rs`.

**Produces:**
- `enum HoldKind { Wip, Reverts, Size, LockSource, Unreadable, WeakTests, LoopPolicy }`, `struct Hold { kind: HoldKind, why: String }`; texts unchanged.
- `holds::check(.., cleared: &Cleared)`, where `Cleared::All` is a person's approval and `Cleared::Kinds(set)` skips only those.
- `diff_identity(git: &Git, base: &str, head: &str) -> Result<String>`: SHA-256 of the full binary diff without index lines or hunk line numbers, whitespace kept.
- `Service::clear_hold(&self, task: &str, kind: HoldKind, identity: &str, reason: &str) -> Result<()>`; refuses `LoopPolicy` and any board that isn't unattended.

- [ ] Failing tests: clearing Size still holds on WeakTests; a clean rebase keeps the clearance; one changed line loses it; a clearance on an ordinary board is refused; `merge approve` works as before.
- [ ] Implement, looking up clearances after the rebase and just before the hold check, so batches use it too.
- [ ] Run the tests; all pass.

### Task 4: The hold reviewer, mechanical holds and a red `main`

**Files:** `unattended/{holds,ask}.rs`, `service/merge/runner.rs` (`fix`, `finish`, red-base pause), `service/task.rs:762`; tests new `unattended_holds.rs`, `merge_infra.rs`, `run.rs`.

**Produces:** `review_hold(svc, judge: &Judge, item: &MergeItem) -> Result<HoldVerdict>`, `enum HoldVerdict { Merge, Fix(String), Planner(String) }`; fix kind `review_fix`; task key `repair-main`.

- [ ] Failing tests:
  - a pass on a 6,000-line diff lands it; the reviewer saw every file, in parts of at most 60 KiB, and one failed part means Fix;
  - Fix creates `<key>-fix-1` on the same branch, and two failed reviews go to the planner;
  - a lock source other than crates.io is always Fix, without asking the model;
  - a failed rebase is retried twice, then goes to the planner;
  - a red `main` creates one `repair-main` task that may merge during the pause; the held item is queued again afterwards;
  - on an ordinary board the run still ends on a red `main`.
- [ ] Implement with the verifier's read-only flags and untrusted wrapping. crates.io means `registry+https://github.com/rust-lang/crates.io-index` or `sparse+https://index.crates.io/`.
- [ ] Run the tests; all pass.

### Task 5: Request goals and when a board is done

**Files:** `unattended/goals.rs`, `service/board.rs:330`, `service/wait.rs`, `report.rs`; tests new `unattended_goals.rs`, `service_board.rs`.

**Produces:**
- `struct Goal { id, quote, title, check: Vec<String>, status: GoalStatus, missing: Option<String>, waiting_for: Option<String>, commit: Option<String>, attempts: u32 }`; `enum GoalStatus { Open, Partly, Met, Parked }`.
- `add_goals`, `split_goal`, `judge_goal(id, verdict, commit)`, `list_goals`, `complete_board(board)`.

- [ ] Failing tests:
  - a quote not in the request is refused, and line endings and spacing are ignored when comparing;
  - no call deletes or rewords a goal; a split keeps the parent until all its parts are met;
  - Met needs a commit on `main` and a passing run of the goal's check at that commit;
  - a Met goal whose check later fails is Open again; the third failure parks it;
  - `settle` leaves an unattended board running when its tasks are done, `board wait` agrees, and only `complete_board` closes it;
  - the report lists every goal.
- [ ] Implement. Goal checks run through the same bounded command path and clean checkout as the board's verify command.
- [ ] Run the tests; all pass.

### Task 6: Leaf tasks, decisions and stuck tasks

**Files:** `service/{proposals,decision,reeval,task}.rs`; tests `service_proposals.rs`, `cli_decision.rs`, `cli_reeval.rs`.

**Produces:** `leaf_accepts(tx, board, p: &NewProposal) -> Result<bool>` beside `auto_accepts`; `Service::resolve_stuck(&self, task: &str, how: Stuck, why: &str)`, `enum Stuck { Widen(Vec<String>), After(Vec<String>), Replace, Drop }`; decision events gain `by`.

- [ ] Failing tests, one per rule in spec section 3: a clear leaf is accepted; one that overlaps an unfinished task without depending on it, has a possible duplicate, or would be the 61st task is not. Ordinary boards never auto-accept.
- [ ] Failing tests: the run's recorded planner can answer a decision only with a reason; a worker still can't; an escalation becomes an open decision; `Widen` and `After` make a blocked task ready or pending again on its old branch.
- [ ] Implement, then run the tests; all pass.

### Task 7: The controller, planner and goal reviewer

**Files:** `runner/controller.rs`, `unattended/{ask,apply}.rs`, `runner/mod.rs:1066-1177`; test new `unattended_run.rs`.

**Produces:**
- `controller::next(s: &Snapshot, now: Instant) -> Option<Call>`, a pure function; `enum Call { ReviewHold, Plan(Vec<Why>), ReviewGoals }`.
- Planner reply: `{goals, tasks, edits, stuck, branches, proposals, findings, decisions}`; each answer carries a `reason`. Reviewer reply: `{goals:[{id, verdict, commit, missing}], missed:[{quote, title, check}]}`.
- `apply_reply(svc, board, reply) -> Result<Vec<Refused>>`: goals first, then answers, then tasks through `plan repair` and `plan apply --board`. Refusals go into one correction turn.

- Goal order: a goal whose check can't run until another goal is met counts as blocked by it, so "unblocks the most" puts a runnable program entry point before the features only reachable through it.

- [ ] Failing unit tests for `next`: a hold comes before planning; one planner at a time; goals are reviewed only after finished work, with nothing ready and memory for another worker; the 10-minute gap, except when nothing is left; 90 minutes without a merge calls the planner; no new work in the last 30 minutes; at `--at-least` with all goals met it closes, before that it asks for deeper gaps.
- [ ] Failing run tests with the fake Claude:
  - an empty board and a request become goals and tasks, land, get reviewed, a waiting goal is planned next, and the same board closes;
  - a stub with a "done" task doesn't cross out its goal;
  - unmerged branches must be answered before new tasks are accepted;
  - Review focus 1 and 2.
- [ ] Implement. The controller runs on a background thread like `checkup`, is cancellable, is saved in `controller_calls` before it starts, and counts toward memory and usage. The run doesn't end while a call is open or work is owed.
- [ ] Planner prompt: `plan prompt`, plus the goal list, the board facts, and the planning rule of spec section 6. Nothing else.
- [ ] Run the tests; all pass.

### Task 8: Findings

**Files:** `unattended/findings.rs`, `cli/registry.rs`, `service/roles.rs`, `cli/mod.rs`, the gate's board-call allowlists, `service/task.rs:578`, `runner/spawn.rs`, the board-worker skill; tests new `findings.rs`, `gate_headless.rs`, `service_task.rs:1345`.

**Produces:** `thrust finding add --problem <t> --paths <p,..> --evidence <t> [--patch <file>] [--blocking]`, `thrust finding take <id>`, `thrust finding decline <id> --reason <t>`; `owners_of(tx, board, paths) -> Vec<Owner>`.

- [ ] Failing tests:
  - one per row of the table in spec section 4, including the message to a running owner and the prompt section for an unstarted one;
  - `task done` is refused while a finding is unanswered, naming its id;
  - an owner that ends without answering turns it into a leaf task;
  - a patch becomes a "review, test and merge" task and is never applied to another worktree; patches for the same files are grouped;
  - a blocking finding makes the reporter wait, unless that makes a cycle;
  - similar findings join and keep each reporter; at 60 tasks a non-blocking one is deferred and looked at again later;
  - Review focus 5; patches over 256 KiB are refused.
- [ ] Implement, then run the tests; all pass.

### Task 9: The study script, the watch and the RSI import

**Files:** `tools/study/{wave,watch,test_wave,test_watch}.py`; `unattended/import.rs`, `service/causes.rs`, `thrust-core/src/causes.rs`; test `causes.rs`.

**Produces:** `wave.py` starts one board with `run --unattended`; `watch.py --out <wave>`; `thrust loop import <board.sqlite>`.

- [ ] Failing Python tests: one board and one `run` per wave; a crashed run resumes the same board; the planner gets the request and none of `GAPS`, `RUST`, `COMMANDS`, `SCAFFOLD` or `MORE`; the watch raises each alert in spec section 10 once.
- [ ] Failing Rust tests: importing twice adds nothing; it refuses a running board or another schema version; two tasks with one cause rank as a cause; one mechanical failure does too; one ordinary failure doesn't.
- [ ] Implement. The import opens the study database read-only and writes only `imported_failures`. Command rules that every worker needs move from `RUST`/`COMMANDS` into the worker prompt.
- [ ] Run both test sets; all pass.

### Task 10: Whole check and trial

- [x] The steps of `cargo xtask ci` (run in parts), the release build, the hook benchmark, and all study tests.
  2026-12-29: 164 test programs, doctests and study tests pass; gate p95 18.5 ms. The release binary is 9.3 MB, over the
  6 MB budget: it was 8.8 MB before this work, so `cargo xtask size` fails either way.
- [x] A fresh reviewer reads the whole diff against the spec. Fix what it confirms.
- [ ] Trial of about an hour in a new folder, on a small project that causes each fault listed in the spec. Record each pass condition with its evidence.
- [ ] Report the result, and ask before starting the second browser run.
