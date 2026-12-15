# thrust-board (Rust) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A new public repo `thrust-board`: one Rust binary `thrust` plus two Claude Code plugins. Together they give lite-board parity, a scope gate, a zero-token board UI, a worktree merge queue and, last, a headless runner.

**Architecture:** Four crates.
- `thrust-core`: pure logic.
- `thrust-store`: SQLite, schema-compatible with the Node plugin.
- `thrust-git`: a git subprocess wrapper.
- `thrust`: the binary (CLI, hooks, gate, verify, merge, MCP, runner).

The plugins are text only and call the binary through a shell shim. Parity is proven against golden fixtures recorded from the TS bundle.

**Tech Stack:** Rust (edition 2024, MSRV 1.85).
- Libraries: rusqlite (bundled), serde/serde_json, clap, uuid, jiff, fs4, ureq (rustls), windows-sys, libc, thiserror, anyhow.
- Test tools: assert_cmd, insta, tempfile, proptest.
- Release and plugins: cargo-dist, release-please, Claude Code plugin + mod (`.tsx` hooks module).

**Spec:** `docs/superpowers/specs/2026-12-14-thrust-board-rust-design.md`. Section numbers (§N) below refer to it.

## Global Constraints

- Crate `thrust-board`, binary `thrust`, env prefix `THRUST_`, home `~/.thrust`, DB `THRUST_BOARD_DB` else `~/.thrust/board.sqlite`.
- Release binary under 6 MB, with no runtime dependencies. `cargo build --release` uses `lto = "fat"`, `codegen-units = 1`, `strip = true`, `panic = "abort"`.
- Dependencies are exactly the list in §3. A new crate needs a reason in the PR description.
- Windows is first-class:
  - No shell with user text.
  - Process trees are killed through a Job Object.
  - LF line endings (`.gitattributes`).
  - CI runs `windows-latest`, `ubuntu-latest` and `macos-latest`.
- Hooks never create the DB.
- `thrust hook <Event>` always exits 0 in interactive sessions.
- The headless gate denies on anything but an explicit allow.
- No network calls except `board push` / `board show` on a pushed board, and the installer.
- The default path never reads, stores or proxies a CLI login.
- No billing API keys reach a spawned agent (§10.4).
- Plugins contain no binaries and no minified or generated code: the plugin directory's scan rejects it.
- Untrusted text (titles, notes, claimant ids, message bodies) appears in human output only inside `<untrusted-board-content>`, with `<` escaped as `&lt;`.
- The PreToolUse gate's p95 must be at most 30 ms on the Windows CI runner. It is measured by `cargo bench -p thrust --bench hook` and checked in CI.
- Every commit passes `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test --workspace`.

## Review Focus

1. **A Windows path in a different case or with backslashes** (`SRC\a.ts`) must be judged like `src/a.ts` by both the gate and the overlap check. Owned by Task 2 (`casefold_scope_on_case_insensitive_fs`) and Task 13 (`gate_backslash_and_case_variants`).
2. **The person's own checkout is dirty when a merge lands.** The merge must never touch it: it waits and tells the planner. Owned by Task 18 (`target_worktree_dirty_requeues_and_stops`).
3. **The binary is missing or the wrong version while the plugin is installed.** Every hook stays silent except one SessionStart hint, and `/board` prints the install line. Owned by Task 15 (`shim_missing_binary_is_silent`) and Task 16 (`ui_missing_binary_band_hint`).
4. **The Node plugin and the Rust binary share one DB.** Rust opens a v3 file made by Node and migrates it. Node then refuses cleanly, and `doctor` says what to do. Owned by Task 6 (`opens_node_v3_db_fixture`) and Task 19 (`doctor_detects_both_plugins`).
5. **Two sessions call `thrust merge run` at once, or one is killed mid-rebase.** Exactly one processes the queue, and the next run recovers the worktree. Owned by Task 18 (`second_runner_exits_when_locked`, `recovers_mid_rebase_after_kill`).

---

## Milestones

| M | Tasks | Ships |
|---|---|---|
| M0 | 0-1 | golden fixtures, repo skeleton, CI |
| M1 | 2-11 | `thrust` CLI at parity with board-lite (+ related-work) |
| M2 | 12-13 | hooks + scope gate |
| M3 | 14-16 | board map, core plugin, UI mod (zero-token `/board`) |
| M4 | 17-19 | worktree mode + merge queue, `db check`, `doctor` |
| M5 | 20-21 | MCP stdio, releases, installers, marketplace |
| M6 | 22-23 | headless runner, live smoke, migration guide |

M3 is the first release worth installing, as `v0.1.0`. M4 is `v0.2.0`, M5 publishes, and M6 is `v0.3.0`.

---

### Task 0: Record golden fixtures from the TS bundle

**Precondition:** `feat/related-work` is merged into `thrust` main. Record against that main's `plugins/thrust-board/dist/thrust-board.mjs`, and write its SHA-256 into `tests/golden/SOURCE`.

**Files:**
- Create: `tools/record-golden/record.mjs`
- Create: `tests/golden/scenarios/*.json`
- Create: `tests/golden/expected/*.json`
- Create: `tests/golden/SOURCE`
- Create: `tests/golden/DIVERGENCES.md`
- Create: `xtask/src/golden.rs` (the normalizer)

**Interfaces:**
- Produces, the scenario format:
  ```json
  {"name": "...",
   "repo": {"files": {"path": "content"}, "worktrees": ["wt1"]},
   "steps": [{"argv": ["board", "create", "plan.json"],
              "session": "s1", "cwd": "repo|wt1",
              "stdin": "...", "files": {...}}]}
  ```
- Produces, the expected format: `[{"exit": 0, "stdout": "...", "stderr": "..."}]` per step, after normalization.
- Normalization:
  - ids become `<b1>` / `<t1>` / `<m1>`, numbered by first appearance;
  - ISO timestamps become `<ts>`;
  - temp paths become `<repo>` / `<wt1>` / `<db>`;
  - uuids elsewhere become `<uuid>`;
  - Windows backslashes inside normalized paths become `/`.

- [ ] **Step 1:** Write scenarios covering every CLI command and flag in the contract. That means each usage error, each exit code, each role FORBIDDEN path, a cross-board claim CONFLICT, the related guard (block, `--related`, amend), replan dry-run, verify green and red, verify cwd missing, and messages with the read cursor. Write at least one scenario per `it` in `packages/board-lite/src/{cli,service,roles}.test.ts`; this is ≥60 scenarios.
- [ ] **Step 2:** Write hook scenarios as stdin payloads per event, covering SessionStart with and without a board, UserPromptSubmit with the related block, PreToolUse Agent binding, PostToolUse Bash test/commit evidence, and SessionEnd release. These are ≥20 scenarios.
- [ ] **Step 3:** `node tools/record-golden/record.mjs --bundle <path> --out tests/golden/expected`. It runs each scenario in a fresh temp repo and DB, with `git init -b main` and a fixed author.
- [ ] **Step 4:** Rerun the recorder. The normalized outputs must be byte-identical across two runs. If not, normalize the remaining nondeterminism or drop it.
- [ ] **Step 5:** Commit the files and the `SOURCE` hash.

