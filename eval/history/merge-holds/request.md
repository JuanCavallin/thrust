# Merge holds for weakened tests, diff size and new dependencies; lockfile and fmt fixers

weaken.rs scan() byte-matches a unified diff (no regex crate) for added #[ignore], a net loss of test functions (renames excluded) and deleted test files (holds), plus fewer assertions (warn only). A new merge/holds.rs runs before verify and holds an item for weakening (exempt when the acceptance says it removes tests), for over 5,000 lines or 150 files, or for a Cargo.lock that gains a registry or git `source =` line unless the plan names the manifest. merge/conflict.rs regenerates a conflicted lockfile from the merged manifest (`cargo generate-lockfile`), runs mergiraf when on PATH, and counts a file as resolved only when no markers remain. A format-only red runs the formatter on the changed files and commits before any fix task, with a hint line for the remaining fixer. Clean items land exactly as before.

Write scope: `crates/thrust-core/src/weaken.rs`, `crates/thrust/src/service/merge/holds.rs`, `crates/thrust/src/service/merge/mod.rs`, `crates/thrust/src/service/merge/runner.rs`, `crates/thrust/src/service/merge/conflict.rs`, `crates/thrust/src/service/merge/classify.rs`, `crates/thrust/tests/merge.rs`, `crates/thrust/tests/merge_holds.rs`.

Criteria:

- C1: THE SYSTEM SHALL land a clean item unchanged and hold one that adds #[ignore], loses a test or deletes a test file (`cargo test -p thrust-board --test merge_holds`)
- C2: THE SYSTEM SHALL hold an oversized diff or a new lock source and pass a manifest the plan names (`cargo test -p thrust-board --test merge_holds`)
- C3: THE SYSTEM SHALL resolve a lockfile conflict by regeneration and fix a format-only red without a fix task (`cargo test -p thrust-board --test merge_holds`)
- C4: THE SYSTEM SHALL classify diff lines for weakening without false holds on renamed tests (`cargo test -p thrust-core weaken::`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
