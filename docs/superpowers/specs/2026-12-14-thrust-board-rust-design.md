# thrust-board (Rust): a lean, distributable Thrust

Status: design, 2026-12-14. Plan: `docs/superpowers/plans/2026-12-14-thrust-board-rust.md`.
Both files move to the new repo in its first task.

## 1. What this is

A new public repository, `thrust-board`, that ships the part of Thrust people install: a single Rust
binary `thrust` plus two Claude Code plugins. It replaces the Node `thrust-board` lite plugin and adds
the two things that make Thrust stronger than file-lock orchestrators (forge-orchestrator):
**per-task worktrees with a test-gated merge queue**, and **a hook gate that keeps every write
inside the task's scope**. A headless runner (`thrust run`) comes last.

This repo (`thrust`, folder `zephyr-dev`) stays the lab: web board, Express API, judge, benchmarks,
design studio, Redis, Go supervisor. The new repo imports nothing from it. Code moves by porting,
checked against golden fixtures recorded from the TS implementation.

### Goals

1. `curl | sh` / `irm | iex` / `cargo install` installs one binary under 6 MB with no runtime
   dependencies, Windows included (Forge's installer exits on Windows).
2. A board shown in Claude Code at **zero model tokens**: `/board` prints a task map that goes into
   no model request, plus a live pane and a one-line band above the prompt.
3. Parity with the lite board (`packages/board-lite` + `board-core`, including the related-work
   changes on `feat/related-work`), proven by golden fixtures, with the documented fixes in §9.
4. Parallel tasks that are each fine alone but break together get caught before they land:
   rebase, re-verify, merge only the tested SHA, and turn a failure into a fix task.
5. Hooks fast enough to run on every tool call: p95 under 30 ms on Windows for the PreToolUse
   gate (the Node bundle pays ~80-150 ms of startup per hook).

### Non-goals (v1)

Web UI, HTTP server, SSE, judge (Tier 0 or 1), learning/memory, design guard, scaffolds, Redis,
multi-repo workspaces, the worktree pool, Codex as a plugin host, task proposals, reports beyond
`db check`. Each one stays in the lab until a measurement says the product needs it.
Amended: scaffolds are no longer a non-goal; they ship off by default under the kill criteria
of [ADR 0002](../../adr/0002-plan-scaffold.md).

## 2. Incoming changes on main and what they change here

| Change | Effect on this design |
|---|---|
| Rename Zephyr → Thrust (`3f461898`): `thrust` CLI, `THRUST_*` env, `~/.thrust`, plugins `thrust`/`thrust-board`, repo `JuanCavallin/thrust` | Every name in this design is Thrust. The crate cannot be `thrust` (taken on crates.io by the http-rs framework): the crate is `thrust-board`, the binary `thrust`. |
| `feat/related-work` (unmerged, active): `task amend`, `task related`, `task add --related --reason`, a strong-match guard on `task add`, commit `paths` evidence, a related-work block on UserPromptSubmit, events `task.amended`/`task.related`/`related.shown`, fixture `board-core/src/__fixtures__/related-cases.json` | Part of the v1 contract. Golden fixtures are recorded **after it merges to main**. The matcher ports against `related-cases.json`. |
| `feat/lease-observability` (unmerged): server-side `lease.released`/`lease.queued`, lease report | Nothing in the lite board. `board push`/`board show` must ignore unknown server events (serde: no `deny_unknown_fields` on remote types). |
| Plugin directory readiness (`79ff41c1`): the directory's security scan rejects minified code; `userConfig` with sensitive values in Claude Code's credential store; plugin.json metadata; README and `docs/PRIVACY.md` | The plugins carry no binary and no generated code: text only (JSON, Markdown, a readable shell shim, the `.tsx` mod). The binary is installed separately and found through `userConfig.binaryPath` or PATH. Same metadata fields and privacy doc. |
| CI + release-please (`337abb3e`): plugin validation, secret scan, release-please | Same pattern in the new repo, with release-please's Rust release type and cargo-dist building the binaries. |
| Worktree pool + junction relink (`a97b9ea3`) | Out of scope: the lite board uses Claude Code's own `isolation: "worktree"` checkouts and plain `git worktree add`; no pooled `node_modules` to relink. |
| `docs/plan-format.md` as the single source synced into skills | The new repo owns its own `docs/plan-format.md`; `cargo xtask sync-skills` copies it into the skills and CI fails on drift. |

## 3. Architecture

```
thrust-board/
  crates/
    thrust-core/    pure: paths+globs, plan schema+check+waves, state machine, edit ops,
                  related-work matcher, board map layout, context text. No IO, no clock.
    thrust-store/   rusqlite (bundled): schema v1..v4, migrations, transactions, events.
    thrust-git/     git subprocess wrapper (hooks off, fixed flags), repo key, worktree ops,
                  merge primitives (rebase, conflict staging, CAS ref advance).
    thrust/         the binary: CLI, service layer, hooks, gate, verify exec, merge runner,
                  MCP stdio, headless runner. Platform process code lives here (proc/).
  plugins/
    thrust-board/      classic plugin: hooks.json -> shim -> `thrust hook <Event>`; skills; commands
    thrust-board-ui/   mod: /board display-only, pane, band (hooks module, .tsx)
  tests/golden/   scenarios + expected outputs recorded from the TS bundle
  tools/record-golden/   Node script that replays scenarios against the TS bundle
  xtask/          sync-skills, golden normalize, release helpers
  docs/
```

Why four crates and not one: `thrust-core` is pure, so the bulk of the logic (globs, plan check,
state machine, matcher, map layout) is tested in microseconds with no temp dirs, and its API is
what the service layer and the mod's JSON both depend on. `thrust-store` and `thrust-git` isolate the
two kinds of IO that have edge cases of their own. Everything else is one binary crate; splitting
it further buys nothing.

### Dependencies (complete list; anything else needs a reason in the PR)

`serde`, `serde_json`, `rusqlite` (`bundled`), `uuid` (v4), `jiff` (timestamps,
IANA zones for plan-limit resets), `fs4` (file locks), `ureq` (rustls; `board push` only),
`windows-sys` (Job Objects, Windows only), `libc` (unix only), `thiserror`, `anyhow` (bin only).
`rustls` (`ring` provider for `ureq`; ureq's own `rustls` feature pulls aws-lc-rs, most of the size budget). `clap` is dropped: the CLI keeps board-lite's argv grammar (flags anywhere, a value flag takes the next word, `-x` is a positional, last repeat wins), which clap cannot express. Dev: `assert_cmd`, `insta`, `tempfile`, `proptest`. No async runtime: everything is a short
synchronous process, and the runner uses threads.

### Process model

No resident process in the plugin path. Every hook and command is a fresh `thrust` process that
opens SQLite, does one transaction or a few, and exits. Two operations are long-running and take an
exclusive file lock next to the DB so only one instance runs per DB:

- `thrust merge run` holds `merge.lock` while it drains the merge queue.
- `thrust run` (headless runner) holds `runner-<boardId>.lock`.

A lock is advisory (`fs4`), released by the OS when the process dies, so a crash never leaves a
stale lock. Recovery state lives in SQLite rows, not in the lock.

### Storage

Same file as the TS plugin: `THRUST_BOARD_DB`, else `~/.thrust/board.sqlite`. Same tables v1-v3
(boards, tasks, events, sessions, evidence, messages, meta), so a board created by the Node plugin
opens in Rust. Pragmas in order: `busy_timeout=5000`, `journal_mode=WAL`, `foreign_keys=ON`,
`synchronous=NORMAL`. Every mutation is one `BEGIN IMMEDIATE` transaction that writes the state
row and its event together; event `seq` is `MAX(seq)+1` per board inside that transaction.
Migrations are append-only and version-stamped in `meta`; a file newer than the binary refuses to
open with `UNAVAILABLE`. Hooks never create the DB.

v4 (first Rust-only migration), applied on open:
- `tasks.claim_token INTEGER` from a global counter in `meta` (`claim_seq`), bumped on every claim
  and takeover.
- `boards.mode TEXT NOT NULL DEFAULT 'shared'` (`shared` | `worktree`), `boards.target_ref TEXT`,
  `boards.merge_approval TEXT NOT NULL DEFAULT 'auto'` (`auto` | `manual`).
- `merge_items(id, board_id, task_id, claim_token, branch, head_sha, gate_sha, state, attempt,
  fix_of, reason, runner_pid, started_at, updated_at)`; `state` in
  `queued | running | awaiting_approval | landed | conflict | red | held | stale`.
v5 (with the headless runner, Task 22): `runs(id, board_id, pid, started_at, ended_at, workers)`
and `run_sessions(id, run_id, task_id, pid, worktree, started_at, ended_at, outcome,
interruptions, plan_limit_requeues)`.

Coexistence: once v4 is applied, the Node plugin's CLI refuses the file ("newer than this plugin")
and its hooks log and stay silent. `thrust doctor` detects both plugins installed and says to remove
the Node one.

## 4. Board modes

**shared** (default; what the lite board does today): workers commit on the checked-out branch or
in Claude Code's `isolation: "worktree"` checkouts; `task done` → review; `task verify` runs the
board's verify argv in the recorded worktree; green → done. Overlap safety is the plan check
(`SCOPE_CONFLICT`) plus claim-time cross-board overlap plus the gate (§6).

**worktree** (`board create --mode worktree [--target <branch>]`): `task done` in a worktree
records branch + HEAD + claim token and enqueues a merge item. `thrust merge run` (§5) integrates
into `target_ref` (default: the branch checked out where the board was created). `task verify` is
the merge gate's verify and is not run separately. `thrust task start <id>` claims a task and creates
its worktree at `.thrust/worktrees/<key>` on branch `thrust/<board>/<key>` from the target's tip;
Claude Code `isolation: "worktree"` checkouts work too, since `task done` records whichever
worktree it runs in.

## 5. Merge queue (worktree mode)

`thrust merge run [--board <id>] [--once]` takes `merge.lock` (non-blocking; if held, prints who
holds it and exits 0) and processes queued items one at a time, FIFO by enqueue time:

1. **Recover first.** Any item in `running` (its runner died): if the task worktree is mid-rebase,
   `git rebase --abort`; if `gate_sha` is set and is an ancestor of `target_ref`, mark `landed` and
   the task done; otherwise back to `queued` with `attempt+1`.
2. **Validate.** The task is still `review` and its `claim_token` equals the item's (a retried or
   re-claimed task invalidates the item → `stale`). The worktree exists and its branch tip equals
   `head_sha` or descends from it.
3. **Commit leftovers.** If the worktree is dirty (after adding `CACHEDIR.TAG` dirs and the
   configured build output to `info/exclude`), commit them as `thrust: leftover edits for <key>`.
4. **Rebase** onto `target_ref`'s current SHA (`T0`). On conflict: record the conflicted paths,
   `rebase --abort`, then stage the conflict for a fixer: reset the branch to `T0`, squash-merge
   the old head, commit with markers as plain content (restore the old head if any step fails).
   Create fix task `<key>-fix-<n>` (same scope and acceptance, note listing the paths, recorded on
   the same worktree/branch, status ready, `fix_of` linked); the item goes `conflict`, the task
   `failed` with reason `merge_conflict → <fix key>`. After 2 fix generations: `held` for a person.
   A fix task inherits the failed task's dependencies (it never depends on the failed task).
   When a fix lands, every failed task of its chain (the first task and earlier fixes) goes to
   `done` with reason `landed via <fix key>`, so their dependents unblock and the board settles.
5. **Verify** with the board's verify argv in the worktree (same executor as `task verify`).
   - Green → `gate_sha = HEAD`.
   - Red → rerun once. Green on rerun → flaky signal recorded, continue.
   - Red twice → run the verify at `T0` in a scratch detached worktree (cached per `T0`).
     Also red → **base red**: item `held`, board merges paused, message to the planner. Green at
     `T0` → fix task as in step 4 with the failure tail in its note; item `red`.
   - Exit 124 (timeout), 127 (not found) or 128 (signal) → **environment failure**: `held` for a
     person, never a fix task.
6. **Approve** when `merge_approval = manual`: park as `awaiting_approval` (fence-free; state only)
   and move on. `thrust merge approve <taskId>` re-queues it; it restarts at step 2, because the
   target may have moved.
7. **Advance the target, pinned to `gate_sha`, with CAS:**
   - If `target_ref` is checked out in some worktree W: W must be clean and at `T0`; run
     `git -C W merge --ff-only <gate_sha>`. W dirty or moved → item back to `queued`, a message to
     the planner, and the queue stops (never touch a person's dirty tree).
   - Not checked out anywhere: `git update-ref refs/heads/<target> <gate_sha> <T0>`, which fails if
     the ref moved.
   - CAS failure (target moved since `T0`): re-run from step 4, up to 2 times, then `stale`.
8. **Land.** Item `landed`, task `done`, `settle()`; the branch is deleted only if it was created
   by thrust (not a Claude Code worktree branch the session still owns).

Every git call in the merge path runs with hooks off (`-c core.hooksPath=<empty temp dir>`), since
worktree hooks are agent code. Fixed flags on every call: `core.autocrlf=false`, `core.quotepath=false`,
`core.longpaths=true` on Windows, `GIT_TERMINAL_PROMPT=0`. Lock-contention errors (`index.lock`)
retry after 100/300/900 ms.

Triggering: the `TaskCompleted` and `Stop` hooks spawn `thrust merge run --once` detached when the
session's board is in worktree mode and has queued items. Because of the lock, extra triggers are
cheap no-ops.

## 6. Gate (PreToolUse)

`thrust hook PreToolUse` decides only for **workers**: sessions that hold a running task. For
everyone else it answers nothing (Claude Code's own permission flow runs). Decisions:

| Tool | Rule |
|---|---|
| Edit, Write, MultiEdit, NotebookEdit | each target path must pass containment (below) and be inside the scope of the task the call belongs to; else deny with the scope in the reason |
| Bash, PowerShell | a classifier resolves write targets for `>`/`>>`, `tee`, `rm`, `mv`, `cp`, `sed -i`, `touch`, `mkdir`, `git checkout -- <path>`, `Remove-Item`, `Set-Content`, `Out-File`, `New-Item`; resolved targets get the same scope check; unresolvable shell is `unknown` |
| Agent/Task | binding via `[thrust-task:<id>]` as today |
| anything else | no opinion |

Interactive vs headless: in an interactive session, `unknown` and internal errors give no opinion,
so the normal permission flow runs, and the error is logged. In a headless session (`THRUST_HEADLESS=1`,
set only by `thrust run`), the gate is the only control: `unknown`, an `ask`, a parse failure, any
internal error and a missing DB all **deny**, and only an explicit allow exits 0 with an allow.

**Tiered commands (T0-T4).** `unknown` is no longer always a deny for a worker. A task holder on
a worktree board may run an unclassified command under check-and-revert inside its disposable
worktree (T2): the gate snapshots the worktree, lets the command run, then audits every change
against the task writeScope plus scratch (never a sub-scope) and reverts anything outside it.
Other sessions keep the old rule. Switches `gate.contained` and `gate.interactive` turn this off.
See [ADR 0001](../../adr/0001-tiered-command-gate.md).

**Which task a call belongs to:** if the hook payload carries an agent id bound by the Agent
hook, that agent's task; else if the session holds exactly one task, that one; else the task whose
recorded worktree contains the target path; else deny (worker) with "ambiguous task". The first
implementation task of the gate captures real payloads to confirm which agent fields Claude Code
sends for subagent tool calls.

Spike result (Task 13; Claude Code 2.1.346, Windows; payloads in
`tests/fixtures/hook-payloads/`): a subagent's tool calls carry the parent's `session_id` plus
`agent_id` and `agent_type`, and their `cwd` is the subagent's worktree
(`<repo>/.claude/worktrees/agent-<agent_id>`). SubagentStart carries `agent_id` but neither the
Agent prompt nor its `tool_use_id`. So the binding is by order: the Agent PreToolUse records the
`[thrust-task:<id>]` tag (`agent.started` with `taskId`), and the next SubagentStart of the session
records `{agent_id, taskId}` when exactly one tagged Agent call is waiting since the last attached
start. Two tagged agents dispatched together are not told apart; their calls fall through to the
other rules. The containment root is the toplevel of the call's `cwd`, so a subagent is held to
its own worktree.

**The gate is not a sandbox (residual risk).** It judges the files a tool call names. It does
not confine what a program does once it runs. The shell classifier counts build and test
runners as read-only (`cargo test`, `npm test`, `pytest`, `go test`, `tsc --noEmit`, ...), but
they execute project code: tests, build scripts, `package.json` scripts, and config files
(`.cargo/config.toml`, `tsconfig.json`, `conftest.py`). A worker may have written any of that
inside its scope, so such code can write anywhere the OS user can, `CLAUDE.md` and `.git`
included. The same holds for snapshot updates and caches that runners write by default. For
every command it counts as read-only, the classifier allows only listed options (no
abbreviations, unknown clusters or attached values). That stops a runner from being pointed
elsewhere through its arguments, but not through the code it runs. Isolation from that needs
an OS sandbox around the worker (a container, a separate user, or a job object with a
restricted token). The gate does not provide one.

**Containment** (port of `pathContainment.ts` with the fixes in §9): reject empty, NUL, `~`,
`\\?\`, `//./`, UNC and drive-relative paths; resolve relative to the session cwd; realpath the
nearest existing ancestor of both root and target (catches symlinks and junctions); the result
must be inside the task's worktree (or repo toplevel in shared mode). Protected, writable by no
worker: `.git/`, `.claude/`, `.codex/`, `.agents/`, `.thrust/`, `AGENTS.md`, `CLAUDE.md`
(case-insensitive on Windows and macOS).

**Hot files** (`package.json`, lockfiles, `Cargo.toml`, `go.mod`, `pyproject.toml`, ...; extend
with `THRUST_HOT_FILES_EXT`): writable only when the scope names them literally (no wildcard
grants a hot file), or when the file does not exist yet and lies inside the scope.
Typed hot-file intents for a later board: [ADR 0003](../../adr/0003-hot-file-intents.md).

## 7. Zero-token UI

`thrust board map [--json] [--width N] [--ascii]` lays the board out in `thrust-core`: layer = longest
dependency depth; one column per layer; glyphs `✓` done, `●` running, `◐` review, `○` ready,
`·` pending, `✗` failed, `⊘` blocked/cancelled (ASCII `+ * ~ o . x -` with `--ascii` or
`THRUST_ASCII=1`); the critical path (longest chain of not-done tasks, by count) is marked; keys
truncate to fit `--width`; above 8 layers or under 40 columns it falls back to a list grouped by
layer. `--json` returns `{board, counts, layers:[[taskRef]], edges, critical:[key], merge:[...]}`;
the mod renders this, so terminal, mod and fallback all show the same map.

`thrust-board-ui` (mod):
- `/board` with no arguments: the mod's `command.run` hook runs `thrust board map --json` via
  `$.process.run` and answers `{ text, isTextDisplayOnly: true }`: drawn, kept, sent in no
  request. With arguments it calls `next(e)` so the core plugin's `/board <request>` prompt runs.
  If a mod cannot intercept another plugin's command, the mod registers `/thrust` for display instead
  and `/board` stays the prompt (decided by the spike in Task 16).
- A pane (`$.ui.open({ id: 'thrust-board', title: 'Board' })`) redrawn every 2 s by `$.clock.every`
  while open, and after Edit/Write/Bash/Agent tool calls; it reads JSON, never writes.
- An above-prompt band `board 4/9 · 2 running · 1 queued · 1 blocked`, hidden when no open board.
- `userConfig.binaryPath` (optional): absolute path to `thrust`; else PATH.
- If the binary is missing or fails: the band reads `thrust: not installed (see /plugin)`, `/board`
  prints the install line, and nothing throws.

Fallback without mods: the core plugin's UserPromptSubmit hook recognizes a prompt that is exactly
`/board` or `/thrust-board:board`, prints the map as the block reason (shown to the person, not
sent), and blocks the prompt.

Spike (Task 16), answered from the Claude Code 2.1.346 mod types, `claude plugin validate`,
`claude plugin test` and the hooks docs, not a live session:
- A mod's `command.run` hook may name a command it does not register; validate lists it as a
  gating hook (with `.catch`), and `e.command` is the name "aliases and folds resolved". Plugin
  commands are namespaced, so the core plugin's command is `thrust-board:board`; the mod matches
  `['board', 'thrust-board:board']`. Under `claude plugin test` a bare `thrust-board:board` is
  answered by the mod with `isTextDisplayOnly: true` and nothing beneath runs; with arguments
  `next(e)` reaches the command beneath. The types say a display-only answer "is drawn and
  kept, and goes in no request". So `/board` stays the display command; `/thrust-board` (the
  mod's own command) is the alias, and `/thrust-board pane` opens the pane. UNVERIFIED — owner
  check: in a live session, typing the short `/board` reaches the hook (as either name) and the
  token counter does not move.
- UserPromptSubmit gets the line as typed (`/board` or `/thrust-board:board` plus arguments), not
  the expanded command body. `decision: "block"` with `reason`: the reason is shown to the
  person and not added to context, and the prompt does not run; the shown message ends with
  `Original prompt: ...` unless `hookSpecificOutput.suppressOriginalPrompt` is true. The exact
  trigger is the trimmed prompt equal to `/board` or `/thrust-board:board`. UserPromptExpansion
  (`command_name: "thrust-board:board"`, empty `command_args`) is a narrower alternative.
- With no open board the mod expects `thrust board map --json` to exit 0 with `board: null`; a
  non-zero exit is shown as a failure on `/board` and hides the band; a spawn failure shows
  `thrust: not installed (see /plugin)`.

## 8. Plugin packaging

`plugins/thrust-board` (classic): `hooks/hooks.json` runs `sh "${CLAUDE_PLUGIN_ROOT}/hooks/run.sh"
<Event>` for the same event/matcher table as today, plus PreToolUse for
`Edit|Write|MultiEdit|NotebookEdit|Bash|PowerShell`. `run.sh` (readable, about 30 lines):
finds the binary (`$THRUST_BIN`, the `userConfig` value Claude Code exports, PATH), and if it is missing
prints the install hint on SessionStart only and exits 0 for every event (missing binary must never
deny in interactive sessions). It checks `thrust --version` against the range in
`hooks/required-version` once per session (cached under `~/.thrust/`). Skills `board` and
`board-worker` and commands `/board`, `/claim`, `/inbox` keep today's text with the CLI prefix
changed to `thrust`.

Spike (Task 15), answered from the Claude Code docs and the 2.1.346 CLI, not a live session:
a shell-form hook command runs through `sh -c` on macOS and Linux and through Git Bash on
Windows (PowerShell only when Git Bash is missing, where these hooks do not run), so no
`run.cmd` is needed; `sh` is Git Bash's `/usr/bin/sh`. Claude Code exports each `userConfig`
value to hook processes as `CLAUDE_PLUGIN_OPTION_<KEY>` with the key uppercased, so
`binaryPath` arrives as `CLAUDE_PLUGIN_OPTION_BINARYPATH` (`${user_config.KEY}` is refused in
shell-form commands). The version cache is `${THRUST_HOME:-~/.thrust}/version-check`: SessionStart
always re-checks, other events reuse it unless the binary is newer than the cache. UNVERIFIED —
owner check: a real Windows session runs the hooks through Git Bash and sees the option variable.

Distribution: cargo-dist builds `x86_64/aarch64` for Linux (musl), macOS, Windows (msvc);
`install.sh` and `install.ps1` pin a tag and verify SHA-256; `cargo install thrust-board`; the repo
is its own marketplace (`.claude-plugin/marketplace.json`) listing both plugins; `server.json` for
the MCP Registry once `thrust mcp` exists.

## 9. Fixes over the TS implementation (documented divergences)

1. **Case-insensitive scope matching on Windows and macOS** (TS matches case-sensitively, so
   `SRC/a.ts` vs `src/a.ts` disagree): scopes and targets are compared casefolded when the
   repo's filesystem is case-insensitive (probed once per repo by `git config core.ignorecase`).
2. **One basename rule for match and overlap:** a slash-less glob means `**/<glob>` in both
   `matches` and `overlaps` (TS matched basenames but overlapped by segments).
3. **Verify and gate commands come from the board row**, never from files in the agent's
   worktree; `.thrust/` is protected.
4. **Real CAS on the target branch** (`update-ref` with old value, or `merge --ff-only` in the
   one clean worktree that has it checked out); TS relied on an in-process lock.
5. **Single instance per long-running operation** via file locks (TS API had no guard).
6. **Claim tokens** make a queued merge stale when its task is retried or re-claimed.

Every divergence is listed in `tests/golden/DIVERGENCES.md` with the scenario that shows it.

## 10. Edge cases this design must keep (ranked)

Ported from the TS kernel inventory. Each one has a test in the plan.

1. Merge pinned to the tested SHA; target moved → re-gate ≤2 then `stale`.
2. Stale work never lands: claim token + review status re-checked before advancing.
3. Headless fails closed everywhere: only an explicit allow allows. Check-and-revert inside a
   disposable worktree (T2, task holders on worktree boards only, audited against the task
   writeScope plus scratch) produces that explicit allow; see
   [ADR 0001](../../adr/0001-tiered-command-gate.md).
4. Zero-spend: billing env stripped case-insensitively; `apiKeySource ≠ none` kills the session.
5. Crash anywhere is recoverable: mid-rebase abort; landed iff ancestor; running runner tasks
   stash-reset and re-queued without counting an attempt, blocked when interrupted more than 3
   times.
6. Path containment: devices, UNC, drive-relative, `..`, symlink/junction escapes, protected dirs.
7. Scope overlap is conservative (false positives allowed, false negatives never).
8. Out-of-scope writes are denied for workers, never escalated.
9. Flaky vs owned vs base red; a check that cannot run keeps the failure.
10. Environment failures are held for a person, never turned into fix tasks.
11. Conflicts become fix tasks with staged markers; a failed staging restores the old head.
12. Git hygiene: hooks off, fixed flags, lock retries, `worktree` admin serialized per repo.
13. Plan-limit reset parsing (epoch, relative, zoned clock, "just passed" → 2 min) and pause.
14. Process-tree kill: Job Object on Windows, process group on unix, 5 s wait.
15. Event log: state + event in one transaction, contiguous seq, `db check` finds gaps and drift.
16. Lite-board specifics: hooks never create the DB and always exit 0; untrusted text wrapped in
    `<untrusted-board-content>` with `<` escaped and size caps; inbox cursor never moves back;
    verify output capped (64 KB kept, 2000 chars stored).