### Task 1: Repo skeleton, CI, release plumbing

**Files:**
- Create: `Cargo.toml` (workspace, profiles per Global Constraints)
- Create: `crates/{thrust-core,thrust-store,thrust-git,thrust}/Cargo.toml`
- Create: `xtask/`
- Create: `.gitattributes` (`* text=auto eol=lf`), `rust-toolchain.toml` (1.85), `deny.toml` (cargo-deny: licenses MIT/Apache/BSD/ISC/Unicode/Zlib, no git deps)
- Create: `.github/workflows/ci.yml`: a matrix of 3 OSes running fmt, clippy and test; `cargo deny check`; gitleaks; `claude plugin validate plugins/*` (job allowed to skip if the CLI is unavailable)
- Create: `.github/workflows/release-please.yml`, `release-please-config.json` (`release-type: rust`)
- Create: `LICENSE` (MIT), `README.md`, `SECURITY.md`, `CONTRIBUTING.md`, `docs/PRIVACY.md` (no data leaves the machine except `board push`)
- Create: `CLAUDE.md`, with the Global Constraints as its rules
- Move here: the spec and this plan into `docs/`; `docs/plan-format.md`, copied from `thrust` main

- [ ] **Step 1:** `cargo new` each crate. The `thrust` binary prints `thrust <version>` for `--version`.
- [ ] **Step 2:** Test `version_prints_semver`, using `assert_cmd`: stdout matches `^thrust \d+\.\d+\.\d+`.
- [ ] **Step 3:** Push to a new private GitHub repo `JuanCavallin/thrust-board` **only after the owner confirms**. CI is green on all three OSes.
- [ ] **Step 4:** Commit: `chore: workspace, CI, release-please`.

---

## M1: board parity

### Task 2: Paths and globs (`thrust-core::scope`)

**Files:**
- Create: `crates/thrust-core/src/scope.rs`, `crates/thrust-core/src/glob.rs`
- Test: in-file `#[cfg(test)]` and `crates/thrust-core/tests/scope_props.rs`

**Interfaces:**
- Produces:
  - `pub fn to_repo_path(raw: &str) -> Result<RepoPath, ScopeError>`
    - Rejects: empty, NUL, backslash, absolute, drive (`C:`), `..` segment, a second `repo:` prefix.
    - Strips `./`, collapses `//`.
  - `pub struct Scope { globs: Vec<Glob>, fold_case: bool }`
  - `pub fn Scope::parse(globs: &[String], fold_case: bool) -> Result<Scope, ScopeError>`
  - `pub fn Scope::matches(&self, path: &RepoPath) -> bool`
  - `pub fn overlaps(a: &Scope, b: &Scope) -> bool`: conservative.
  - `pub fn expand_braces(glob: &str) -> Vec<String>`: capped at 256 alternatives, else `ScopeError::TooManyAlternatives`.
- Semantics:
  - `**/` is zero or more directories.
  - `*` and `?` stay within one segment.
  - A slash-less glob is `**/<glob>` in both `matches` and `overlaps` (§9.2).
  - `repo:` qualifiers with different repos never overlap; an unqualified glob overlaps any repo.

- [ ] **Step 1:** Port the case lists from `packages/board-core/src/glob.ts`, `conflictGraph.ts` and `scope.test.ts` as table tests: `glob_matches_table` and `overlap_table`.
- [ ] **Step 2:** Add these tests:
  - `basename_glob_same_in_match_and_overlap`: `overlaps(["foo.ts"], ["src/a/foo.ts"])` is true, and `matches` agrees.
  - `casefold_scope_on_case_insensitive_fs`: with `fold_case = true`, `["src/**"]` matches `SRC/a.ts`, and `overlaps(["SRC/**"], ["src/x.ts"])` is true; with `false`, both are false.
  - `rejects_bad_paths`: each rejected input above gives its own `ScopeError` variant.
- [ ] **Step 3:** Add the property test `overlap_is_conservative`. Generate globs from the alphabet `{a,b,*,**,?,{a,b}}` over at most 4 segments, and paths over `{a,b,ab}`. Whenever some path matches both globs, `overlaps` must be true.
- [ ] **Step 4:** Run `cargo test -p thrust-core scope`. It should fail.
- [ ] **Step 5:** Implement. For overlap, match the two segment lists against each other with `**` backtracking. Two single-segment wildcards overlap iff their literal prefixes are prefix-compatible and their literal suffixes are suffix-compatible.
- [ ] **Step 6:** Run the tests again; they pass. Commit: `feat(core): repo paths, globs, conservative overlap`.

### Task 3: Plan schema, check, waves (`thrust-core::plan`)

**Files:**
- Create: `crates/thrust-core/src/plan.rs`
- Test: in-file, plus `crates/thrust-core/tests/plan_golden.rs` (cases from `planFile.test.ts` and `planCheck`)

**Interfaces:**
- Produces:
  - `pub struct PlannedTask { key, title, acceptance, write_scope: Vec<String>, depends_on_keys: Vec<String>, workflow_id: String, criteria: Option<Vec<Criterion>>, extra: serde_json::Map }`. `extra` keeps `tier`, `effort`, `skills`, `designRefs`, `agent`, `subagents` and `treatment` verbatim, so `board push` round-trips them.
  - `pub struct Criterion { id, text, test: Option<String>, manual: Option<bool> }`
  - `pub struct PlanFile { request: Option<String>, verify: Option<Vec<String>>, workspace: Option<Value>, tasks: Vec<PlannedTask> }`
  - `pub fn parse_plan_file(json: &str) -> Result<PlanFile, PlanError>`: accepts an array or an object.
  - `pub fn check_plan(tasks: &[PlannedTask], fold_case: bool) -> PlanReport`
  - `PlanReport { ok: bool, problems: Vec<Problem{code, message}>, waves: Option<Vec<Vec<String>>> }`
- Limits, copied from `operator.ts:29-46` and `coding.ts:209`:

  | Field | Limit |
  |---|---|
  | tasks | 1..=32 |
  | key | 1..=150 |
  | title | 1..=200 |
  | acceptance | 1..=2000 |
  | writeScope | 1..=50 items, each 1..=500 |
  | dependsOnKeys | ≤32 |
  | workflowId | 1..=64 |
  | criteria | ≤12 items: id ≤40, text ≤500, test ≤300 |

  Unknown top-level task fields are rejected, except the `extra` names above.
- Codes: `DUPLICATE_KEY`, `MISSING_TITLE`, `UNKNOWN_DEP` (unknown or self), `BAD_SCOPE`, `CYCLE` (message `a -> b -> a`), `SCOPE_CONFLICT`. `ok` iff the only problems are `SCOPE_CONFLICT`. Waves are greedy in input order, with no overlapping pair in a wave, and `None` on a cycle.

