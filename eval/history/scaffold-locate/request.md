# Find the declaring parent of a new Rust file and check reachability from the crate root

declaring_parent returns lib.rs/main.rs or the parent mod.rs/<dir>.rs for a new file, using archmap's crate-root and module-file rules (exposed as a crate-visible helper). unreachable_files returns every created .rs file that no `mod` chain from its crate root reaches, using archmap's mod-line imports.

Write scope: `crates/thrust-core/src/archmap/rust.rs`, `crates/thrust-core/src/scaffold/locate.rs`, `crates/thrust-core/tests/scaffold_locate.rs`.

Criteria:

- c1: WHEN a new file crates/x/src/a/b.rs is planned THE SYSTEM SHALL name crates/x/src/a/mod.rs or crates/x/src/a.rs, else lib.rs, as its parent (`cargo test -p thrust-core --test scaffold_locate`)
- c2: WHEN a created file has no mod line reaching it THE SYSTEM SHALL list it as unreachable (`cargo test -p thrust-core --test scaffold_locate`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
