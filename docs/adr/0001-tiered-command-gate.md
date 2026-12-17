# ADR 0001: Tiered command gate (check-and-revert inside a disposable worktree)

Status: accepted (2026-12-17)

## Context

The PreToolUse gate classified shell commands and treated anything it could not resolve as
`unknown`; in headless sessions "Unknown is never a pass", so every `unknown` was denied.
Bench part C showed headless workers losing many turns to these denials on harmless commands,
and the refusals logged on tuning board 1 were dominated by unclassified but in-scope commands
(build helpers, formatters, generators). Workers retried, rephrased, or gave up.

## Options

1. **Keep denying** `unknown`. Safe, but the refusal cost stays and workers route around it.
2. **Ask a person.** Headless runs have nobody to ask; it stalls the board.
3. **T1: declared commands only.** Allow commands the task or repo declares. Helps, but every
   new tool needs a declaration and the long tail stays denied.
4. **T2: check-and-revert.** Run the command inside the task's disposable worktree, then audit
   the resulting changes and revert anything outside the allowed paths.

## Decision

Adopt tiers T0-T4 as in plan item 108:

- T0 read-only classified commands: allow.
- T1 declared commands (verify/gate commands from the board row): allow.
- T2 check-and-revert: only for sessions holding a task on a **worktree** board. The command
  runs in the disposable worktree; afterwards changes are audited **only against the task
  writeScope plus scratch**, never against a sub-scope, and out-of-scope changes are reverted
  and reported.
- T3 shared-mode or non-holder `unknown`: no opinion interactively, deny headless.
- T4 protected paths and hard denials: always deny.

## Consequences

- Hook cost: T2 adds a snapshot before and an audit after the command; this must stay within
  the PreToolUse p95 budget for the pre-check, with the audit in PostToolUse.
- Revert limits: only files in the worktree can be reverted. Writes outside it (home dir,
  network, other processes) are not undone; the gate is still not a sandbox (spec section 6).
- Switches: `gate.contained` disables T2 (back to deny), `gate.interactive` controls whether
  interactive sessions use the tiers or the normal permission flow.
- CLAUDE.md's rule holds: the headless gate denies on anything but an explicit allow. A T2
  pass is that explicit allow; nothing else changes.