- [ ] **Step 1:** Write the tests:
  - `limits_table`: each limit, at the boundary and one past it.
  - `codes_table`: one case per code.
  - `cycle_message_format`
  - `ok_with_only_scope_conflicts`
  - `waves_greedy_input_order`
  - `extra_fields_round_trip`
- [ ] **Step 2:** Run them; they fail.
- [ ] **Step 3:** Implement with `serde` plus explicit validation. Report the first schema issue per task, as TS does.
- [ ] **Step 4:** Run them; they pass. Commit: `feat(core): plan file, plan check, waves`.

### Task 4: State machine and edit ops (`thrust-core::{state, edit}`)

**Files:**
- Create: `crates/thrust-core/src/state.rs`, `crates/thrust-core/src/edit.rs`

**Interfaces:**
- Produces:
  - `pub enum TaskStatus { Pending, Ready, Queued, Running, Review, Done, Blocked, Failed, Cancelled }`, with serde lowercase.
  - `pub fn can_transition(from, to) -> bool`, using exactly the table in `board-core/src/stateMachine.ts:20-38`.
  - `pub fn needs_reason(to) -> bool`: true for Blocked and Failed.
  - `pub enum BoardStatus { Draft, Running, Paused, Done, Cancelled }` and `pub fn board_can_transition`.
  - `pub enum EditOp { Add{..}, Update{..}, Remove{key}, ... }`, parsed from the ops JSON (1..=50 ops). `split`, `merge`, `reorder` and `pin` give `EditError::ServerOnly`.
  - `pub fn apply_edits(tasks: &[TaskView], ops: &[EditOp]) -> Result<Vec<TaskChange>, EditError>`. Only pending or ready tasks are editable. Remove is allowed for pending, ready or cancelled tasks with no dependents. A change to `acceptance` drops `criteria` unless the same op sets them. The whole plan is re-checked after the edit.

- [ ] **Step 1:** Write the tests:
  - `transition_table_exhaustive`: all 81 pairs against the TS table.
  - `edit_ops_table`: ported from `editOps.test.ts`, 23 cases.
  - `acceptance_edit_drops_criteria`
  - `server_only_ops_rejected`
- [ ] **Step 2:** Run → fail. Implement. Run → pass.
- [ ] **Step 3:** Commit: `feat(core): task/board state machines, edit ops`.

### Task 5: Related-work matcher (`thrust-core::related`)

**Files:**
- Create: `crates/thrust-core/src/related.rs`
- Copy: `tests/fixtures/related-cases.json`, from `packages/board-core/src/__fixtures__/` on thrust main

**Interfaces:**
- Produces:
  - `pub struct RelatedQuery { text: Option<String>, paths: Vec<String>, symbols: Vec<String> }`
  - `pub fn find_related(q: &RelatedQuery, tasks: &[RelatedTask]) -> Vec<RelatedHit>`
  - `RelatedHit { task_id, score: f64, strength: Strength, reasons }`
- Values:
  - Weights: text 0.5, paths 0.35, symbols 0.15.
  - Thresholds: weak 0.3, strong 0.7.
  - Text scores 0 unless at least 2 tokens are shared.
  - A hit is strong iff score ≥ 0.7 and (text > 0 or an exact commit symbol).
  - Cancelled tasks are skipped. At most 5 hits, sorted by score descending, then by id.
  - Tokenizer: split camelCase, lowercase, drop stopwords (copy the list), strip suffixes `ies/ing/ed/es/s`, keep tokens of length ≥3.

- [ ] **Step 1:** Write the tests:
  - `fixture_actions_match`: every case in `related-cases.json` yields its expected `attach`, `amend` or `new` action.
  - `scores_match_ts_within_1e9`: a scores table taken from the recorder, which dumps them.
  - `tokenizer_table`
- [ ] **Step 2:** Run → fail. Implement. Run → pass. Commit: `feat(core): related-work matcher`.

### Task 6: Store (`thrust-store`)

**Files:**
- Create: `crates/thrust-store/src/{lib,schema,tx,events}.rs`
- Test fixture: `tests/fixtures/node-v3.sqlite`, created by the Task 0 recorder from a scenario with 2 boards, messages and evidence

**Interfaces:**
- Produces:
  - `pub struct Store`
  - `pub fn Store::open(path: &Path, mode: OpenMode) -> Result<Store, StoreError>`, where `OpenMode::{ReadWrite, ReadOnly, NoCreate}`. Hooks use `NoCreate`.
  - `pub fn Store::write<T>(&self, f: impl FnOnce(&Tx) -> Result<T>) -> Result<T>`: `BEGIN IMMEDIATE`. Nested calls join the outer transaction. `SQLITE_BUSY` after `busy_timeout` maps to `StoreError::Busy`.
  - `pub fn Store::read<T>(&self, f: impl FnOnce(&Conn) -> Result<T>) -> Result<T>`
  - `pub fn Tx::append_event(&self, board_id: &str, ev: EventType, task_id: Option<&str>, session_id: Option<&str>, data: Value) -> Result<i64>`. It returns the seq, which is `MAX+1` per board.
  - `pub fn Tx::next_claim_token(&self) -> Result<i64>`
- Schema:
  - v1-v3 are byte-for-byte the DDL in `packages/board-lite/src/schema.ts:10-50`, including the v2 `repo_root` rewrite.
  - v4 is defined in §3.
  - Version is stored in `meta('version')`. Migration: read the version outside a transaction; if behind, run `BEGIN IMMEDIATE`, re-read, apply, commit.
  - A newer file gives `StoreError::Newer { file, binary }`, which displays as "board database is newer than this binary".
- Pragmas are set in this order: `busy_timeout=5000`, `journal_mode=WAL`, `foreign_keys=ON`, `synchronous=NORMAL`.

- [ ] **Step 1:** Write the tests:
  - `fresh_db_reaches_v4`
  - `opens_node_v3_db_fixture`: copy the fixture, open it read-write, and check it is at v4 with every row preserved (boards, tasks, events) and existing tasks' `claim_token` NULL.
  - `newer_db_refused`
  - `no_create_mode_leaves_no_file`
  - `seq_contiguous_under_contention`: 8 threads × 50 appends on one board give seqs 1..=400 with no gaps.
  - `nested_write_joins_outer`
  - `busy_maps_to_error`: a second connection holds `BEGIN IMMEDIATE` past a 200 ms test timeout.
- [ ] **Step 2:** Run → fail. Implement. Run → pass. Commit: `feat(store): schema v1-v4, transactions, events`.

### Task 7: Git wrapper and repo key (`thrust-git`)

**Files:**
- Create: `crates/thrust-git/src/{lib,cmd,repo}.rs`

