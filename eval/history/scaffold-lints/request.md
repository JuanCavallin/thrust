# Scaffold lints and repairs

Lint rules: SPEC_INVALID, CONTRACT_UNIMPLEMENTED, STUB_MULTI_OWNER, STUB_UNOWNED (`at` outside the implementer's scope), FROZEN_FILE_IN_SCOPE, SCAFFOLD_TOO_BIG (wave-0 wiring task over 8 scope entries or 6 criteria), FOUNDATION_CHAIN (any serial wave in scaffold mode) as errors; HIGH_FANOUT_HELPER (3+ dependents and 60%+ of tasks) and BEHAVIOR_DEP_MISSING as warnings. Repairs: fill a missing `at` from the first concrete .rs scope entry, fold a foundation chain when the caps hold, fold a tests-only task into its single dependency, and drop the dependency edge for a `needs: compile` consume.

Write scope: `crates/thrust-core/src/planlint.rs`, `crates/thrust-core/src/repair.rs`, `crates/thrust-core/tests/scaffold_lints.rs`.

Criteria:

- c1: WHEN a stub's `at` is outside its implementer's scope or in two scopes THE SYSTEM SHALL report STUB_UNOWNED or STUB_MULTI_OWNER (`cargo test -p thrust-core --test scaffold_lints`)
- c2: WHEN a consume is `needs: compile` THE SYSTEM SHALL let repair drop its dependency edge (`cargo test -p thrust-core --test scaffold_lints`)
- c3: WHEN a consumer's criterion test calls a producer stub and the consume is not `needs: behavior` THE SYSTEM SHALL warn BEHAVIOR_DEP_MISSING and keep the edge (`cargo test -p thrust-core --test scaffold_lints`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
