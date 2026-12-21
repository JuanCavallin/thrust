# Where `thrust` intentionally differs from the TS bundle

The expected files in `expected/` are the TS bundle's behaviour (see `SOURCE`). The Rust harness
(Task 11) compares `thrust` against them, except where a row below says the Rust output differs.
Each row names the scenario that shows the difference. Spec section 9 is the authority.

## Spec section 9 fixes

| # | Fix | TS behaviour recorded | Scenario |
|---|-----|-----------------------|----------|
| 1 | Case-insensitive scope matching on a case-insensitive filesystem | `SRC/a.ts` and `src/a.ts` do not overlap: the second claim succeeds. `thrust` refuses it with `CONFLICT: scope overlaps running task ...` when `core.ignorecase` is true (Windows, macOS). | `div-case-scope-overlap`, `div-case-scope-glob` |
| 2 | One basename rule for match and overlap (a slash-less glob means `**/<glob>`) | TS already treats these as overlapping: `a.ts` vs `src/a.ts`, `a.ts` vs `src/deep/a.ts` and `*.md` vs `docs/guide.md` all refuse the second claim with CONFLICT, so `thrust` must match these recordings. The fix only changes `matches` (the gate, new in `thrust`), which the CLI does not show. | `div-basename-overlap`, `div-basename-overlap-deep`, `div-basename-overlap-glob` |
| 3 | Verify and gate commands come from the board row; `.thrust/` is protected | No CLI-visible difference: TS also reads `verify` from the board row. The gate is new. | none |
| 4 | Real CAS on the target branch | New in `thrust` (merge queue). | none |
| 5 | Single instance per long-running operation | New in `thrust`. | none |
| 6 | Claim tokens | New in `thrust`; adds `tasks.claim_token` (v4) but no CLI text. | none |

## Other intentional differences (core and service layer)

| Difference | TS behaviour recorded | Scenario |
|---|---|---|
| SessionStart context for a repo with no open board adds one sentence telling the model to plan project-sized work on the board with the `thrust-board:board` skill before writing code. A SessionStart in a git repo with no board DB at all now sends the same line (still without creating the DB); the TS bundle said nothing. | The line ended at `modes: show, new, plan.`; with no DB the hook printed nothing. Found by running one-prompt builds with the plugin: Claude never reached for the board unprompted. | `hook-board-after-session-start`, `hook-no-open-board`, `hook-prompt-other-repo-no-board`, `hook-no-db-silent` |
| `task verify` runs the board's verify argv with billing variables stripped (`EnvPolicy::StripBilling`), so an inherited `ANTHROPIC_API_KEY` never reaches a `claude` in a verify command (plan-limit first, spec §10.4). | `runCommand` inherited the whole environment. No recorded output depends on it. | none |
| An empty creator session is stored as NULL (`created_by_session`). | `BoardService.createBoard` stored `""` when handed one; the TS CLI never did (its falsy `--session` was dropped), so CLI output is the same. | none |
| `task verify` refuses a result when the task was resubmitted or re-claimed while the command ran (claim token, review worktree or review HEAD changed): `CONFLICT: task changed during verify: it was resubmitted; verify again`. | TS compared the status only, so a review -> running -> review cycle during the run let the stale result land. | none |
| Scope `foo/` (trailing slash) matches the file `foo` as well as everything under it. | `foo/` matched nothing for the file `foo`. | none |
| A scope with a `..` segment (`a/../b`) is refused as `BAD_SCOPE`. | TS normalized it to `b`. | none |
| `**` inside a segment (`a**b`) acts as `*` (only a whole segment `**` spans directories). | Not pinned by any recording. | none |
| `board show` of a pushed board puts the server's results (titles, branches, failure causes) inside `<untrusted-board-content>`. | TS printed them in the open. | none (the reachable-server case is not recorded) |
| `thrust --version` / `-V` prints `thrust <version>` and `thrust --help` / `-h` / `help` prints the usage, all exit 0 (only as the sole argument). | `--version` and `--help` were `unknown flag` (exit 2); `help` was `unknown command`. | none |
| SessionStart context carries the generated session card (`docs/card.md`: `thrust help` topics, planner and worker rules) in place of the one-line `Rules:` sentence. | The context had `Rules: claim a task before working on it; stay inside the task writeScope; run task done when finished; never claim done without passing tests (...)`. | `cli-worktree-shares-board`, `contract-msg-read-cursor`, `contract-two-boards-messages-evidence`, `hook-board-after-session-start`, `hook-delivers-messages-once`, `hook-draft-board-context`, `hook-prompt-silent`, `hook-related-holder-skipped`, `hook-related-injected`, `hook-related-later-prompt`, `hook-related-no-hits`, `hook-related-once-per-session`, `hook-reminds-holder-stop-renews`, `hook-session-end-releases`, `hook-session-start-context`, `hook-session-start-worker`, `hook-two-boards-evidence`, `svc-open-boards-listed`, `svc-renew-without-held` |
| `board create --target <branch>` without `--mode worktree` is `INVALID: --target needs --mode worktree`. | No such flag. | none |
| `task claim --json` (and the new `task show --json`) carries `boardMode` (the board's mode) and `verify` (the board's verify argv), so an MCP client can act on a claimed task without a second `board show`. | The task JSON was the stored task row only. | `cli-context-json`, `cli-done-in-worktree-verify-from-main`, `cli-done-unrelated-repo`, `cli-end-to-end`, `cli-replan-keeps-running`, `cli-worker-sibling`, `contract-cross-board-claim`, `contract-release-retry-cancel-block`, `roles-allowed-modes`, `roles-board-context`, `roles-worker-amend-own`, `roles-worker-no-edit`, `roles-worker-own-task`, `roles-worker-vs-planner`, `svc-auto-claim-skips-conflict`, `svc-expired-lease-takeover`, `svc-start-verify-unblocks`, `cli-worktree-shares-board` |