**Interfaces:**
- Produces:
  - `pub struct Git { cwd: PathBuf }`
  - `pub fn Git::run(&self, args: &[&str]) -> Result<Output, GitError>`. It always prepends `-c core.hooksPath=<empty tmp dir created once per process> -c core.autocrlf=false -c core.quotepath=false` (plus `-c core.longpaths=true` on Windows). It sets `GIT_TERMINAL_PROMPT=0` and hides the window. The default timeout is 60 s. Errors matching `index.lock` / `could not lock config file` retry after 100, 300 and 900 ms.
  - `pub fn Git::run_admin(&self, args)`: as `run`, plus a per-repo `fs4` lock file `<common-dir>/thrust-worktree.lock` for `worktree` subcommands.
  - `pub fn repo_key(cwd: &Path) -> Result<Option<RepoId>, GitError>`. It runs `rev-parse --path-format=absolute --git-common-dir --show-toplevel` with a 5 s timeout. It returns `None` outside a repo, and `GitError::TooOld` when the output is not absolute (git < 2.31).
  - `RepoId { key: String, toplevel: PathBuf, fold_case: bool }`. The key is normalized as in `repo.ts`: resolve, `\`→`/`, strip trailing `/` except at root or `X:/`, lowercase on win32. `fold_case` comes from `core.ignorecase`.
  - `pub fn validate_rev(s: &str) -> Result<(), GitError>`: no leading `-`, no whitespace, no NUL.

- [ ] **Step 1:** Write the tests:
  - `hooks_never_run`: install a failing `pre-commit` in the repo, and `git commit` through `Git::run` still succeeds.
  - `repo_key_same_for_worktrees`
  - `repo_key_none_outside_repo`
  - `repo_key_lowercase_on_windows` (`#[cfg(windows)]`)
  - `retries_index_lock`: hold `index.lock` for 250 ms, then release it; the call succeeds.
  - `rejects_option_like_rev`
- [ ] **Step 2:** Run → fail. Implement. Run → pass. Commit: `feat(git): hardened git runner, repo key`.

### Task 8: Board service (`thrust::service::board`)

**Files:**
- Create: `crates/thrust/src/service/{mod,board}.rs`
- Create: `crates/thrust/src/clock.rs`: `Clock::now()`, overridable with `THRUST_TEST_NOW` (only compiled with `cfg(any(test, feature = "test-clock"))`)

**Interfaces:**
- Consumes: `Store`, `RepoId`, `check_plan`, `apply_edits`, the state machines.
- Produces:
  - `create_board(store, repo, plan: PlanFile, title: Option<String>, mode: BoardMode, target: Option<String>, session: Option<&str>) -> Result<Board, BoardError>`. The title is `--title`, else `plan.request`, else the file basename (passed in). `created_by_session` is immutable.
  - `start | pause | resume | cancel(board_id)`
  - `settle(tx, board_id)`: only on a running board, as in `service.ts:759`.
  - `edit(board_id, ops)`
  - `replan(board_id, plan, dry_run) -> PlanDiff`
  - `list(repo, all)`, `show(board_id) -> BoardView`
  - `resolve_board(repo, explicit: Option<&str>) -> Result<Board>`: the first open board (running, paused, draft; newest first), else the newest board, else `NOT_FOUND`.
- `BoardError { code: NotFound|Conflict|Invalid|Unavailable|Forbidden, message }`. It displays as `CODE: message`.

- [ ] **Step 1:** Write the tests: port the board-level cases of `service.test.ts` (create, start, settle, cancel-cascade, edit validation, replan diff, resolve order). Add `create_records_mode_and_target`.
- [ ] **Step 2:** Run → fail. Implement; each mutation is one `store.write` that appends its event. Run → pass. Commit.

### Task 9: Task service: claims, roles, messages, related guard

**Files:**
- Create: `crates/thrust/src/service/{task,roles,messages}.rs`

**Interfaces:**
- Produces:
  - `claim(board, session, task_id: Option<&str>, agent: Option<&str>) -> Result<Option<Task>>`
    - The board must be running and not managed on a server.
    - A task is eligible if ready, or running with an expired lease.
    - Cross-board scope overlap with a running task gives CONFLICT.
    - With no id, pick the first eligible task in `created_at, rowid` order.
    - The lease is 30 min.
    - Bumps `claim_token`. A takeover keeps `running` and records `previous`.
  - `renew(session)`: a lock-free read first, then a write only if the session holds something.
  - `release(task, session)`: running → queued → ready, emitting `task.released`.
  - `mark_review(task, session, wt: WorktreeInfo)`. The CLI checks that the cwd's repo key equals the board's.
  - `note`, `retry`, `cancel`, `block(reason)` and `amend(task, session, text)`. Amend: CONFLICT for done, cancelled or review; appends `[amended by <sid> <iso>] text`; the note stays ≤4000 chars; messages the claimant if someone else holds the task.
  - `add_task(board, input, related: Option<(task_id, reason)>)`: the related guard as in §2.
  - `role_of(session, board) -> Role` and `authorize(role, action: BoardAction, task_id: Option<&str>) -> Result<()>`: exactly `roles.ts`.
  - `send(board, from, to: Option<&str>, body)`, `inbox(session) -> Vec<Message>`, `mark_read(session, upto)` (uses `MAX`, never moves back).
  - `release_session(session)`, `upsert_session(...)`

- [ ] **Step 1:** Write the tests. Port the remaining `service.test.ts` (46 cases on feat/related-work) and `roles.test.ts`, then add:
  - `concurrent_claims_serialize`: two threads claim the only ready task; exactly one gets it.
  - `expired_lease_takeover_bumps_token`: uses `THRUST_TEST_NOW`.
  - `cross_board_overlap_conflict`
  - `inbox_cursor_never_moves_back`
  - `amend_caps_note_4000`
- [ ] **Step 2:** Run → fail. Implement. Run → pass. Commit.

### Task 10: Process execution and `task verify` (`thrust::proc`, `service::verify`)

**Files:**
- Create: `crates/thrust/src/proc/{mod,windows,unix}.rs`, `crates/thrust/src/service/verify.rs`

**Interfaces:**
- Produces:
  - `pub fn resolve_binary(argv0: &str, path_env: &OsStr) -> Option<PathBuf>`. On Windows it tries `PATHEXT` and resolves npm `.cmd` shims to their JS entry run by `node.exe`, or to the target exe, as `spawn.ts:53-83` does. If nothing resolves, the exit is 127 and no shell is used.
  - `pub fn run_bounded(spec: RunSpec) -> RunResult`
    - `RunSpec { argv, cwd, env: EnvPolicy, stdin: Option<Vec<u8>>, timeout: Duration, output_cap: usize }`
    - `RunResult { exit: i32, output_tail: String, timed_out: bool }`
    - Exit 124 on timeout, 127 on spawn error, 128 on signal, 1 when the exit code is null.
    - The tree is killed through a Job Object with `KILL_ON_JOB_CLOSE` (Windows) or `process_group(0)` + `killpg(SIGKILL)` (unix), with a 5 s wait.
    - Pipes are closed 2 s after the root exits, so grandchildren holding them cannot hang the call.
    - Keeps the last 64 KB.
  - `EnvPolicy::{Inherit, Allowlist(Vec<&str>), StripBilling}`.
  - `pub fn strip_billing_env(env) -> env`. It drops case-insensitively the key list copied from `apps/api/src/core/runner/spawn.ts:86-126`, keeping `HOME`, `APPDATA` and `CLAUDE_CONFIG_DIR`.
  - `verify(task_id, cwd_override, timeout)`. The task must be in review and the board's verify non-empty. Cwd: override, else `review_worktree` (CONFLICT if missing), else the toplevel. Runs outside any transaction, then re-reads the task (CONFLICT "changed during verify"). Stores the last 2000 chars as evidence. Exit 0 → done + settle; otherwise → running with a fresh lease.

