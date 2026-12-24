# ADR 0002: Plan scaffold (typed interfaces.spec, needs edges, target commit before start)

Status: accepted (2026-12-17). Amends the design spec's v1 non-goal "scaffolds"
(section 1, Non-goals).

## Context

On a worktree board, a task that consumes a contract depends on the task that produces it, so
every consumer waits for the producer to land through the merge queue. Most of these waits are
only for the code to compile against a signature, not for its behavior. The edges stretch the
critical path, and the tasks that do run in parallel all add the same wiring (a `mod` line, a
stub, a test file) and then collide on it in the merge queue.

The spec listed scaffolds as a v1 non-goal ("stays in the lab until a measurement says the
product needs it"). The planner already carries the data a scaffold needs: `interfaces.spec`
entries (`kind` fn, type, trait, cliCommand or httpRoute, `name`, `at`, `sig`, `fields`,
`implementer`) and `interfaces.needs` per consume (`compile` or `behavior`, default `compile`).

## Options

1. **Keep the non-goal.** Consumers keep waiting on producers; wiring collisions stay.
2. **Wave-0 wiring task.** A normal board task writes the stubs first. It still passes through
   the merge queue, still serializes the board behind it, and is itself a merge risk.
3. **Scaffold commit before start.** Before `board start`, thrust generates the contract items,
   one `todo!` stub per implementer, `mod` lines and ignored placeholder tests from
   `interfaces.spec`, builds them, and commits them straight onto the board's target. Consumers
   that only need `compile` drop their dependency edge.

## Decision

Option 3, **off by default** (a board opts in through the scaffold setting; without it nothing
changes):

- Typed spec: only `interfaces.spec` entries generate code. Spec lints (`SPEC_INVALID`,
  `SPEC_INCOMPLETE`, `SPEC_UNOWNED`, `STUB_MULTI_OWNER`, `STUB_UNOWNED`,
  `CONTRACT_UNIMPLEMENTED`, `SCAFFOLD_TOO_BIG`, `FOUNDATION_CHAIN`) must pass first.
- Needs edges: a plan keeps the edge of every consume. Once the scaffold is on the target, the
  board drops the edge of a `needs: compile` consume that a stub of the dependency covers, on tasks
  not yet claimed; `needs: behavior` keeps the edge, and its producer must have a test. A plan
  repair cannot do this: it runs before anyone knows whether the scaffold is on or will land.
- Generation is pure and append-only: create and append ops, never a whole-file write to an
  existing file, never Cargo.toml dependencies, idempotent (applying twice equals once). Stubs
  carry `todo!("thrust-scaffold:<key>")`; placeholder tests carry
  `#[ignore = "thrust-scaffold:<key>:<criterion>"]`.
- **Target commit outside the merge queue.** The scaffold is built in a temporary detached
  worktree at the target tip, checked (the board's `check`, else `cargo check --all-targets`)
  and linted (clippy `-D warnings` on affected crates), then committed as
  `chore(scaffold): <board>` with a `Thrust-Scaffold: <board> <plan-hash>` trailer. The target
  ref advances by compare-and-swap before `board start`. This is the one commit thrust lands on a
  target without the merge queue; it is allowed because no task has started, the commit is
  checked first, and the trailer makes it findable and revertable. A rerun with the same plan
  hash is a no-op.
- Any failure (check red, unreachable file `SCAFFOLD_ORPHAN`, a moved target) removes the
  worktree, records `scaffold.failed` with the stage and output tail, and the board starts
  without a scaffold.
- Workers: `task done` refuses while the task's own scaffold markers remain; files a scaffold
  froze are denied to other tasks with a pointer to `scope_request`.

## Consequences

- Critical path: compile-only consumers start in wave 0 next to their producers.
- Consumers code against stubs that panic until the implementer lands; their own tests must not
  depend on that behavior (else `needs: behavior`).
- A scaffold commit lands on the target with no task review. Mitigations: off by default, the
  check and clippy gate, the trailer, and the CAS that refuses a moved target.
- Rust only at first; other kinds (cliCommand, httpRoute) are checked but not generated.
- **Kill criteria.** The outcome fingerprint records scaffold on or off. Measured with the paired
  method in `docs/measurement.md`, the scaffold must cut the critical path by 20% or more with
  no rise in the merge-gate red rate. If it misses either after the measurement, it is removed
  and the non-goal is restored.

## 2026-12-24: Go

The scaffold also generates Go, chosen per entry by the `at` file (`.rs` or `.go`), so "Rust only
at first" above no longer holds. The decision is otherwise unchanged; where Go differs:

- The module is that of the nearest `go.mod`. A package is a directory, so a name any of its files
  declares is not declared again. An append to an existing file puts its `import` lines below the
  package clause; `go.mod` is never edited.
- Stubs are `panic("not implemented: <key>") // thrust-scaffold`; placeholders are tests with
  `t.Skip("thrust-scaffold:<key>:<criterion>")` in `<key>_scaffold_test.go`.
- The check is the board's, else `go build ./...`, then `go vet ./...`, per touched module.
- There is no `mod` wiring, so no orphan check.
