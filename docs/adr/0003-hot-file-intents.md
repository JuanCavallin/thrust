# ADR 0003: Hot-file intents and the contract-change classifier

Status: proposed (2026-12-17), for a later board. Builds on ADR 0002 (plan scaffold).

## Context

Hot files (spec section 6: manifests, lockfiles, module roots, route tables) are writable only
when a task's scope names them literally. Concurrent tasks that each need one line in the same
hot file (a `mod` line, a dependency, a route, a `pub use`) must then be serialized, or one of
them fails the merge gate on a textual conflict even though the edits commute. The scaffold
(ADR 0002) removes the lines it can predict before start, but not the ones a worker finds it
needs while working.

A second gap: once the scaffold has fixed a contract, a worker may still need to change it.
Some changes keep every consumer compiling; others break them. Today nothing tells the two
apart, so either every change is refused or every change is a surprise in the merge gate.

## Options

1. **Status quo.** Literal scope grants and serialization on hot files; contract changes found
   in the merge gate.
2. **Widen scopes to hot files.** Fewer refusals, more conflicts; loses the reason hot files
   exist.
3. **Typed intents.** A worker declares what it needs (not a diff), and thrust applies the
   intent to the hot file itself at merge time, where commuting edits combine cleanly. Contract
   edits go through a classifier that decides additive or breaking.

## Decision

Option 3, recorded now and built on a later board:

- Intents, each a structured record on the task, never free text written into the file:
  - `add_module { parent, name, visibility }`: a `mod` line after the parent's last one.
  - `add_dependency { manifest, name, version, features }`: one dependency entry; the merge
    step refreshes the lockfile. Spec section 3's dependency list still applies.
  - `register_route { table, method, path, handler }`: one entry in a route or command table.
  - `export_symbol { module, name }`: one `pub use` (or the language's re-export).
- Intents are applied in the merge queue in a fixed order, with the same append-only and
  idempotent rules as scaffold ops (applying twice equals once). Two intents that cannot both
  hold (same module name, a dependency at two versions) fail the later task with a typed
  conflict, not a text conflict.
- The classifier compares a contract item before and after a task:
  - **additive**: a new item, a new optional field, a new variant of a non-exhaustive enum, a
    new defaulted parameter in a language that has them. Allowed; consumers are told.
  - **breaking**: a removed or renamed item, a changed signature or field type, a new required
    field, a new variant of an exhaustive enum. Refused for the task; the worker files a
    scope request or the planner replans the consumers.
  - Anything the classifier cannot decide counts as breaking.

## Consequences

- Fewer hot-file serializations and literal grants; the gate's hot-file rule stays as it is
  for direct writes.
- The merge queue gains an apply step, which must be as reviewable as the scaffold commit
  (stable order, one line per intent, recorded on the merge item).
- The classifier is per language and starts with Rust; other languages count every change as
  breaking until they have one.
- Not built yet. The board that builds it needs a measurement first: how often concurrent tasks
  wait on a hot file, and how often the merge gate turns red on a contract change.