- [ ] **Step 1:** Write the tests:
  - `timeout_kills_grandchildren`: a child spawns a sleeping grandchild; after the timeout, neither pid is alive.
  - `exit_code_mapping_table`
  - `output_cap_keeps_tail`
  - `strip_billing_case_insensitive`: `anthropic_api_key` and `OpenAI_Api_Key` are removed; `HOME` is kept.
  - `cmd_shim_resolves_without_shell` (`#[cfg(windows)]`)
  - `verify_cwd_missing_conflict`
  - `verify_task_changed_during_run_conflict`
- [ ] **Step 2:** Run → fail. Implement. Run → pass. Commit.

### Task 11: CLI and golden parity harness

**Files:**
- Create: `crates/thrust/src/cli/{mod,args,output}.rs`
- Create: `crates/thrust/tests/golden.rs`

**Interfaces:**
- Produces: the full command surface from the contract (plan, board, task, msg, hook), with the same flag names, exit codes (0 / 1 / 2) and text formats. `--json` prints one line.
- Additions: `board create --mode shared|worktree --target <branch>`, `board map` (Task 14) and `merge ...` (Task 18).
- `output::untrusted(items: &[String], cap: Cap) -> String`. It writes the header line, escapes `<`, collapses whitespace and slices to the cap, inside `<untrusted-board-content>`.
- The golden harness replays `tests/golden/scenarios/*.json` against the built binary, normalizes with `xtask::golden`, and compares with `expected/`. A scenario listed in `DIVERGENCES.md` compares against `expected-rust/<name>.json` instead.

- [ ] **Step 1:** Add `golden.rs`. It fails for every scenario.
- [ ] **Step 2:** Implement the CLI on clap, with custom error rendering so usage errors print `message + USAGE` to stderr and exit 2.
- [ ] **Step 3:** Get the golden suite passing. Each remaining difference is either a bug to fix or a §9 divergence to record in `DIVERGENCES.md` with an `expected-rust` file.
- [ ] **Step 4:** Commit: `feat(cli): board-lite parity (golden)`.

---

## M2: hooks and gate

### Task 12: Hooks entrypoint, context, evidence

**Files:**
- Create: `crates/thrust/src/hooks/{mod,context,adapter,evidence}.rs`
- Create: `crates/thrust/benches/hook.rs`

**Interfaces:**
- Produces:
  - `thrust hook <Event>`: reads stdin JSON and writes `''` or one line `{"hookSpecificOutput":{"hookEventName":E,"additionalContext":...}}`.
    - Errors are appended to `board-hook.log` (`ISO\tEvent\tmsg`).
    - Always exits 0 unless `THRUST_HEADLESS=1` and the event is PreToolUse (Task 13).
    - Handles every event in the current `hooks.json` table, with the behavior in the contract: session upsert, renew, inbox delivery, first-sight `session.started`, the related block, Agent binding by `[thrust-task:<id>]`, Bash evidence (commit checked before test, `git show --name-only -z` paths capped at 200), and SessionEnd release.
  - `context::session_context(view) -> String`, with caps: per item 500 → 300 → 150 → 80; ≤10 items per block; ≤5 boards; total < 9000 chars; if that still doesn't fit, only the rules.
- Bench: `hook_pretooluse_noop` and `hook_pretooluse_gate`, on a DB with 5 boards × 32 tasks.

- [ ] **Step 1:** Golden hook scenarios (Task 0 Step 2) run through `golden.rs` and fail.
- [ ] **Step 2:** Add these tests:
  - `hook_bad_stdin_silent_exit0`
  - `hook_no_db_creates_nothing`
  - `context_caps_degrade_in_order`
  - `commit_classified_before_test`: `git commit -m "fix tests"` is a commit.
- [ ] **Step 3:** Implement. Golden and unit tests pass. Run `cargo bench --bench hook`; p95 ≤ 30 ms on Windows. Record the numbers in `docs/BENCHMARKS.md`.
- [ ] **Step 4:** Commit.

### Task 13: Scope gate (PreToolUse)

**Files:**
- Create: `crates/thrust/src/gate/{mod,contain,shell,hot}.rs`
- Create: `tests/fixtures/hook-payloads/*.json`, captured from a real session in Step 1

**Interfaces:**
- Produces:
  - `pub fn decide(input: &PreToolUse, ctx: &GateCtx) -> Decision`, with `Decision::{NoOpinion, Allow, Deny(reason)}`. Headless maps `NoOpinion` to `Deny` for workers.
  - `contain::check(root: &Path, cwd: &Path, raw: &str, fold_case: bool) -> Result<RepoPath, Deny>`. It implements the §6 containment rules and protected list.
  - `shell::write_targets(cmd: &str, dialect: Bash|PowerShell) -> ShellVerdict`, with `ShellVerdict::{ReadOnly, Writes(Vec<String>), Unknown}`. The classifier tokenizes POSIX words and PowerShell, and handles the commands in §6.
    - `ReadOnly` covers a fixed allowlist: `ls cat head tail grep rg git status|log|diff|show cargo test|build npm test pnpm test pytest go test`, and so on.
    - Command substitution, `eval`, `bash -c`, `python -c`, `node -e`, `find -exec`, `xargs` and encoded PowerShell give `Unknown`.
  - `hot::is_hot(path) -> bool` and `hot::granted(scope, path, exists: bool) -> bool`.
  - Output: deny becomes `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":...}}`; allow (headless only) becomes `permissionDecision: "allow"`; no opinion prints nothing.

- [ ] **Step 1: Spike.** In a scratch repo, run the Task 12 binary with a payload-dumping env flag (`THRUST_HOOK_DUMP=dir`). Have Claude Code dispatch an `isolation: "worktree"` subagent that edits a file. Save the PreToolUse, SubagentStart and PostToolUse payloads as fixtures. Record which agent id fields exist. This fixes the "which task a call belongs to" rule (§6). Write the finding into the spec.
- [ ] **Step 2:** Write the tests:
  - `gate_denies_outside_scope`
  - `gate_allows_inside_scope_noopinion_interactive`
  - `gate_backslash_and_case_variants`: `SRC\a.ts`, `src/A.ts` and `./src/a.ts` are judged the same on a fold-case repo.
  - `gate_denies_protected` (each protected name)
  - `gate_symlink_escape_denied`, and on Windows `gate_junction_escape_denied`
  - `gate_hot_file_literal_only`
  - `gate_hot_file_create_inside_scope`
  - `shell_table`: ≥60 command → verdict rows, including `echo x > ../y` (Writes `../y` → denied by containment) and `bash -c "rm -rf src"` (Unknown)
  - `headless_unknown_denies`
  - `headless_internal_error_denies`: point the DB at a directory.
  - `interactive_internal_error_silent`
  - `non_worker_no_opinion`
  - `ambiguous_task_denied_for_worker`
