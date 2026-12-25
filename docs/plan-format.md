# Plan format

The plan file format the board plugin teaches. `cargo xtask sync-skills` copies the block below
into `plugins/thrust-board/skills/plan/SKILL.md` (installed plugins only carry their own
directory, so it cannot be a link); `cargo xtask sync-skills --check` and `cargo test --workspace`
fail when the skill's copy differs. Edit it here. The block is the short form a planner loads
every time; the sections after it are the full reference (`thrust plan prompt` prints the
sections and rules a plan needs, and `plan lint` names each problem). The schema comes from
`thrust-core`'s `parse_plan_file` and plan check (`crates/thrust-core/src/plan.rs`), the lint
codes from `crates/thrust-core/src/planlint.rs`.

<!-- plan-format:begin -->
<!-- Generated from docs/plan-format.md by `cargo xtask sync-skills`: edit that file, not this block. -->

A plan file is a JSON object; only `tasks` (at most 32) is required. Top level: `request` (the
goal and what is true when done), `verify` (argv, e.g. `["cargo", "test"]`), optional `check`
(a fast argv the merge gate runs first), `requirements` (`{ "id", "text" }` in EARS form, each in
some task's `covers`), `constraints` (rules for every task; `review:` entries are the 3 to 5
riskiest edge cases, each naming its criterion) and `decisions` (`{ "id", "question",
"options", "default", "touches", "reversible", "blocks" }`; plan with the default).

