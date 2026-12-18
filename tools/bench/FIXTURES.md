# Bench fixtures, schema v2

A fixture is one piece of work that an arm (a thrust board, one native session, a context policy)
does from scratch and that hidden tests score afterwards. `cargo xtask eval` reads these fixtures
as a corpus; `bench.mjs` runs one of them ad hoc. `node tools/bench/check.mjs` validates them
without a model.

## Layout

```
tools/bench/fixtures/<name>/
  fixture.json   metadata (below)
  plan.json      the board: tasks, scopes, dependencies, estimates (the plan format)
  request.md     the same work as one prompt, for a single session
  repo/          the starting tree
  hidden/        acceptance tests, copied into <hiddenDest> after the arm stops
  solution/      a reference solution: files laid over repo/
```

Names start with the kind's prefix: `board-*`, `single-*`, `edge-*`, `trap-*`, `long-*`.
Fixtures are small: no vendored dependencies, no generated or minified code, standard library
only (Python, Rust without crates, Node built-ins).

## fixture.json

| Field | Meaning |
|---|---|
| `schema` | `2`. A file without it is v1 (legacy): check.mjs reports it and does not run it. |
| `kind` | `clear-board`, `clear-single`, `boundary`, `trap` or `long`. |
| `expectedRoute` | `single` or `board`: the arm a correct router picks. `clear-board` must say `board`, `clear-single` must say `single`. |
| `tolerance` | Boundary fixtures only, required: the regret within which a route counts as correct (`0.1` = within 10% of the best arm's wall time). |
| `trap` | Trap fixtures only, required: what goes wrong for an arm that trusts the plan. |
| `strata` | The numbers the corpus is stratified on (below). |
| `hiddenCount` | Hidden tests the hidden command runs; equals `f2p + p2p`. |
| `own` | The fixture's own test command (argv). Must pass on repo + solution. |
| `hidden` | The hidden test command (argv), run after `hidden/` is copied into `hiddenDest`. |
| `hiddenDest` | Where `hidden/` goes, relative to the repo. Default `tests`. |
| `parse` | How to read per-test results: `junit` (pytest with `--junitxml=hidden-junit.xml`), `cargo` (`cargo test` without `-q`, so each test prints a line) or `tap` (`node --test --test-reporter=tap`). |
| `caps` | `maxWallSec` and `maxCostUsd`: per-arm limits; a run past either stops and scores as not landed. |
| `criteria` | Optional, at least 8 for `long`: `[{ "id", "text", "hidden" }]`, where `hidden` is a substring of the test ids that back that criterion (a junit id is `classname::name`). Each criterion has its own tests, so the unmet ones can be computed after a stop. |
| `expectedTurns` | `long` only, at least 100: the agent turns a single session needs. |
| `checkEnv` | Optional environment for check.mjs only (for example to shorten a deliberately slow build). |
| `checkTimeoutSec` | Optional per-command timeout for check.mjs. Default 300. |

### strata

| Field | Meaning | Checked against |
|---|---|---|
| `waveWidth` | Most tasks in one wave (tasks at the same dependency depth). | plan.json, exact |
| `criticalPathShare` | Longest dependency path over total work, on the estimate modes, as `thrust plan route` measures it. | plan.json, within 0.02 |
| `estTotalMin` | Sum of the estimate modes, in minutes. | plan.json, within 0.5 |
| `coupling` | 0 to 100: how much the tasks' scopes touch the same code, the scale of `thrust plan route`'s scope coupling (which it learns from git history, so a fresh fixture repo states it here). | declared |
| `files` | Files in `solution/`. | solution/, exact |
| `loc` | Lines the solution adds or changes over repo/ (non-blank, a line multiset diff). | solution/, within 10% or 5 lines |
| `f2p` | Hidden tests that fail on the untouched repo and pass on the solution (SWE-bench FAIL_TO_PASS). Must be at least 1. | the no-op and oracle runs |
| `p2p` | Hidden tests that pass on both (PASS_TO_PASS): regressions an arm must not cause. | the no-op run |

## What check.mjs checks

For each fixture, in a temp dir, with no network and no model:

1. The metadata is complete and consistent (the tables above), and agrees with plan.json and
   solution/.
2. **No-op**: repo/ untouched, hidden tests copied in, hidden command run. It must exit non-zero
   with at least `f2p` tests failing, and when any tests ran, exactly `p2p` passing.
3. **Oracle**: repo/ with solution/ laid over it. The own command passes; then the hidden tests
   are copied in from the pristine hidden/ (over anything the solution wrote) and every one of
   `hiddenCount` passes.
4. Each criterion matches at least one hidden test, and the no-op fails at least one of them.

A fixture whose toolchain is missing (python with pytest, cargo) is skipped with the reason;
`--strict` fails it instead. Each failure line names the fixture and the reason; the exit code is
1 when any fixture failed.

```
node tools/bench/check.mjs [--fixture <name>]... [--jobs N] [--strict] [--json] [--keep]
```

`--root <dir>` checks another fixtures directory; `--keep` leaves the temp dirs for a look.
`crates/thrust/tests/bench_fixtures.rs` runs it over the repo's fixtures in `cargo test`.

## Kinds

- **clear-board**: wide disjoint waves, little coupling, a low critical-path share: a board wins.
- **clear-single**: a serial chain, tiny tasks, one or two tasks: one session wins.
- **boundary**: one number sits near a route threshold (critical-path share 0.7, gain 15%,
  coupling 60, the spin-up floor). Either answer within `tolerance` of the best arm is correct.
- **trap**: the plan misleads (an undeclared shared file, estimates half the real work, a wide
  fan-in, a slow build): it tests what the run does when the plan is wrong.
- **long**: one task long enough (over 100 turns) to show context effects, for comparing
  restart and compaction policies; its criteria give partial credit after a stop.

## Sources

terminal-bench's task check (the oracle must pass, the no-op must fail), SWE-bench FAIL_TO_PASS
and PASS_TO_PASS (an empty FAIL_TO_PASS is an error), the aider benchmark (tests recopied from
pristine before grading). See also [README.md](README.md) and
[docs/measurement.md](../../docs/measurement.md).
