# Where `tide` intentionally differs from the TS bundle

The expected files in `expected/` are the TS bundle's behaviour (see `SOURCE`). The Rust harness
(Task 11) compares `tide` against them, except where a row below says the Rust output differs.
Each row names the scenario that shows the difference. Spec section 9 is the authority.

## Spec section 9 fixes

| # | Fix | TS behaviour recorded | Scenario |
|---|-----|-----------------------|----------|
| 1 | Case-insensitive scope matching on a case-insensitive filesystem | `SRC/a.ts` and `src/a.ts` do not overlap: the second claim succeeds. `tide` refuses it with `CONFLICT: scope overlaps running task ...` when `core.ignorecase` is true (Windows, macOS). | `div-case-scope-overlap`, `div-case-scope-glob` |
| 2 | One basename rule for match and overlap (a slash-less glob means `**/<glob>`) | TS already treats these as overlapping: `a.ts` vs `src/a.ts`, `a.ts` vs `src/deep/a.ts` and `*.md` vs `docs/guide.md` all refuse the second claim with CONFLICT, so `tide` must match these recordings. The fix only changes `matches` (the gate, new in `tide`), which the CLI does not show. | `div-basename-overlap`, `div-basename-overlap-deep`, `div-basename-overlap-glob` |
| 3 | Verify and gate commands come from the board row; `.tide/` is protected | No CLI-visible difference: TS also reads `verify` from the board row. The gate is new. | none |
| 4 | Real CAS on the target branch | New in `tide` (merge queue). | none |
| 5 | Single instance per long-running operation | New in `tide`. | none |
| 6 | Claim tokens | New in `tide`; adds `tasks.claim_token` (v4) but no CLI text. | none |

## Other intentional differences (service layer, Tasks 8-10)

| Difference | TS behaviour recorded | Scenario |
|---|---|---|
| `task verify` runs the board's verify argv with billing variables stripped (`EnvPolicy::StripBilling`), so an inherited `ANTHROPIC_API_KEY` never reaches a `claude` in a verify command (plan-limit first, spec §10.4). | `runCommand` inherited the whole environment. No recorded output depends on it. | none |
| An empty creator session is stored as NULL (`created_by_session`). | `BoardService.createBoard` stored `""` when handed one; the TS CLI never did (its falsy `--session` was dropped), so CLI output is the same. | none |
| `task verify` refuses a result when the task was resubmitted or re-claimed while the command ran (claim token, review worktree or review HEAD changed): `CONFLICT: task changed during verify: it was resubmitted; verify again`. | TS compared the status only, so a review -> running -> review cycle during the run let the stale result land. | none |

## Implementation-defined text (compare loosely or rewrite)

These outputs come from Node or from the bundle's packaging rather than from board logic. The
harness should normalize or skip them; `tide` is not expected to reproduce them byte for byte.

- **CLI prefix.** Hook context names the CLI as `node --no-warnings "<bundle>"`, normalized to
  `<cli>`. The harness registers `tide`'s own prefix as the `cli` literal.
- **Usage text.** `usage: tide-board <command> ...` (every exit-2 stderr). `tide` prints its own
  binary name. Scenarios: every `contract-usage-*`, `cli-intent-usage`, `cli-claim-needs-session`.
- **Node error messages** inside `INVALID: Cannot read <path>: ...` (JSON parse position text,
  `ENOENT: no such file or directory, open '...'`): `contract-plan-check-invalid`.
- **zod issue text** such as `title Too big: expected string to have <=200 characters` and
  `acceptance Invalid input: expected string, received undefined`: `svc-edit-breaks-schema`,
  `contract-plan-check-invalid`.
- **Network error text** `results unavailable: fetch failed` (Node's fetch):
  `cli-show-remote-unreachable`.
- **Message ids** are SQLite `AUTOINCREMENT` integers, deterministic in a fresh DB, so they are
  not normalized (`sent message 1`). `tide` must allocate them the same way.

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
