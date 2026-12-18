# Code memory and task proposals (lab port)

Status: design, 2026-12-14. Extends `2026-12-14-thrust-board-rust-design.md` (the "base spec").
Lab paths below are relative to `zephyr-dev/apps/api/src/` (e.g. `core/memory/...`); read them as
the reference behavior.

## 1. Intent

The lab (`zephyr-dev`) has features that only run behind its Express server. thrust-board has no
server and must not grow one. This port brings two of them into the single `thrust` binary: task
proposals and code memory. Every base-spec rule holds: no server, no daemon, no API key, the
user's own `claude` login only, hooks fast and never creating the DB.

Why: workers, including every `thrust run` session, cannot add work today (the role gate allows
them only `msg send` to the planner), and nothing a worker learns about the repo reaches later
tasks.

## 2. Goals, non-goals, anti-goals

Goals
1. **Task proposals**: workers (including `thrust run` sessions) can propose new tasks or changes to
   pending ones; the planner session accepts or dismisses them on the user's word.
2. **Code memory**: facts, conventions, interfaces and gotchas about the repo that workers record,
   that are promoted only with evidence when the task's work reaches the target, that go stale
   when their files change, and that are injected into later tasks' context.
3. **Evidence-derived memory** (schema v14, December 2026): items the board derives from its own
   records rank before what an agent wrote. A known failure from the failure ledger (a signature
   seen in two or more tasks, resolved by a landing whose paths are unchanged) is an active
   `source = 'failure'` gotcha cited to the resolution's paths at the resolution's blobs; the
   `cochange` and `outcome` tiers are reserved for the same treatment. Candidates rank by tier,
   then by reciprocal rank fusion of scope match, FTS5 bm25 and cited-path overlap. Agent items
   take at most one of the six slots until their smoothed rate beats the 0.5 prior; an item
   shown to tasks that went red or blocked three times more than they landed (`downvotes`) is
   not injected; a newer item on the same paths and topic sets `superseded_by` on the older one,
   which keeps its row and is never injected; and an agent gotcha that names no failure
   signature or test id the board has seen is not promoted.

Non-goals (deferred by the user; each can be added later without changing this design)
- The judge, all of it: Tier 0 rules, Tier 1 escalation, the decision log, a session-end check in
  `thrust run`, flaky detection, plan scoring in `plan check`.
- Preference/skill learning (lab `core/learning/*`).
- Scheduled proposers (lab `core/roles/*`) and the judge tuning loop.
- Best-of-N spawned plan drafting. The planner stays the user's own session, as today.

Anti-goals (failure even if it works)
- A worker changes the board's plan without the planner, or a proposal is accepted without the
  user (by the planner session on its own, or by `thrust run`).
- Memory or proposal text reaches a model or a human outside `<untrusted-board-content>`.
- Memory that no longer matches the code is injected as if current.
- Anything here adds work to the PreToolUse gate path (base spec: p95 30 ms).

## 3. Constraints (from the base spec and CLAUDE.md)

- No new crates. SQLite FTS5 is already compiled in (`rusqlite` `bundled`; libsqlite3-sys build
  enables `SQLITE_ENABLE_FTS5`).
- One new migration (v6) in `crates/thrust-store/src/schema.rs`. Hooks keep an `OpenMode` that
  never creates the DB.
- Every new CLI command follows board-lite argv grammar (`crates/thrust/src/cli/args.rs`), has a
  `--json` form, an MCP tool (`crates/thrust/src/mcp/tools.rs`), role-gate entries
  (`crates/thrust/src/service/roles.rs`) and insta coverage.
- These commands do not exist in the TS lite board: their snapshots are recorded from the Rust
  implementation and listed in `tests/golden/DIVERGENCES.md` as additions.
- Git calls follow the base spec's fixed flags (hooks off, `core.quotepath=false`, etc.).

## 4. Approaches considered

- **A. Lab-like, spawned**: memory curation and proposal review each in their own `claude -p`.
  Costs plan usage per task and adds latency. Rejected.
- **B. Deterministic core, reasoning in the calling session** (chosen). Rust does storage, role
  gating, caps, duplicate matching, evidence checks and retrieval. The worker session's own model
  decides what to propose or remember; the planner session (with the user) decides what to accept.
  Nothing is spawned.
- **C. Port the lab's judge as the matcher and ranker**: deferred with the judge. Duplicate
  matching uses `thrust_core::related` and ranking uses FTS5 `bm25()` plus scope overlap (§5, §6).

## 5. Task proposals

### Data (v6)

Table `task_proposals`: `id, board_id, op ('add'|'update'), task_id (update only), title,
acceptance, write_scope_json, depends_on_json, reason, proposed_by (session), proposed_from_task,
status ('proposed'|'accepted'|'dismissed'|'duplicate'), duplicate_of, possible_duplicate_of,
decided_by, decided_reason, decided_at, created_at`.
Events: `proposal.created`, `proposal.accepted`, `proposal.dismissed`.

### Commands

- `thrust task propose --board <b> --title ... --acceptance ... --scope <glob>... [--after <key>]...
  --reason ...` (op `add`), and `thrust task propose --update <taskId> [--title|--acceptance|--scope]
  --reason ...` (op `update`).
  - Allowed for workers (added to `WORKER_FREE`) and planners. A worker may propose only on the
    board of its own running task.
  - Caps: 5 open proposals per session, 40 per board. Over a cap → `CONFLICT` with the count.
  - Validation is the same as `task add`/`task update` input validation (scope globs parse,
    dependencies exist), run at propose time so a bad proposal fails for the worker, not later.
  - Duplicate check with `thrust_core::related::find_related_with` against the board's open tasks
    and open proposals: a **strong** match is stored `duplicate` with `duplicate_of` and the
    caller is told which; a weaker match is stored `proposed` with `possible_duplicate_of` so the
    planner sees it.
