# interfaces.spec checks and the Rust signature lexer

spec validation reports, with the plan path: a non-IDENT or keyword name, a snake_case collision, a missing or repeated implementer for a fn or route, an `at` outside the repo or not ending in .rs for Rust items. parse_sig accepts one `pub` fn/struct/enum/trait/type item with balanced brackets, no body, at most 2000 chars, and returns its kind, name and params; it rejects everything else with a reason.

Write scope: `crates/thrust-core/src/scaffold/sig.rs`, `crates/thrust-core/src/scaffold/spec.rs`, `crates/thrust-core/tests/scaffold_spec.rs`.

Criteria:

- c1: WHEN parse_sig gets `pub fn route(input: &RouteInput<'_>) -> Result<RouteReport, SimError>` THE SYSTEM SHALL return kind fn, name route and one param (`cargo test -p thrust-core --test scaffold_spec`)
- c2: WHEN a signature has a body, unbalanced brackets, two items or a keyword name THE SYSTEM SHALL reject it (`cargo test -p thrust-core --test scaffold_spec`)
- c3: WHEN two tasks implement the same fn THE SYSTEM SHALL report it with both task keys (`cargo test -p thrust-core --test scaffold_spec`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