- [ ] **Step 3:** Run → fail. Implement. Run → pass. Re-run the bench; it stays within budget.
- [ ] **Step 4:** Commit.

---

## M3: zero-token UI and plugins

### Task 14: Board map (`thrust-core::map`, `thrust board map`)

**Files:**
- Create: `crates/thrust-core/src/map.rs`, plus snapshot tests in `crates/thrust-core/tests/snapshots/`

**Interfaces:**
- Produces:
  - `pub fn layout(tasks: &[MapTask], merge: &[MapMerge]) -> MapModel`, with `MapModel { layers: Vec<Vec<usize>>, edges: Vec<(usize,usize)>, critical: Vec<usize>, counts: Counts }`.
    - layer = longest dependency depth.
    - critical = the longest chain of not-done tasks; ties are broken by input order.
  - `pub fn render_text(m: &MapModel, tasks: &[MapTask], width: u16, ascii: bool) -> String`: glyphs per §7. Falls back to a list when there are more than 8 layers or the width is under 40.
  - `pub fn render_json(...) -> serde_json::Value`, with the shape in §7 and a `"v": 1` field. The mod checks `v`.

- [ ] **Step 1:** Write `insta` snapshots: `map_linear_5`, `map_diamond`, `map_wide_12_parallel`, `map_deep_10_falls_back_to_list`, `map_ascii`, `map_width_40_truncates_keys`, `map_with_merge_states`, `map_empty_board`. Add the test `critical_path_ignores_done`.
- [ ] **Step 2:** Run → fail. Implement. Review the snapshots by eye, then accept them. Commit.

### Task 15: Core plugin `thrust-board`

**Files:**
- Create: `plugins/thrust-board/.claude-plugin/plugin.json`, with the same metadata fields as thrust's `thrust-board`, version from release-please. Its `userConfig` has `binaryPath` (string, optional, not sensitive).
- Create: `plugins/thrust-board/hooks/{hooks.json,run.sh,required-version}`
- Create: `plugins/thrust-board/skills/{board,board-worker}/SKILL.md`, `plugins/thrust-board/commands/{board,claim,inbox}.md`, `plugins/thrust-board/README.md`
- Create: `.claude-plugin/marketplace.json`, listing `thrust-board` and `thrust-board-ui`
- Create: `xtask/src/sync_skills.rs`, which copies the `plan-format` block and fails on drift in CI

**Interfaces:**
- `hooks.json`:
  - The current event/matcher table, plus `PreToolUse` for `Edit|Write|MultiEdit|NotebookEdit|Bash|PowerShell`.
  - Each entry is `sh "${CLAUDE_PLUGIN_ROOT}/hooks/run.sh" <Event>` with timeout 10.
  - The Bash/SendMessage/Task PostToolUse entries are async, as today.
- `run.sh`:
  - Binary lookup order: `$THRUST_BIN`, the binaryPath userConfig env, then `command -v thrust`.
  - Missing binary: on `SessionStart`, print an `additionalContext` install hint naming `install.sh` / `install.ps1` / `cargo install thrust-board`; exit 0 on every event.
  - Version outside `required-version` (`>=0.1.0 <0.2.0`, say): the same, with an upgrade hint; check once per session, cached in `~/.thrust/version-check`.
  - Otherwise `exec "$bin" hook "$1"`.

- [ ] **Step 1: Spike.** On Windows, check that Claude Code runs `sh` from hooks.json (it uses Git Bash). Check what env var a `userConfig` value is exposed as to hooks, and write the answer into README.md. If `sh` isn't available, add `run.cmd`, with the hooks.json command picking by OS through the documented `${CLAUDE_PLUGIN_ROOT}` mechanism.
- [ ] **Step 2:** Write the tests in `crates/thrust/tests/plugin_shim.rs`, which run `run.sh` with a fake PATH:
  - `shim_missing_binary_is_silent`: every event outputs nothing and exits 0, except SessionStart (one hint).
  - `shim_version_mismatch_hint_once`
  - `shim_execs_binary`
  - `skills_in_sync`: the xtask check.
- [ ] **Step 3:** Port the skill and command text from thrust's `plugins/thrust-board`, with the CLI prefix replaced by `thrust`. `/board` keeps its modes. `claude plugin validate plugins/thrust-board` passes.
- [ ] **Step 4: Manual check.** `claude plugin marketplace add <repo>`, install it, start a session, and run `/board new` on a 3-task plan, `/claim` and `task done`. Record the result in the PR.
- [ ] **Step 5:** Commit.

### Task 16: UI mod `thrust-board-ui`

**Files:**
- Create: `plugins/thrust-board-ui/.claude-plugin/plugin.json`, with `types` set and `userConfig.binaryPath`
- Create: `plugins/thrust-board-ui/hooks/{hooks.json,register.tsx}`, `plugins/thrust-board-ui/types/index.d.ts`
- Create: `plugins/thrust-board-ui/hooks/register.test.tsx`

**Interfaces:**
- Consumes: `thrust board map --json` (Task 14, `v: 1`).
- Produces:
  - A `command.run` hook for `board`:
    - with no args: `{ text: <render of map>, isTextDisplayOnly: true }`;
    - with args: `next(e)`.
  - Command `thrust-board` (alias), registered in `session.start`.
  - A `ui.render` hook for `{ component: 'Pane', requestId: 'thrust-board' }` that draws layers as rows of `Text` chips, colored by status.
  - A `ui.render` hook for `AbovePrompt` returning the counts band, or `next(e)` when there is no open board.
  - `$.clock.every(2000)`, which refreshes `$.state.thrust.map` only while the pane is placed. The refresh also runs after tool calls `Edit|Write|Bash|Agent`.
  - State contract: `PluginState['thrust-board-ui'] = { map?: MapJson, error?: string, at?: number }`.

- [ ] **Step 1: Spike.** Confirm that a mod's `command.run` hook sees and can answer another plugin's `/board`, and test the mod `isTextDisplayOnly` result. Also check whether the core plugin's `UserPromptSubmit` receives `/board` raw or expanded, and whether a `decision:"block"` reason is shown without being sent. Write both results into §7 of the spec. If interception fails, the display command is `/thrust` and `/board` stays the prompt.
- [ ] **Step 2:** Write the tests in `register.test.tsx` (`claude plugin test`):
  - `board_no_args_display_only`: the result has `isTextDisplayOnly: true` and the text contains `○`.
  - `board_with_args_passes_through`
  - `ui_missing_binary_band_hint`: `$.process.run` rejects, so the band shows the install hint and nothing throws.
  - `band_hidden_without_board`
  - `pane_refresh_only_when_placed`
  - `json_version_mismatch_shows_upgrade`