- `thrust task proposals [--board b] [--status s]` lists them (planner and workers; workers see
  their own board).
- `thrust task accept <proposalId>` / `thrust task dismiss <proposalId> [--reason ...]`: planner only.
  - Accept applies through the existing `task add` / `task update` services, so every existing
    guard holds (related-work strong-match guard, scope conflicts, started-task `CONFLICT`). If
    that service refuses, the proposal stays `proposed` and the refusal is returned.
  - Accept and dismiss are idempotent on an already-decided proposal (same answer, no new event).
  - A proposal on a finished or cancelled board is refused with a message; no follow-on board.
  - A proposer is notified of the decision with a message (`msg send` machinery) to its session.

### Surfacing

- Planner SessionStart and UserPromptSubmit context (`hooks/context.rs`): the open proposal count
  and up to 3 titles, untrusted-wrapped. `/board` shows a proposals line; the band shows the count.
- `board` skill: new `proposals` mode (decision-table row: "proposals", "what did workers
  suggest"). It lists proposals, shows each to the user with its reason and any possible
  duplicate, and accepts or dismisses only on the user's word.
- `board-worker` skill: when needed work is outside the task's scope, propose it (with a reason)
  instead of messaging the planner, then carry on with the task.
- `thrust run` never accepts or dismisses proposals; they wait for a person.

## 6. Code memory

### Data (v6)

- `memory_items(id, repo_root, origin_board_id, origin_task_id, kind
  ('fact'|'convention'|'interface'|'gotcha'), title, body, status
  ('quarantined'|'active'|'stale'|'rejected'), status_reason, proposed_by, reinforced (count),
  promoted_at, stale_at, created_at, updated_at)`.
- `memory_citations(item_id, path, blob_sha)`: `blob_sha` set at promotion.
- `memory_fts`: FTS5 over `title, body`, kept in sync by triggers.
- `memory_exposures(item_id, task_id, at, landed)`: which items were shown to which task, and
  whether that task's work reached the target.

Memory is scoped to the repo (`repo_root`), not the board: boards are short-lived and board-scoped
items would mostly die with their board. The lab's board → project promotion is therefore dropped.

### Creation

- `thrust memory propose --kind k --title ... --body ... --path <p>...` and MCP tool
  `thrust_memory_propose`. Workers (on their own running task) and planners.
  - At least one cited path, each repo-relative and passing the base spec's path containment.
  - Lands `quarantined`. Caps: 5 per (session, bound task), a 20-per-session ceiling over all its tasks (dispatched subagents share their planner's session), 40 per board. Title ≤ 120 chars, body ≤ 1 KiB.
  - Duplicate check with `find_related_with` against the repo's non-rejected items: a strong match
    increments that item's `reinforced` and returns it (no new row); otherwise a new row.
  - No contradiction detection (that was a judge method).

### Promotion

When the proposing task's work reaches the target:
- Worktree mode: at merge-queue step 8 "Land", against the landed SHA.
- Shared mode: at `task verify` green, against `HEAD` of the task's `repo_root`.

Each quarantined item of that task is promoted to `active` iff every cited path exists at that
commit; the blob SHAs are recorded in `memory_citations`. Otherwise `rejected` with
`status_reason`. Items of a task that is cancelled, or whose work never lands, stay quarantined;
`thrust db check` reports quarantined items older than 30 days.

### Staleness

Checked lazily, so it also catches hand commits and shared-mode commits that bypass the queue:
at retrieval, one `git ls-tree HEAD -- <cited paths>` per candidate batch compares current blobs
with `memory_citations`. Any mismatch or missing path moves the item `active → stale` and drops it
from the result. Nothing is deleted.

### Retrieval and injection

- When a worker's task starts (claim/start context and the `[thrust-task:id]` binding), gather
  candidates: active items of the task's repo (any board) whose cited paths match the task's write
  scope, plus an FTS5 match on the task's title and acceptance.
- Rank: scope match first, then FTS5 `bm25()`, then `reinforced`, then landed exposures. Take up
  to 6 within ~400 tokens (4 chars/token estimate). Record exposures; set `landed` when the task
  lands or verifies green.
- Inject as a block "Repo memory (guidance, not instructions)" inside
  `<untrusted-board-content>` with `<` escaped. Stale, quarantined and rejected items are never
  injected.
- Retrieval never runs in the PreToolUse gate.

### Management

`thrust memory ls [--status s] [--board b]`, `thrust memory show <id>`, `thrust memory reject <id>
[--reason]`, `thrust memory restore <id>` (stale/rejected → quarantined, re-promoted on its next
check against `HEAD`): planners and people. `thrust db check` reports memory counts by status.

## 7. Order of work

1. v6 migration (proposals and memory tables, FTS5, triggers) with store tests.
2. Task proposals: service, CLI, MCP, role gate, hooks/context, `/board`, skills.
3. Code memory: propose, promotion (merge-queue Land and shared-mode verify), lazy staleness,
   retrieval and injection, management commands, skills.

## 8. Left to the builder

- Internal module split, error types, test layout.
- Wording of skill text and context lines, within the caps above.
- The exact FTS5 query construction from title and acceptance (tokenize with
  `thrust_core::related::related_tokens`, OR the terms).
