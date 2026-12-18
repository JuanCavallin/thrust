# Preflight verdict and findings (pure)

thrust-core gains preflight.rs: a pure preflight that folds lint results, the route and two new findings (a task whose estimate mode exceeds the session cap, and a plan with no fast check) into a verdict. Only lint codes named in the LintPolicy block; the default policy blocks nothing.

Write scope: `crates/thrust-core/src/preflight.rs`, `crates/thrust-core/src/lib.rs`, `crates/thrust-core/tests/preflight.rs`.

Criteria:

- C1: An empty policy never blocks, whatever the lints (`cargo test -p thrust-core --test preflight empty_policy_never_blocks`)
- C2: A policy listing a code blocks exactly the plans that have an error lint of that code (`cargo test -p thrust-core --test preflight policy_blocks_listed_codes`)
- C3: A task over the session cap and a plan without a check each give one finding, deterministically ordered (`cargo test -p thrust-core --test preflight new_findings_ordered`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