## Scenarios compared against `expected-rust/` (Task 11)

The golden harness (`crates/thrust/tests/golden.rs`) compares these scenarios against
`expected-rust/<name>.json`, generated from `thrust`'s output after each difference below was
reviewed by eye. Every other step of these scenarios is identical to `expected/`.

| Scenario | Step | Difference and why |
|---|---|---|
| `cli-board-list-escapes` | 2 | `board list` prints `<id>  <status>` lines, then the titles inside `<untrusted-board-content>`. TS printed `<id>  <status>  <title>` with the title outside any block (escaped, but still session text in the open). The plan's global constraint puts untrusted text only inside the block. |
| `contract-board-lifecycle` | 3, 12 | The same `board list` text. |
| `roles-worker-own-task` | 11 | The same `board list` text. |
| `cli-show-remote-unreachable` | 3 | `results unavailable: connection refused` instead of Node's `fetch failed`. Transport errors are named by their io kind so the text is the same on every OS. |
| `cli-verify-missing-binary` | 8 | The verify evidence output reads `thrust: command not found: <cmd>`: the process runner (Task 10a) prefixes its own messages with `thrust: ` so they cannot be mistaken for the command's output. |
| `contract-plan-check-invalid` | 5, 9 | Plan-file read errors: serde_json's parse message (`key must be a string at line 1 column 2`) instead of V8's, and `no such file` instead of Node's `ENOENT: no such file or directory, open '<path>'`. Io errors are named by kind, the same on every OS. |
| `div-case-scope-overlap`, `div-case-scope-glob` | 6 | Spec section 9 fix 1: `SRC/a.ts` and `src/a.ts` overlap, so the second claim is refused with `CONFLICT: scope overlaps running task <t1> on board <b1>`. This applies only where git sets `core.ignorecase` (Windows, macOS); on Linux the harness compares these two against `expected/`, where TS and `thrust` agree. |

## Comparisons the harness loosens for every scenario