- [ ] **Step 3:** Implement. `claude plugin validate plugins/thrust-board-ui` and `tsc -p plugins/thrust-board-ui` are clean. The tests pass.
- [ ] **Step 4:** Add the fallback in the core binary. `thrust hook UserPromptSubmit` recognizes the exact trigger the spike confirmed and emits a block whose reason is the text map. Test: `prompt_trigger_blocks_with_map`.
- [ ] **Step 5: Manual check** in a real session. `/board` shows the map. Read the session's token counter (or `/cost`) before and after: the numbers must not change. Record this in the PR.
- [ ] **Step 6:** Commit. Tag **v0.1.0** once the owner approves the release.

---

## M4: worktree mode and merge queue

### Task 17: Worktree mode and enqueue

**Files:**
- Modify: `crates/thrust/src/service/{board,task}.rs`
- Create: `crates/thrust/src/service/merge/{mod,queue}.rs`
- Create: `crates/thrust-git/src/worktree.rs`

**Interfaces:**
- Produces:
  - `thrust-git::worktree::{add(repo, path, branch, base) , remove(path, keep_branch), list() -> Vec<WorktreeEntry{path, branch, head, dirty?}>, checked_out_at(branch) -> Option<PathBuf>, is_ancestor(a, b) -> bool}`.
    - All admin calls go through `run_admin`.
    - `remove` falls back to removing the directory with 5 retries, then `prune`.
  - `thrust task start <id>` (worktree mode): claims the task and creates `.thrust/worktrees/<key>` on branch `thrust/<boardShort>/<key>` from the current `target_ref`. It prints the path, which the board-worker skill tells the session to `cd` into. Claude Code `isolation: "worktree"` checkouts are also accepted: `task done` records whatever worktree it runs in.
  - `mark_review` in worktree mode inserts a `merge_items` row (`queued`, `claim_token`, `branch`, `head_sha`) in the same transaction.
  - `queue::next(store) -> Option<MergeItem>`, `queue::set_state(id, state, reason)`.
- `.thrust/worktrees/` is added to `info/exclude` on first use.

- [ ] **Step 1:** Write the tests:
  - `done_in_worktree_mode_enqueues`
  - `done_in_shared_mode_does_not`
  - `start_creates_worktree_on_target`
  - `remove_retries_locked_dir` (`#[cfg(windows)]`: hold a file handle open)
  - `checked_out_at_finds_main_worktree`
- [ ] **Step 2:** Run → fail. Implement. Run → pass. Commit.

### Task 18: `thrust merge run`

**Files:**
- Create: `crates/thrust/src/service/merge/{runner,recover,conflict,gate,advance}.rs`
- Modify: `crates/thrust/src/hooks/mod.rs` (trigger on TaskCompleted/Stop)

**Interfaces:**
- Produces:
  - `thrust merge run [--board] [--once]`, `thrust merge status [--json]`, `thrust merge approve <taskId>`, `thrust merge reject <taskId> <reason>`.
  - `runner::drain(store, lock: MergeLock, once: bool) -> DrainReport`
  - `recover::recover_running(item) -> Recovered`
  - `conflict::stage(worktree, target_sha, old_head) -> Result<Vec<String>>`, returning the conflicted paths and restoring the old head on any failure.
  - `gate::run(item) -> GateOutcome`, with `GateOutcome::{Green{sha, flaky:bool}, OwnedRed{tail}, BaseRed, Env{exit}}`
  - `advance::advance(target, t0, gate_sha) -> Result<Advanced, AdvanceError>`, with `AdvanceError::{Moved, TargetDirty(PathBuf), TargetMovedInWorktree}`
  - Implements §5 steps 1-8 exactly. The limits are exact: rebase CAS retries 2, fix generations 2, base-red cache keyed by `T0`.
  - Fix tasks have key `<key>-fix-<n>`, the same scope and acceptance, a note with paths or failure tail (≤2000 chars), and `fix_of` set. The original task goes to failed with reason `merge_conflict → <fix key>` or `gate_red → <fix key>`.
  - Hook trigger: spawn `thrust merge run --once` detached (Windows `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP`, unix `setsid`), with stdio null, only when queued items exist.

- [ ] **Step 1:** Write the tests in `crates/thrust/tests/merge.rs`, each in a temp repo with real git:
  - `green_lands_pinned_sha`: the target equals `gate_sha`, and is not a later commit added to the branch after the gate.
  - `branch_moved_after_gate_regates_then_stale`
  - `target_moved_cas_retries_twice_then_stale`
  - `conflict_creates_fix_task_with_markers`: the fix worktree's file contains `<<<<<<<` and the fix task has the same scope.
  - `conflict_staging_failure_restores_head`: inject a failure with `THRUST_TEST_FAIL=stage_commit`.
  - `two_fix_generations_then_held`
  - `flaky_rerun_green_lands_with_signal`
  - `owned_red_creates_fix`
  - `base_red_holds_and_pauses_merges`
  - `env_failure_held_no_fix`: the verify argv is `does-not-exist`, so exit 127.
  - `manual_approval_parks_then_regates`
  - `claim_token_mismatch_is_stale`
  - `target_worktree_dirty_requeues_and_stops`
  - `target_checked_out_clean_ff_in_place`
  - `leftover_edits_committed`
  - `cachedir_excluded_before_add`
  - `second_runner_exits_when_locked`
  - `recovers_mid_rebase_after_kill`: start a rebase in the worktree, leave the item `running` with a dead pid; the next drain aborts the rebase and requeues.
  - `landed_but_unmarked_recovers_as_done`: `gate_sha` is already an ancestor.
  - `merge_git_runs_without_hooks`
- [ ] **Step 2:** Run → fail. Implement module by module in the order recover, gate, conflict, advance, runner, re-running the suite after each.
- [ ] **Step 3:** Commit: `feat(merge): test-gated merge queue`.

### Task 19: `thrust db check` and `thrust doctor`

**Files:**
- Create: `crates/thrust/src/cli/{dbcheck,doctor}.rs`

**Interfaces:**
- `db check [--json]`, exit 1 on errors. It checks:
  - `PRAGMA quick_check`;
  - the schema version;
  - per-board seq gaps (`LAG`);
  - orphans: tasks without a board, evidence without a task, merge items without a task;
  - drift: each task's status equals the `to` of its last `task.status` event;
  - merge items `running` with no live `runner_pid`.
- `doctor [--json]`, which reports:
  - the binary version;
  - git ≥2.31;
  - the `claude` CLI found plus its version (never its login);
  - billing env vars present, by name only;
  - DB path, version and lock holders;
  - both the Node `thrust-board` and this plugin enabled (read from `~/.claude/settings.json` `enabledPlugins`);
  - mod support (whether `claude --version` is at or above the version that introduced mods, recorded in Task 16);
  - Windows long paths.

- [ ] **Step 1:** Write the tests:
  - `dbcheck_clean_exit0`
  - `dbcheck_seq_gap_exit1`
  - `dbcheck_status_drift_exit1`
  - `dbcheck_running_item_dead_pid`
  - `doctor_detects_both_plugins`
  - `doctor_never_prints_secret_values`: set `ANTHROPIC_API_KEY=sk-secret`; the output contains the name and not the value.
