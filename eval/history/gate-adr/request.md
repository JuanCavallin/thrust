# ADR: check-and-revert inside a disposable worktree replaces "Unknown is never a pass"

docs/adr/0001-tiered-command-gate.md records context (bench part C and tuning board 1 refusals), the options (keep denying, ask a person, T1 declared commands only, T2 check-and-revert), the decision (T0-T4 as in plan item 108, T2 only for task holders on worktree boards, audit only against the task writeScope plus scratch, never sub-scope) and consequences (hook cost, revert limits, `gate.contained` and `gate.interactive` switches, CLAUDE.md's explicit-allow rule still holds). Spec sections 6 and 10.3 of docs/superpowers/specs/2026-12-14-thrust-board-rust-design.md state the new rule and link the ADR. A test checks the ADR and the spec reference exist.

Write scope: `docs/adr/**`, `docs/superpowers/specs/2026-12-14-thrust-board-rust-design.md`, `crates/thrust/tests/docs_adr.rs`.

Criteria:

- C1: THE SYSTEM SHALL keep an ADR naming check-and-revert inside a disposable worktree, linked from spec sections 6 and 10.3 (`cargo test -p thrust-board --test docs_adr`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
