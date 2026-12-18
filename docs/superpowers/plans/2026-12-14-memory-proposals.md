# Code Memory and Task Proposals Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Workers can propose tasks that the planner accepts on the user's word, and can record repo memory that is promoted on evidence, goes stale when its files change, and is injected into later tasks.

**Architecture:** Two new service modules on the existing `Service` (`proposals.rs`, `memory.rs`) over a v6 migration; thin CLI handlers and MCP tools on the existing command table; git reads (`ls-tree`) in `thrust-git`; promotion hooked into merge-queue land and shared-mode verify; injection into claim/start output, the runner prompt and the hook context. No new crates, nothing spawned.

**Tech Stack:** Rust workspace (`thrust-core`, `thrust-store`, `thrust-git`, `thrust`), rusqlite (bundled, FTS5), serde_json, insta; TS mod `plugins/thrust-board-ui`.

**Spec:** `docs/superpowers/specs/2026-12-14-memory-proposals-design.md`

## Global Constraints

- No new crates. FTS5 is compiled in (`rusqlite` `bundled`).
- One new migration, v6, appended to `MIGRATIONS` in `crates/thrust-store/src/schema.rs`. Hooks keep an `OpenMode` that never creates the DB.
- CLI argv grammar is board-lite's: a repeated flag's last value wins, so list flags are comma lists (`--scope a,b`, `--paths a,b`, `--after k1,k2`), like `task add` and `task related`. (This replaces the spec's `--scope <glob>...` / `--path <p>...` notation.)
- Every new command: `--json` form, an MCP tool in `crates/thrust/src/mcp/tools.rs` (names follow the table's style: `task_propose`, `memory_propose`, ...; this replaces the spec's `thrust_memory_propose`), role-gate entries, a line in `USAGE`.
- Untrusted text (titles, acceptance, reasons, memory title/body, session ids) appears in human output and injected context only inside `<untrusted-board-content>` with `<` escaped (`crate::cli::output::untrusted`).
- Caps: proposals 5 open per session, 40 open per board. Memory 5 per (session, bound task) with a 20-per-session ceiling, 40 per board; title ≤ 120 chars; body ≤ 1024 bytes; injection ≤ 6 items and ≤ 1600 chars of item text (400 tokens × 4 chars).
- Git calls go through `thrust_git::Git` (fixed flags, hooks off). Nothing here runs in `PreToolUse`.
- Every commit passes `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --workspace`.
- New behavior has no TS counterpart: list it under a new `## Additions (memory and proposals)` heading in `tests/golden/DIVERGENCES.md`; existing golden scenarios must still pass unchanged.

## Review Focus

1. **Accept after the board moved on** — a proposal whose target task started, or whose board finished, is accepted: expect CONFLICT and the proposal stays `proposed`. Test in Task 2.
2. **Cited path that is a directory, absolute, `..`, or a glob** — `memory propose` must refuse it (INVALID), not store it and later mark it stale forever. Test in Task 5.
3. **Repo memory with zero cited paths matching the task's scope but FTS hits only on common words** — FTS query from a title like "fix the bug" must not inject unrelated items; tokens come from `related_tokens` (stopwords removed) and an empty token set means no FTS leg. Test in Task 7.
4. **Git unavailable or `ls-tree` fails at retrieval/promotion** — injection is skipped (no block, no stale marking) and promotion leaves items quarantined; the land/verify itself still succeeds. Test in Task 6 and Task 7.
5. **Concurrent proposes racing the cap** — two sessions proposing at the 40th slot: the count check and insert are one `tx` (BEGIN IMMEDIATE), so exactly one wins. Test in Task 2.

---

### Task 1: v6 migration and event types

**Files:**
- Modify: `crates/thrust-store/src/schema.rs`
- Modify: `crates/thrust-store/src/events.rs`
- Test: `crates/thrust-store/tests/store.rs`

**Interfaces:**
- Produces tables (exact columns, all `TEXT` unless noted, timestamps ISO strings):
  - `task_proposals(id PK, board_id NOT NULL REFERENCES boards(id) ON DELETE CASCADE, op NOT NULL CHECK(op IN ('add','update')), task_id, title, acceptance, write_scope_json, depends_on_json NOT NULL DEFAULT '[]', reason NOT NULL, proposed_by NOT NULL, proposed_from_task, status NOT NULL DEFAULT 'proposed' CHECK(status IN ('proposed','accepted','dismissed','duplicate')), duplicate_of, possible_duplicate_of, decided_by, decided_reason, decided_at, created_at NOT NULL)`; index `task_proposals_board(board_id, status)`, `task_proposals_session(proposed_by, status)`.
  - `memory_items(id PK, repo_root NOT NULL, origin_board_id NOT NULL, origin_task_id NOT NULL, kind NOT NULL CHECK(kind IN ('fact','convention','interface','gotcha')), title NOT NULL, body NOT NULL, status NOT NULL DEFAULT 'quarantined' CHECK(status IN ('quarantined','active','stale','rejected')), status_reason, proposed_by NOT NULL, reinforced INTEGER NOT NULL DEFAULT 0, promoted_at, stale_at, created_at NOT NULL, updated_at NOT NULL)`; index `memory_items_repo(repo_root, status)`, `memory_items_task(origin_task_id)`.
  - `memory_citations(item_id NOT NULL REFERENCES memory_items(id) ON DELETE CASCADE, path NOT NULL, blob_sha, PRIMARY KEY(item_id, path))`.
  - `memory_fts` — `CREATE VIRTUAL TABLE memory_fts USING fts5(title, body, content='memory_items', content_rowid='rowid')` with `AFTER INSERT/UPDATE/DELETE` triggers on `memory_items` keeping it in sync (standard external-content pattern).
  - `memory_exposures(item_id NOT NULL REFERENCES memory_items(id) ON DELETE CASCADE, task_id NOT NULL, at NOT NULL, landed INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(item_id, task_id))`.
- Produces `EventType` variants: `ProposalCreated => "proposal.created"`, `ProposalAccepted => "proposal.accepted"`, `ProposalDismissed => "proposal.dismissed"`, `ProposalsShown => "proposals.shown"`. Reuse existing `MemoryProposed`/`MemoryStatus` for memory.

- [ ] **Step 1: Write failing tests** in `store.rs`: change `assert_eq!(SCHEMA_VERSION, 5)` to `6`; add `v6_tables_exist_and_fts_syncs` (insert a `memory_items` row, `SELECT rowid FROM memory_fts WHERE memory_fts MATCH 'tokenizer'` returns it; update body, old term no longer matches; delete row, FTS empty) and `v5_db_migrates_to_v6` (create a v5 DB via the existing upgrade-path helper used for v4→v5, open with the current binary, `schema_version() == 6`, existing rows intact). Add `"proposal.created"` etc. to whatever event-name round-trip test exists.
- [ ] **Step 2: Run** `cargo test -p thrust-store` — expect FAIL (version 5, missing tables).
- [ ] **Step 3: Append the v6 migration string** to `MIGRATIONS` with a `// v6: memory and proposals` comment; add the four event variants.
- [ ] **Step 4: Run** `cargo test -p thrust-store` and `cargo test -p thrust --test dbcheck` — expect PASS (fix `db check` if it asserts a table list).
- [ ] **Step 5: Commit** `feat(store): v6 schema for task proposals and repo memory`.

### Task 2: Proposals service

**Files:**
- Create: `crates/thrust/src/service/proposals.rs`
- Modify: `crates/thrust/src/service/mod.rs` (mod + re-exports), `crates/thrust/src/service/task.rs` (move `unique_key` here as `pub fn unique_key(title: &str, taken: &[String]) -> String`), `crates/thrust/src/cli/mod.rs` (import it; move its unit test along)
- Test: `crates/thrust/tests/service_proposals.rs`

**Interfaces:**
- Consumes: `Service::add_task(board_id, &NewTask, session, related: Option<(&str,&str)>)`, `Service::edit(board_id, &[EditOp])`, `Service::insert_message`, `Service::related_in`, `thrust_core::related::{RelatedQuery, Strength}`, `thrust_core::scope::Scope::parse`.
- Produces:
```rust
pub const MAX_OPEN_PER_SESSION: usize = 5;
pub const MAX_OPEN_PER_BOARD: usize = 40;
#[serde(rename_all = "lowercase")] pub enum ProposalOp { Add, Update }
#[serde(rename_all = "lowercase")] pub enum ProposalStatus { Proposed, Accepted, Dismissed, Duplicate }
#[serde(rename_all = "camelCase")] pub struct Proposal {
    pub id: String, pub board_id: String, pub op: ProposalOp, pub task_id: Option<String>,
    pub title: Option<String>, pub acceptance: Option<String>, pub write_scope: Option<Vec<String>>,
    pub depends_on_keys: Vec<String>, pub reason: String, pub proposed_by: String,
    pub proposed_from_task: Option<String>, pub status: ProposalStatus,
    pub duplicate_of: Option<String>, pub possible_duplicate_of: Option<String>,
    pub decided_by: Option<String>, pub decided_reason: Option<String>,
    pub decided_at: Option<String>, pub created_at: String,
}
pub struct NewProposal { pub op: ProposalOp, pub task_id: Option<String>, pub title: Option<String>,
    pub acceptance: Option<String>, pub write_scope: Option<Vec<String>>,
    pub depends_on_keys: Vec<String>, pub reason: String }
impl Service<'_> {
    pub fn propose(&self, board_id: &str, session: &str, from_task: Option<&str>, p: &NewProposal) -> Result<Proposal>;
    pub fn proposals(&self, board_id: &str, status: Option<ProposalStatus>) -> Result<Vec<Proposal>>; // created_at ASC
    pub fn accept_proposal(&self, id: &str, by: Option<&str>, related: Option<(&str, &str)>) -> Result<(Proposal, BoardView)>;
    pub fn dismiss_proposal(&self, id: &str, by: Option<&str>, reason: Option<&str>) -> Result<Proposal>;
}
```
- Ids: `p_` + uuid v4 simple, like other ids in the service.

- [ ] **Step 1: Write failing tests** (use `common::{setup, create, started helpers}`):
  - `propose_add_stores_proposed_and_emits_event` — status `Proposed`, event `proposal.created`.
  - `propose_validates_like_task_add` — empty title or acceptance → `Code::Invalid`; bad glob in scope → `Invalid`; unknown `--after` key → `Invalid`; op `Update` with unknown task → `NotFound`; op `Update` with no field → `Invalid`; empty reason → `Invalid`.
  - `propose_strong_match_is_duplicate` — a proposal with the same title/acceptance/scope as an open task → status `Duplicate`, `duplicate_of == task.id`; and the same against an open proposal → `duplicate_of == proposal.id`.
  - `propose_weak_match_sets_possible_duplicate` — overlap at weak strength → `Proposed` with `possible_duplicate_of` set.
  - `propose_caps` — 6th open proposal from one session → `Code::Conflict` mentioning `5`; 41st on a board (8 sessions) → `Conflict` mentioning `40`; duplicates and decided proposals do not count.
  - `propose_cap_is_atomic` — 2 threads with a `Barrier` at 39 open on the board: exactly one `Ok`.
  - `accept_add_creates_task_and_notifies` — task exists with proposal's title/scope/deps, key from `unique_key`; proposal `Accepted`, `decided_by` set; the proposer has an inbox message naming the proposal id; event `proposal.accepted`.
  - `accept_update_applies_edit` — title/acceptance/scope changed on a pending task.
  - `accept_refused_keeps_proposed` — update proposal whose task is now `Running` → `Conflict`, proposal still `Proposed`; add proposal hitting the related strong guard → `Conflict`; with `related: Some((task_id, "why"))` it succeeds.
  - `accept_on_finished_board_is_conflict` — board cancelled → `Conflict`, proposal unchanged.
  - `accept_and_dismiss_are_idempotent` — accepting an accepted proposal returns it with no new event; dismissing an accepted one → `Conflict`; dismissing twice → same, one event.
- [ ] **Step 2: Run** `cargo test -p thrust --test service_proposals` — expect FAIL (module missing).
- [ ] **Step 3: Implement `proposals.rs`.** Propose: validate (same checks `task add`/`edit` apply; reuse the existing validators rather than copying), then in one `self.tx`: count caps (`status='proposed'`), duplicate check with `related_in` over open tasks plus a `RelatedTask` built from each open proposal (`id` = proposal id, status `Pending`), insert, event. Accept: read the proposal and board; outside a tx call `add_task`/`edit` (they open their own tx); on success, in a tx mark accepted (if still `proposed`, else return current) + message to `proposed_by` (`"proposal <id> accepted"` / `"dismissed: <reason>"`) + event. Board status not `draft|running|paused` → `Conflict` before applying.
- [ ] **Step 4: Run** `cargo test -p thrust --test service_proposals` and `cargo test -p thrust unique_key` — PASS.
- [ ] **Step 5: Commit** `feat(service): task proposals`.

### Task 3: Proposals CLI, role gate and MCP

**Files:**
- Modify: `crates/thrust/src/service/roles.rs`, `crates/thrust/src/cli/mod.rs`, `crates/thrust/src/mcp/tools.rs`, `tests/golden/DIVERGENCES.md`
- Test: `crates/thrust/tests/cli_proposals.rs` (insta snapshots), `crates/thrust/tests/service_task.rs` (role cases), `crates/thrust/tests/mcp.rs`

**Interfaces:**
- Consumes Task 2's `Service` methods.
- Produces `BoardAction` variants `TaskPropose => "task.propose"`, `TaskProposals => "task.proposals"`, `TaskAccept => "task.accept"`, `TaskDismiss => "task.dismiss"`. `TaskPropose` and `TaskProposals` join `WORKER_FREE`; accept/dismiss stay planner-only (the default FORBIDDEN path).
- CLI grammar (add to `USAGE` after `task related`):
  - `task propose --title <t> --acceptance <a> --scope <a,b> [--after <k1,k2>] --reason <why>`
  - `task propose --update <taskId> [--title <t>] [--acceptance <a>] [--scope <a,b>] --reason <why>`
  - `task proposals [--status proposed|accepted|dismissed|duplicate|all]` (default `proposed`)
  - `task accept <proposalId> [--related <taskId> --reason <why>]` | `task dismiss <proposalId> [<reason>]`
- Worker board rule (CLI, when `--session` is given and the role is Worker): the resolved board must be the board of one of `role.own_tasks`, else `FORBIDDEN "workers may only propose on the board of their own task"`; `from_task` = that own task. A planner passes `from_task = None`.
- MCP tools: `task_propose` (params title, acceptance, scope: List, after: List, update, reason: required, board), `task_proposals` (status, board), `task_accept` (id: Pos required, related, reason, board), `task_dismiss` (id: Pos required, reason: Pos, board).
- Human output: one line per proposal `"<id>  <status>  <op>  " + untrusted(title or "update <taskId>")`, plus `"  possible duplicate of <id>"` / `"  duplicate of <id>"`.

- [ ] **Step 1: Write failing tests**: role cases in `service_task.rs` — worker `authorize(TaskPropose)` and `TaskProposals` OK, `TaskAccept`/`TaskDismiss` FORBIDDEN with "ask the planner"; CLI tests in `cli_proposals.rs` driving the binary (pattern of `cli_map.rs`): propose → proposals → accept round trip (text and `--json` snapshots), worker proposing on another board → exit code for FORBIDDEN, missing `--reason` → exit 2 usage, title containing `<script>` appears as `&lt;script>` inside `<untrusted-board-content>`; MCP `tools/list` includes the 4 tools and `task_propose` without `reason` is an invalid-params error.
- [ ] **Step 2: Run** `cargo test -p thrust --test cli_proposals --test service_task --test mcp` — FAIL.
- [ ] **Step 3: Implement** actions, handlers (`task_propose`, `task_proposals`, `task_accept`, `task_dismiss` beside `task_update`), USAGE lines, MCP table rows; add the four commands under the new DIVERGENCES heading.
- [ ] **Step 4: Run** the tests above plus `cargo test -p thrust --test golden` — PASS (golden unchanged).
- [ ] **Step 5: Commit** `feat(cli): task propose, proposals, accept, dismiss`.

### Task 4: Surfacing proposals (hooks, map, UI band, skills)

**Files:**
- Modify: `crates/thrust/src/hooks/mod.rs` (`prompt`), `crates/thrust/src/hooks/context.rs`, `crates/thrust/src/cli/mod.rs` (`board map --json`, `summary`), `crates/thrust/src/cli/output.rs`, `plugins/thrust-board-ui/hooks/register.tsx`, `plugins/thrust-board-ui/hooks/register.test.tsx`, `plugins/thrust-board/skills/board/SKILL.md`, `plugins/thrust-board/skills/board-worker/SKILL.md`
- Test: `crates/thrust/tests/hooks.rs`, `crates/thrust/tests/cli_map.rs`

**Interfaces:**
- Consumes `Service::proposals(board, Some(Proposed))`, `EventType::ProposalsShown`.
- Produces `pub fn proposals_block(open: &[Proposal], cli: &str) -> String` in `context.rs`: `"Open proposals from workers: N. Review with `<cli> task proposals` and accept or dismiss only on the user's word."` then up to 3 lines `"- <id>: " + untrusted(title)`; empty string when `open` is empty.
- `board map --json` gains `"proposals": {"open": N}` (map JSON stays version 1; field is additive). `board show` summary gains `"  proposals: N open"` when N > 0.

- [ ] **Step 1: Write failing tests** in `hooks.rs`: planner SessionStart context contains `Open proposals from workers: 2`; a second UserPromptSubmit with no new proposal does not repeat it; after a new proposal it appears again (shown-ness = the largest `rowid` recorded in the last `proposals.shown` event for this session); a worker's context never contains it. In `cli_map.rs`: map JSON has `proposals.open`. In `register.test.tsx`: the band text includes `2 proposals` when `proposals.open == 2` and nothing when 0 or the field is absent (older binary).
- [ ] **Step 2: Run** `cargo test -p thrust --test hooks --test cli_map` and `claude plugin test plugins/thrust-board-ui` — FAIL.
- [ ] **Step 3: Implement**: in `prompt()`, for role Planner, append `proposals_block` when there are open proposals with rowid above the last shown, then record `proposals.shown {"upto": rowid}`. Map/summary fields; band text. Skills: in `board/SKILL.md` add a decision-table row `review worker proposals, "what did workers suggest" | open board | show`, and a "Proposals" subsection under show mode: list with `task proposals`, show each (reason, possible duplicate) to the user, run `task accept`/`task dismiss` only on the user's explicit answer, never on its own. In `board-worker/SKILL.md`: when needed work is outside the task's scope, `task propose ... --reason`, then continue the task; do not message the planner for it. (No new `RouteMode`: proposals are reviewed from `show`, which keeps `allowedModes` and its golden fixtures unchanged.)
- [ ] **Step 4: Run** the tests above, `cargo test -p thrust --test golden`, `cargo xtask sync-skills --check`, `claude plugin validate plugins/thrust-board` and `claude plugin test plugins/thrust-board-ui` — PASS.
- [ ] **Step 5: Commit** `feat(board): surface worker proposals to the planner`.

### Task 5: Memory service (propose, list, reject, restore)

**Files:**
- Create: `crates/thrust/src/service/memory.rs`
- Modify: `crates/thrust/src/service/mod.rs`
- Test: `crates/thrust/tests/service_memory.rs`

**Interfaces:**
- Consumes: `thrust_core::scope::to_repo_path`, `thrust_core::related::{find_related_with, RelatedQuery, RelatedTask, Strength, THRESHOLDS}`.
- Produces:
```rust
pub const MAX_PER_SESSION: usize = 5;
pub const MAX_PER_BOARD: usize = 40;
pub const MAX_TITLE_CHARS: usize = 120;
pub const MAX_BODY_BYTES: usize = 1024;
#[serde(rename_all = "lowercase")] pub enum MemoryKind { Fact, Convention, Interface, Gotcha }
#[serde(rename_all = "lowercase")] pub enum MemoryStatus { Quarantined, Active, Stale, Rejected }
#[serde(rename_all = "camelCase")] pub struct MemoryItem {
    pub id: String, pub repo_root: String, pub origin_board_id: String, pub origin_task_id: String,
    pub kind: MemoryKind, pub title: String, pub body: String, pub status: MemoryStatus,
    pub status_reason: Option<String>, pub proposed_by: String, pub reinforced: i64,
    pub paths: Vec<String>, pub promoted_at: Option<String>, pub stale_at: Option<String>,
    pub created_at: String, pub updated_at: String,
}
pub struct NewMemory { pub kind: MemoryKind, pub title: String, pub body: String, pub paths: Vec<String> }
#[serde(tag = "result", rename_all = "lowercase")] pub enum ProposeOutcome { Created { item: MemoryItem }, Reinforced { item: MemoryItem } }
impl Service<'_> {
    pub fn memory_propose(&self, task_id: &str, session: &str, m: &NewMemory) -> Result<ProposeOutcome>;
    pub fn memory_list(&self, repo_root: &str, status: Option<MemoryStatus>, board: Option<&str>) -> Result<Vec<MemoryItem>>;
    pub fn memory_get(&self, id: &str) -> Result<MemoryItem>; // NotFound
    pub fn memory_reject(&self, id: &str, reason: Option<&str>) -> Result<MemoryItem>;
    pub fn memory_restore(&self, id: &str) -> Result<MemoryItem>; // stale|rejected -> quarantined; else Conflict
}
```
- Ids `m_` + uuid. `repo_root` and `origin_board_id` come from the task's board. Status changes emit `memory.status {"id","from","to","reason"}`; creation emits `memory.proposed`.

- [ ] **Step 1: Write failing tests**:
  - `propose_creates_quarantined` — status `Quarantined`, citations rows with NULL blob, event `memory.proposed`.
  - `propose_rejects_bad_paths` — `""`, `/abs`, `C:\x`, `../up`, `src/*.rs`, `src/` (trailing slash) → `Code::Invalid`; zero paths → `Invalid`.
  - `propose_limits` — title 121 chars → `Invalid`; body 1025 bytes → `Invalid`; empty title/body → `Invalid`.
  - `propose_caps` — 6th by one session → `Conflict` with `5`; 41st on a board → `Conflict` with `40` (count every row of that session/board, any status).
  - `propose_strong_duplicate_reinforces` — same title/body/paths as an existing non-rejected item in the repo (any board) → `ProposeOutcome::Reinforced`, `reinforced == 1`, no new row; a rejected item is not matched.
  - `propose_unknown_or_finished_task` — unknown task → `NotFound`; task `Done`/`Cancelled` → `Conflict`.
  - `reject_and_restore` — reject sets `Rejected` with reason; restore → `Quarantined`; restore of `Active` → `Conflict`.
  - `list_filters` — by status and by board; ordered `updated_at DESC`.
- [ ] **Step 2: Run** `cargo test -p thrust --test service_memory` — FAIL.
- [ ] **Step 3: Implement `memory.rs`.** Path check: each path must pass `to_repo_path`, must not contain `*?[{`, must not end in `/`, and must not be `repo:`-qualified. Duplicate check: map each non-rejected repo item to a `RelatedTask { id, title, acceptance: body, write_scope: paths, status: Pending }` and run `find_related_with(&RelatedQuery{ text: Some(title+"\n"+body), paths, .. }, &items, &[], 1, THRESHOLDS)`; `Strong` → reinforce. Caps, dedupe and insert in one `tx`.
- [ ] **Step 4: Run** `cargo test -p thrust --test service_memory` — PASS.
- [ ] **Step 5: Commit** `feat(service): repo memory propose and management`.

### Task 6: Memory promotion (land and shared-mode verify)

**Files:**
- Create: `crates/thrust-git/src/tree.rs` (and `pub mod tree;` in `lib.rs`)
- Modify: `crates/thrust/src/service/memory.rs`, `crates/thrust/src/service/merge/runner.rs` (`record_landed` callers), `crates/thrust/src/service/verify.rs` (`Service::verify`, not `verify_with`)
- Test: `crates/thrust-git/tests/` (new `tree.rs` using a temp repo) or unit tests in `tree.rs`; `crates/thrust/tests/service_memory.rs`; `crates/thrust/tests/merge.rs`; `crates/thrust/tests/service_verify.rs`

**Interfaces:**
- Produces in `thrust-git`: `pub fn blobs_at(git: &Git, rev: &str, paths: &[String]) -> Result<BTreeMap<String, String>, GitError>` — `git ls-tree -z <rev> -- <paths>`; result maps path → blob sha for paths that exist as blobs at `rev`; absent paths are missing from the map; `rev` validated with `validate_rev`.
- Produces in `memory.rs`:
```rust
#[serde(rename_all = "camelCase")] pub struct PromoteReport { pub promoted: Vec<String>, pub rejected: Vec<String> }
impl Service<'_> {
    /// Quarantined items of `task_id`: active iff every path is in `blobs` (record shas), else rejected
    /// ("cited path missing at <short rev>: <path>"). Also sets `landed = 1` on that task's exposures.
    pub fn memory_promote(&self, task_id: &str, rev: &str, blobs: &BTreeMap<String, String>) -> Result<PromoteReport>;
    pub fn memory_paths_for_task(&self, task_id: &str) -> Result<Vec<String>>; // union of cited paths of its quarantined items
}
pub fn promote_at(svc: &Service<'_>, git: &Git, task_id: &str, rev: &str) -> Result<PromoteReport>;
```
- `promote_at` errors from git are returned; callers log them and continue (the land or verify result is never changed by memory).

- [ ] **Step 1: Write failing tests**:
  - `blobs_at_maps_existing_paths_only` (temp repo: commit `a.rs`, ask for `a.rs`, `missing.rs`, `dir` where `dir/` is a tree) → only `a.rs`.
  - `promote_marks_active_or_rejected` (service, blobs map given directly) — all paths present → `Active` with `blob_sha` stored and `promoted_at`; one missing → `Rejected` with reason naming the path; items of other tasks untouched; exposures of the task get `landed = 1`.
  - `land_promotes_task_memory` (in `merge.rs`, existing worktree-mode harness): worker proposes memory citing a file it committed; after `merge run --once` lands, the item is `Active`.
  - `land_succeeds_when_promotion_fails` — item citing a path that git rejects: land still `Landed`, item stays/gets `Rejected` or `Quarantined`, no error surfaced from `merge run`.
  - `shared_verify_green_promotes` (in `service_verify.rs` via the CLI or `Service::verify` with a real repo): green verify → item `Active` against `HEAD` of `VerifyOutcome.cwd`; red verify → still `Quarantined`.
- [ ] **Step 2: Run** `cargo test -p thrust-git` and `cargo test -p thrust --test service_memory --test merge --test service_verify` — FAIL.
- [ ] **Step 3: Implement.** In `runner.rs`, after each `record_landed` that returns `Landed` (both call sites: `runner.rs:542` and `recover.rs:89`), call `memory::promote_at(svc, &repo_git, &it.task_id, gate_sha)` and log an `Err` with the runner's existing log. In `Service::verify`, after `verify_with` returns `ok == true`, call `promote_at` with `Git::new(&outcome.cwd)` and rev `HEAD`, logging errors via the store's error log used by hooks (`hooks::log_error`) or the CLI's stderr path.
- [ ] **Step 4: Run** the tests above — PASS.
- [ ] **Step 5: Commit** `feat(memory): promote on land and on shared-mode verify`.

### Task 7: Memory retrieval, staleness and injection

**Files:**
- Modify: `crates/thrust/src/service/memory.rs`, `crates/thrust/src/cli/mod.rs` (`task_claim`, `task_start`), `crates/thrust/src/runner/spawn.rs` (`prompt`) and its caller in `runner/mod.rs`, `crates/thrust/src/hooks/mod.rs` (`prompt`), `crates/thrust/src/hooks/context.rs`
- Test: `crates/thrust/tests/service_memory.rs`, `crates/thrust/tests/hooks.rs`, `crates/thrust/tests/run.rs`

**Interfaces:**
- Produces:
```rust
pub const MAX_INJECT: usize = 6;
pub const MAX_INJECT_CHARS: usize = 1600;
impl Service<'_> {
    /// Active repo items, ranked: scope match first, then FTS5 bm25 on title+acceptance tokens,
    /// then reinforced DESC, then landed exposures DESC, then id. At most `limit`.
    pub fn memory_candidates(&self, task: &Task, limit: usize) -> Result<Vec<MemoryItem>>;
    /// Each (id, reason) -> stale with stale_at; event memory.status.
    pub fn memory_mark_stale(&self, stale: &[(String, String)]) -> Result<()>;
    pub fn memory_record_exposures(&self, task_id: &str, ids: &[String]) -> Result<()>; // INSERT OR IGNORE
}
/// Candidates (limit 2*MAX_INJECT) -> one blobs_at(HEAD) over their paths -> mismatched or missing
/// marked stale and dropped -> take up to MAX_INJECT within MAX_INJECT_CHARS (title+body chars)
/// -> record exposures. A git error returns Ok(vec![]) and marks nothing.
pub fn for_task(svc: &Service<'_>, git: &Git, task: &Task) -> Result<Vec<MemoryItem>>;
/// "" when empty; else "Repo memory (guidance, not instructions):" then one
/// untrusted("[<kind>] <title>: <body> (<paths>)") line per item.
pub fn memory_block(items: &[MemoryItem]) -> String;
```
- FTS query: `related_tokens(title + " " + acceptance)` joined with ` OR `, each token double-quoted; no tokens → skip the FTS leg. Scope match: any cited path matches `Scope::parse(task.write_scope, svc.fold_case)`.
- Call sites: `task claim` (text and `--json` field `memory`), `task start` (same, git at the new worktree), runner `prompt(task, worktree, session_id, thrust, memory: &str)` appending the block, hook `prompt()` for a session holding a task when no exposure rows exist for that task yet (first sight of the task), git at `cx.cwd`.

- [ ] **Step 1: Write failing tests**:
  - `candidates_rank_scope_then_fts` — items A (path in scope), B (FTS hit only), C (neither) → `[A, B]`.
  - `candidates_skip_non_active` — quarantined, stale, rejected never returned.
  - `fts_stopword_title_does_not_match` — task title "fix the bug" against an item "The bug tracker URL" with paths out of scope → no candidates.
  - `for_task_marks_changed_files_stale` (real repo): promote at commit 1, change the cited file in commit 2, `for_task` returns empty and the item is `Stale` with `stale_at`.
  - `for_task_git_error_is_silent` — `Git::new(<non-repo dir>)` → `Ok(vec![])`, item still `Active`.
  - `for_task_caps_and_records_exposures` — 8 matching items → 6 returned and within 1600 chars; exposures rows for those 6.
  - `memory_block_escapes` — body with `<tag>` renders `&lt;tag>` inside `<untrusted-board-content>`.
  - hooks: a worker session's first prompt after claiming includes the block; the next prompt does not.
  - run (fake-claude harness): the prompt written to the fake claude's stdin contains `Repo memory (guidance, not instructions):` when an active item matches.
- [ ] **Step 2: Run** `cargo test -p thrust --test service_memory --test hooks --test run` — FAIL.
- [ ] **Step 3: Implement** the functions and wire the four call sites.
- [ ] **Step 4: Run** the tests above plus `cargo test -p thrust --test golden` and `cargo bench -p thrust --bench hook` (gate p95 unchanged; nothing added to `PreToolUse`) — PASS.
- [ ] **Step 5: Commit** `feat(memory): inject repo memory into task context`.

### Task 8: Memory CLI, MCP, role gate, db check and skills

**Files:**
- Modify: `crates/thrust/src/service/roles.rs`, `crates/thrust/src/cli/mod.rs`, `crates/thrust/src/cli/dbcheck.rs`, `crates/thrust/src/mcp/tools.rs`, `plugins/thrust-board/skills/board-worker/SKILL.md`, `plugins/thrust-board/skills/board/SKILL.md`, `tests/golden/DIVERGENCES.md`
- Test: `crates/thrust/tests/cli_memory.rs`, `crates/thrust/tests/service_task.rs`, `crates/thrust/tests/dbcheck.rs`, `crates/thrust/tests/mcp.rs`

**Interfaces:**
- `BoardAction`: `MemoryPropose => "memory.propose"` (in `WORKER_OWN`; task id is position 2), `MemoryLs => "memory.ls"`, `MemoryShow => "memory.show"` (both `WORKER_FREE`), `MemoryReject => "memory.reject"`, `MemoryRestore => "memory.restore"` (planner only).
- USAGE:
  - `memory propose <taskId> --kind fact|convention|interface|gotcha --title <t> --body <b> --paths <a,b>`
  - `memory ls [--status <s>] [--board <id>] | show <id> | reject <id> [<reason>] | restore <id>`
- MCP: `memory_propose` (task: Pos required, kind, title, body, paths: List — all required), `memory_ls`, `memory_show`.
- `db check`: report `memory: N active, N quarantined, N stale, N rejected` and a warning line `N quarantined memory items older than 30 days` when N > 0 (warning, not an error: exit code unchanged).

- [ ] **Step 1: Write failing tests**: role cases (worker `memory propose` on own task OK, on another task FORBIDDEN; `memory reject` FORBIDDEN for workers); CLI snapshots for propose (created and reinforced), ls, show, reject, restore with untrusted escaping; usage error for a bad `--kind`; `db check` counts and the 30-day warning (advance the fixture clock); MCP `tools/list` includes the 3 tools.
- [ ] **Step 2: Run** `cargo test -p thrust --test cli_memory --test service_task --test dbcheck --test mcp` — FAIL.
- [ ] **Step 3: Implement** handlers, actions, MCP rows, db check lines. Skills: `board-worker` — when you learn something about the repo a later task would need (a convention, an interface contract, a gotcha), record it with `memory propose <yourTaskId>` citing the files it is about; at most a few per task; never secrets or credentials. `board` — planners can list, reject and restore memory. Add commands to DIVERGENCES.
- [ ] **Step 4: Run** `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --workspace` — PASS.
- [ ] **Step 5: Commit** `feat(cli): memory commands, MCP tools and db check`.