- **Usage text.** On an exit-2 step the message before `\nusage:` must match exactly; after it,
  `thrust` prints its own usage (`usage: thrust <command> ...`, with `board map`, `board create
  --mode/--target` added) where TS printed `usage: thrust-board ...`.
- **JSON key order.** A stdout whose every line is JSON matches when the parsed values are equal.
  Board, task, message and context JSON keep the Node field order, so they match byte for byte;
  what can differ is JSON stored as a value (`verify`, `remote`, a plan's extra fields), which
  serde_json keeps with sorted keys. The harness reports scenarios that needed this.
- **Hook scenarios** (`hook-*`, and the CLI scenarios with hook steps) all run since Task 12.
  The harness sends an object `stdin` in the scenario file's key order, as `JSON.stringify` did,
  because hooks that store raw input (TaskCreated, SendMessage) keep the sender's order.

## Implementation-defined text (compare loosely or rewrite)

These outputs come from Node or from the bundle's packaging rather than from board logic. The
harness should normalize or skip them; `thrust` is not expected to reproduce them byte for byte.

- **CLI prefix.** Hook context names the CLI as `node --no-warnings "<bundle>"`, normalized to
  `<cli>`. `thrust` names its own path (in double quotes when it holds a space or a shell
  character); the harness registers that as the `cli` literal.
- **Usage text.** `usage: thrust-board <command> ...` (every exit-2 stderr). `thrust` prints its own
  binary name. Scenarios: every `contract-usage-*`, `cli-intent-usage`, `cli-claim-needs-session`.
- **Node error messages** inside `INVALID: Cannot read <path>: ...` (JSON parse position text,
  `ENOENT: no such file or directory, open '...'`): `contract-plan-check-invalid`.
- **zod issue text** such as `title Too big: expected string to have <=200 characters` and
  `acceptance Invalid input: expected string, received undefined`: `svc-edit-breaks-schema`,
  `contract-plan-check-invalid`.
- **Network error text** `results unavailable: fetch failed` (Node's fetch):
  `cli-show-remote-unreachable`.
- **Message ids** are SQLite `AUTOINCREMENT` integers, deterministic in a fresh DB, so they are
  not normalized (`sent message 1`). `thrust` must allocate them the same way.

## Recorded TS quirks the Rust port keeps unless a task says otherwise

- `msg inbox` advances the read cursor only for a session that has a `sessions` row, which only
  hooks create: a CLI-only session sees the same messages again (`contract-msg-read-cursor`, s3).

## Not recordable from the bundle

- `runCommand` timeout (exit 124): needs a slow command that exists on every CI runner.
- The verify-output cap (2,000 chars kept in evidence): needs a portable long-output command.
- `show` with a reachable remote server: needs an HTTP server in the recorder.
- Hook failures injected through test doubles (locked DB, a throwing related lookup, git calls
  counted) and stdin read errors.
- `recordEvidence` refusing `verify` evidence: no CLI or hook path reaches it.

## Additions (memory and proposals)

New behavior with no TS counterpart; no golden scenario covers it, and the existing scenarios are
unchanged.

- `task propose` (new task, or `--update <taskId>`), `task proposals [--status ...]`,
  `task accept <proposalId>` and `task dismiss <proposalId> [<reason>]`. Workers may propose and
  list on the board of their own task; accept and dismiss are the planner's.
- `memory propose <taskId> --kind --title --body --paths`, `memory ls [--status] [--board]`,
  `memory show <id>`, `memory reject <id> [<reason>]`, `memory restore <id>`: repo memory a
  worker records and a planner reviews. MCP tools `memory_propose`, `memory_ls`, `memory_show`.
  Workers may propose on their own task and list or show; reject and restore are the planner's.
- `task claim` and `task start` print, and with `--json` carry as `memory`, the repo memory that
  applies to the task. A failure while retrieving it injects nothing and is logged to
  `board-hook.log`.
- `db check` reports `memory: N active, N quarantined, N stale, N rejected` (`memory` in
  `--json`) and warns about quarantined items older than 30 days. A warning leaves the exit code
  alone.
