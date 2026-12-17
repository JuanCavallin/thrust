# Plan format

The plan file format the board plugin teaches. `cargo xtask sync-skills` copies the block below
into `plugins/thrust-board/skills/plan/SKILL.md` (installed plugins only carry their own
directory, so it cannot be a link); `cargo xtask sync-skills --check` and `cargo test --workspace`
fail when the skill's copy differs. Edit it here. The schema comes from `thrust-core`'s
`parse_plan_file` and plan check (`crates/thrust-core/src/plan.rs`), the lint codes from
`crates/thrust-core/src/planlint.rs`.

<!-- plan-format:begin -->
<!-- Generated from docs/plan-format.md by `cargo xtask sync-skills`: edit that file, not this block. -->

A plan file is a JSON object; only `tasks` is required (a bare task array also parses):

- `request`: the goal in one paragraph and what is true when it is done.
- `verify`: the board's verify command as an argv array, e.g. `["cargo", "test"]`.
- `check` (optional): a fast argv the merge gate runs before `verify`, e.g. `["cargo", "check"]`.
  A non-empty array of non-empty strings; `board create` stores it on the board.
- `requirements` (at most 100): `[{ "id": "R1", "text": "WHEN <trigger> THE SYSTEM SHALL
  <response>" }]`, in EARS form. With requirements present, every requirement is in some task's
  `covers` (else lint `UNCOVERED`) and every task covers one (else `ORPHAN`).
- `constraints` (at most 50 strings): rules every task obeys. Entries starting `review:` are the
  review focus: the 3 to 5 riskiest edge cases, each naming the criterion that tests it. There is
  no separate review field.
- `decisions` (at most 50): open choices, `[{ "id", "question", "options", "default", "touches",
  "reversible", "blocks" }]`. `options` has 1 to 20 entries; `default` is the option the plan
  uses; `touches` lists repo paths the choice affects; `reversible: false` marks a one-way door;
  `blocks` lists task keys that wait on it. Plan with the default.
- `tasks`: at most 32, each a `PlannedTaskInput`.

Each task:

- `key`: short unique id; other tasks name it in `dependsOnKeys`.
- `title` and `acceptance`: what done means, checkable from evidence (tests, git), not from what
  an agent says.
- `writeScope`: narrow forward-slash globs. Tasks that can run at the same time need disjoint
  scopes; overlapping scopes need a dependency path between them, or the plan check reports
  `SCOPE_CONFLICT`.
- `dependsOnKeys`: keys this task waits for. No cycles.
- `workflowId` (required; `plan repair` fills in `default`): the workstream the task belongs to;
  `default` unless the board has several.
- `criteria`: structured acceptance, `[{ "id", "text", "test" }]`, where `test` is the command or
  test file that proves it (`null` with `"manual": true` only when no command can check it). Give
  each task at least one runnable test (lint `NO_CRITERIA`, `CRITERION_WITHOUT_TEST`). An edit
  that changes `acceptance` drops the criteria unless the same edit sets them.
- `covers`: the requirement ids the task meets.
- `interfaces`: `{ "consumes": [...], "produces": [...] }`, exact signatures. A task that writes
  a shared contract (type, schema, command shape, file format) runs first and lists its
  signatures in `produces`; consumers copy them verbatim into `consumes` and depend on it (lint
  `CONTRACTS_NOT_FIRST`, `INTERFACE_MISMATCH`; a task with dependencies and no `interfaces` is
  `MISSING_INTERFACES`).
- `estimate`: `{ "low", "mode", "high" }` in minutes of agent work, `0 <= low <= mode <= high`.
  A mode under 5 is `TOO_SMALL` (merge it), over 120 `TOO_LARGE` (split it); the plan's total
  stays under 8 hours (`OVER_BUDGET`). `plan route` uses these, else the repo's history.
- `expand`: `{ "mode": "deferred", "reason": "..." }`, only for a large node whose breakdown
  depends on work that has not landed. Its holder submits the children with `plan subplan` once
  its dependencies land. Plan everything else now.

`tier`, `effort`, `skills`, `designRefs`, `agent`, `subagents` and `treatment` are also accepted
on a task and carried verbatim. `effort` (`low`, `medium`, `high`, `xhigh`, `max`) reaches the
worker's session as `--effort`: set `low` on a small task its interfaces and tests pin down (one
module and its tests), and leave it out for design, debugging or cross-cutting work. On the three
`tools/bench` boards (Python and Rust), `low` kept every hidden test and cut wall time and cost
by about a quarter. Run `plan check` until it reports ok and `plan lint` until it has
no errors before applying a plan; fix every problem they list.

<!-- plan-format:end -->