- [ ] **Step 2:** Run → fail. Implement. Run → pass. Commit. Tag **v0.2.0** once the owner approves.

---

## M5: reach

### Task 20: `thrust mcp` (stdio)

**Files:**
- Create: `crates/thrust/src/mcp/{mod,tools}.rs`: hand-rolled JSON-RPC 2.0 over stdio (initialize, tools/list, tools/call), with no SDK dependency.

**Interfaces:**
- Tools: `board_show`, `board_map`, `task_claim`, `task_note`, `task_done`, `task_related`, `msg_send`, `msg_inbox`.
- Each maps to the service function with the same role checks, using the session id from the `THRUST_SESSION` env set by the client config.
- Output is the `--json` shape. Untrusted fields keep the wrapper, because MCP output reaches a model.

- [ ] **Step 1:** Write the tests:
  - `mcp_initialize_and_list`
  - `mcp_claim_round_trip`
  - `mcp_role_forbidden_maps_to_error`
  - `mcp_untrusted_wrapped`
  - `mcp_bad_json_rpc_error_not_crash`
- [ ] **Step 2:** Run → fail. Implement. Run → pass. Commit.

### Task 21: Releases, installers, registries

**Files:**
- Create: `dist-workspace.toml` (cargo-dist targets `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `x86_64-apple-darwin`, `aarch64-apple-darwin`, `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`)
- Create: `.github/workflows/release.yml`, triggered by the release-please tag
- Create: `install.sh`, `install.ps1`. Both pin `TAG`, check SHA-256 against `SHA256SUMS` from the release, and install to `~/.local/bin` or `%LOCALAPPDATA%\thrust\bin`, printing the PATH line if needed.
- Create: `server.json` (MCP Registry: `io.github.juancavallin/thrust-board`, stdio `thrust mcp`, per-platform sha256)
- Create: `.github/workflows/release-smoke.yml`: on each OS, install from the release with the installer, then `thrust --version`, `thrust doctor --json`, and a 3-task board scenario.

- [ ] **Step 1:** Check `release-smoke` on a pre-release tag (`v0.2.1-rc.1`). Every OS should be green and every binary under 6 MB, checked in the workflow.
- [ ] **Step 2:** **Owner confirms** before publishing to crates.io, making the repo public or submitting to the MCP Registry and the plugin directory. Each of those is outward-facing.
- [ ] **Step 3:** Commit.

---

## M6: headless runner

### Task 22: `thrust run`

**Files:**
- Create: `crates/thrust/src/runner/{mod,spawn,claude,limits,recover}.rs`
- Modify: `crates/thrust-store/src/schema.rs`, appending migration v5 (`runs`, `run_sessions`, spec §3); test `v4_db_migrates_to_v5`

**Interfaces:**
- Produces:
  - `thrust run --board <id> [--workers N=2] [--turn-cap N] [--timeout 30m]`. It holds `runner-<boardId>.lock` and loops: settle; claim up to N ready tasks; spawn one worker each; reap finished workers; repeat.
  - The board must be in worktree mode, so merges go through Task 18.
  - `spawn::claude_session(task, worktree) -> Session`. It runs `claude -p --output-format stream-json --verbose --settings <tmp settings.json>`. The settings set hooks to `thrust hook *` with `THRUST_HEADLESS=1` and `THRUST_SESSION=<id>`.
    - The prompt goes on stdin.
    - Env is `strip_billing_env`.
    - The process is in its own Job Object or process group.
    - Timeout from `--timeout`.
  - `claude::parse_line(line) -> Option<StreamEvent>`.
    - On `system/init`, an `apiKeySource` other than `none` kills the session within 1 s, with reason `API_KEY_BILLING`.
    - `result` with subtype `error_max_turns` maps to `MAX_TURNS`.
    - Non-JSON lines go into a 60-line ring buffer.
    - Lines are capped at 2000 chars.
  - `limits::detect(text) -> Option<PlanLimit{reset_at: Option<Timestamp>, scope: Provider|Model}>` and `limits::parse_reset(s, now, tz) -> Option<Timestamp>`. The ported patterns and rules are in `apps/api/src/core/runner/planLimit.ts:28-266`:
    - epoch after a pipe;
    - relative times (`in 2h 15m`);
    - a clock with month/day/year and an IANA zone, with DST handled by jiff;
    - a time-only reset that passed within the last 30 min means now + 2 min;
    - a 429 with no reset means now + 5 min;
    - expired login pauses rather than fails.
  - On a plan limit: stash-reset the task worktree, requeue the task without counting an attempt, and pause the board until reset (capped at 8 days). More than 5 plan-limit requeues of one task blocks it as `plan_limit_misread`.
  - `recover::on_start(store, board)`. For run_sessions whose pid is dead, it stash-resets the worktree (`git stash push -u -m thrust-interrupted-<task>`), requeues the task, and increments `interruptions`. More than 3 interruptions blocks the task.

- [ ] **Step 1:** Add a fake `claude` binary in `crates/thrust/tests/fake-claude/`, driven by a script file. It can emit init with a chosen `apiKeySource`, tool calls (which go through the real hooks), a limit message, a hang, or a normal result.
- [ ] **Step 2:** Write the tests:
  - `api_key_source_kills_session`
  - `billing_env_never_reaches_child`: the fake dumps its env.
  - `headless_gate_denies_outside_scope_e2e`
  - `plan_limit_pauses_board_until_reset`
  - `reset_parse_table`: ported from `planLimit.test.ts`.
  - `just_passed_reset_retries_in_2m`
  - `misread_guard_blocks_after_5`
  - `timeout_kills_tree`
  - `restart_requeues_interrupted_without_attempt`
  - `interrupted_4_times_blocks`
  - `second_runner_same_board_refused`
  - `workers_cap_respected`
- [ ] **Step 3:** Run → fail. Implement. Run → pass. Commit.

### Task 23: Live smoke, migration guide, v0.3.0

**Files:**
- Create: `docs/migrating-from-node-plugin.md`, `docs/live-smoke.md`

- [ ] **Step 1:** Write the migration guide:
  1. Install the binary.
  2. Remove the `thrust-board` plugin from the `thrust-local` marketplace.
  3. Add this marketplace.
  4. The first `thrust` command migrates the DB to v4; there is no way back to the Node plugin.
  5. Run `thrust doctor`.
- [ ] **Step 2: Live smoke, owner-approved because it spends plan usage.** Use a scratch repo with a 3-task worktree-mode board, including one deliberate cross-task break: task B's tests assume task A's old interface. Run `thrust run --workers 2 --turn-cap 30`.
  - Expected: A lands; B's gate goes red → a fix task → it lands; `db check` is clean; no API billing (`apiKeySource` is `none` in the logs).
  - Record the results in `docs/live-smoke.md`.
- [ ] **Step 3:** Tag **v0.3.0** once the owner approves.