Each task: `key`, `title`, `acceptance` (checkable from tests and git), `writeScope` (narrow
globs; concurrent tasks disjoint), `dependsOnKeys`, `workflowId` (`default` unless the board has
several workstreams), `criteria` (`{ "id", "text", "test" }`,
each test a runnable command inside the task's scope), `covers`, `interfaces` (`{ "consumes",
"produces", "spec", "needs" }`, exact signatures; contract writers run first), `estimate` (`{
"low", "mode", "high" }` minutes; mode 5 to 120 and within the session cap, total under 8 hours),
`tier`, and optional `effort`, `skills`, `agent`, `expand` (`{ "mode": "deferred" }` only when
the breakdown waits on unlanded work).

**Scaffold**: shared items go in `interfaces.spec` (`kind`, `name`, `at`, `sig`,
`implementer`); the scaffold stubs them and, once landed, frees their `needs: compile` consumers from the
dependency (list it anyway). Write every type in `sig` by its full path. Its lints (`SPEC_*`, `STUB_*`) must pass.

**Tier rule**: `frontier` for contracts, new design and cross-crate work; `cheap` for tasks that
only add tests, docs or wiring; `standard` otherwise (`local` only when settings map one).
Tests belong in the task that changes the code, not in a tests-only step after it.

Run `plan check` until ok and `plan lint` until it has no errors; fix what they list. Lint codes
and every field in full: `docs/plan-format.md`.

<!-- plan-format:end -->

## Top-level fields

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

## Task fields

- `key`: short unique id; other tasks name it in `dependsOnKeys`.
- `title` and `acceptance`: what done means, checkable from evidence (tests, git), not from what
  an agent says.
- `writeScope`: narrow forward-slash globs. Tasks that can run at the same time need disjoint
  scopes; overlapping scopes need a dependency path between them, or the plan check reports
  `SCOPE_CONFLICT`. `plan prompt --allow-overlap` and `plan repair --allow-overlap` drop that
  order for worktree boards, where the merge step combines edits to the same file.
- `dependsOnKeys`: keys this task waits for. No cycles.
- `workflowId` (required; `plan repair` fills in `default`): the workstream the task belongs to;
  `default` unless the board has several.
- `criteria`: structured acceptance, `[{ "id", "text", "test" }]`, where `test` is the command or
  test file that proves it (`null` with `"manual": true` only when no command can check it). An
  edit that changes `acceptance` drops the criteria unless the same edit sets them.
- `covers`: the requirement ids the task meets.
- `interfaces`: `{ "consumes": [...], "produces": [...], "spec": [...], "needs": {...} }`, exact
  signatures. A task that writes a shared contract (type, schema, command shape, file format)
  runs first and lists its signatures in `produces`; consumers copy them verbatim into
  `consumes`.
  - `spec` (at most 50): the shared items as data, `{ "kind", "name", "at", "sig", "fields",
    "implementer" }`. `kind` is `fn`, `type`, `trait`, `cliCommand` or `httpRoute`; `at` is the
    repo file the item lives in (a `.rs` or `.go` path inside the implementer's scope); `sig` the
    exact `pub` signature (Go: see below); `fields` (`{ "name", "ty" }`) a struct's fields; `implementer` the key of
    the task that fills it in. With the scaffold on, `plan apply` writes each item (a `todo!`
    stub for a fn), its `mod` lines and ignored placeholder tests for the criteria, checks them
    and commits them on the target before the board starts. Rust and Go; other kinds are checked,
    not generated. The language is that of the `at` file, so one plan may mix them.
  - A Go entry's `sig` is one `func` head (with its receiver for a method) or one `type`
    declaration, without body or comments; `name` is the Go name (`Get` or `Store.Get`).
    `type X struct` takes its members from `fields`; write an interface in full
    (`type X interface { ... }`). The module is that of the nearest `go.mod`. A fn becomes
    `panic("not implemented: <implementer>")`; `import` lines are added for the packages the
    signature names. A name the package already declares is not repeated. A criterion test of
    the form `[cd <dir> &&] go test [-C <dir>] [./pkg] -run <TestName>` gets a `t.Skip`
    placeholder in `<pkg>/<task key>_scaffold_test.go`. The check is the board's, else
    `go build ./...`, then `go vet ./...`, in each touched module.
  - `needs`: consume signature -> `compile` (the default) or `behavior`. A `compile` consume
    codes against the stub. Keep its dependency in the plan all the same: once the scaffold has
    landed, the board drops it when the dependency owns a Rust or Go stub of what is consumed (a
    `type`, a `trait`, or a `fn` with `sig` and `implementer`). With the scaffold off, failed, or
    without such a stub, the edge stays. `plan repair` adds a missing one when one task produces
    the signature. A consume whose tests run
    the producer's code is `behavior`, keeps the edge, and its producer must have a test.
- `estimate`: `{ "low", "mode", "high" }` in minutes of agent work, `0 <= low <= mode <= high`.
  `plan route` uses these, else the repo's history.
- `tier`: `local`, `cheap`, `standard` or `frontier`; `.thrust/settings.json` `tiers` maps each
  to a model (see the tier rule below).
- `effort` (`low`, `medium`, `high`, `xhigh`, `max`) reaches the worker's session as `--effort`:
  set `low` on a small task its interfaces and tests pin down (one module and its tests), and
  leave it out for design, debugging or cross-cutting work. On the three `tools/bench` boards
  (Python and Rust), `low` kept every hidden test and cut wall time and cost by about a quarter.
- `expand`: `{ "mode": "deferred", "reason": "..." }`, only for a large node whose breakdown
  depends on work that has not landed. Its holder submits the children with `plan subplan` once
  its dependencies land. Plan everything else now.

`skills`, `designRefs`, `agent`, `subagents` and `treatment` are also accepted on a task and
carried verbatim.

## The tier rule

Pick the cheapest tier that can do the task without guessing:

- `frontier`: a task that writes a contract other tasks consume, designs something new (a format,
  an algorithm, an architecture), or changes code across crates or packages.
- `cheap`: a task that only adds tests, docs or wiring (registering a module, a flag, a route)
  against interfaces another task already fixed.
- `standard`: everything else.
- `local`: only when `.thrust/settings.json` `tiers` maps it to a model.

The board's own fix tasks keep the tier of the task they fix. When its tests failed at the merge
gate, the fix gets the next tier up, once: a second fix gets no higher one.

A task without a tier is lint `TIER_MISSING` (a warning: the runner then picks the default model).

## Lint codes

`plan lint` reports each problem with its code, severity and the task keys involved; it exits 1
on an error. `plan check` reports `SCOPE_CONFLICT` and schema problems first.

| Code | When |
| --- | --- |
| `NO_CRITERIA` | A task has no criteria. |
| `CRITERION_WITHOUT_TEST` | A criterion has no runnable test (and is not `manual`). |
| `CRITERION_TEST_OUT_OF_SCOPE` | A criterion's test file (or the file its `--test NAME` resolves to) is outside its task's write scope: the worker could not fix it. |
| `CONTRACTS_NOT_FIRST` | A task consumes a contract that a later or concurrent task produces. |
| `INTERFACE_MISMATCH` | A `consumes` entry differs from the producer's `produces` signature. |
| `MISSING_INTERFACES` | A task with dependencies lists no `interfaces`. |
| `CONSUME_UNPRODUCED` | A consumed interface no task produces or specifies. |
| `SPEC_INCOMPLETE`, `SPEC_UNOWNED` | An `interfaces.spec` entry lacks a signature, location or implementer, or its file is in no task's scope. |
| `BEHAVIOR_UNTESTED` | A `behavior` consume whose producer has no test. |
| `SPEC_INVALID` | An `interfaces.spec` entry with a bad name, a signature that does not parse, a fn or route without exactly one implementer, or an `at` outside the repo or not a `.rs` or `.go` source file. |
| `CONTRACT_UNIMPLEMENTED` | A spec entry whose implementer is not a task of the plan. |
| `STUB_MULTI_OWNER`, `STUB_UNOWNED` | A stub's `at` file is in several tasks' scopes, or outside its implementer's scope. |
| `FROZEN_FILE_IN_SCOPE` | A scope writes a file the landed scaffold froze (contract items no task owns). |
| `SCAFFOLD_TOO_BIG` | A wave-0 wiring task over 8 scope entries or 6 criteria in scaffold mode. |
| `FOUNDATION_CHAIN` | One-task waves in a row, each depending on the last, in scaffold mode: fold them or mark the consumes `needs: compile`. |
| `HIGH_FANOUT_HELPER` | A task that 3 or more tasks, and 60% of the plan, depend on directly: specify what they use in `spec`. |
| `BEHAVIOR_DEP_MISSING` | A consumer's criterion calls a producer's stub but its consume is not `needs: behavior`. |
| `LEARNED_PAIR` | warn: a scope has a path that past scope misses or git co-change paired with another (`.thrust/learned.json`, refreshed by `plan lint --write`), and lacks that one. |
| `WORKER_PROTECTED` | warn: a scope names a file Claude Code refuses to let a background worker edit (`SKILL.md`, `.claude/`, `.vscode/`, `.cargo/`, `.mcp.json`, `.npmrc` and the like). Leave it out of the task and make that edit in an interactive session. |
| `HOT_FILE`, `COUPLED_SCOPES` | Concurrent tasks touch a hotspot, or files that change together. |
| `FILE_NEAR_LIMIT`, `FILE_TOO_LARGE` | warn: a scope names a file at 80% or more of `fileLines` in `.thrust/structure.json` (or over it) but not its sibling directory (`foo/**` for `foo.rs`). Needs the architecture map. |
| `MISPLACED_FILE` | A new file in no area of `.thrust/structure.json`: an error in `block` mode, else a warn. Needs the architecture map. |
| `SCOPE_MISS` | A new Rust file whose declaring module file (`mod.rs`, `lib.rs`, `main.rs` or `<dir>.rs`) no task writes. |
| `UNREACHABLE_FILE` | A new Rust file no declared module reaches. |
| `UNOWNED_TESTS` | An in-scope source file's linked tests are in no task's scope. |
| `STANDALONE_TESTS_STEP` | A tests-only task with a single dependency: fold it into that dependency. |
| `TIER_MISSING` | A task has no `tier`. |
| `UNCOVERED`, `ORPHAN` | A requirement no task covers, or a task that covers none. |
| `TOO_SMALL`, `TOO_LARGE` | An estimate mode under 5 minutes (merge it) or over 120 (split it). |
| `OVER_BUDGET` | The plan's total is over 8 hours. |
| `ESTIMATE_GAP` | An estimate far from the repo's history for similar work. |

`plan route` also prints optimizer suggestions: `merge`, `split`, `toWave0`, `serialize` and
`fusePar` (run two independent short tasks as one task: one session, one merge). Apply the ones
you agree with and route again.
