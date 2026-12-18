# Per-test reruns, nextest when present, and a base check on the failing tests only

On a red gate whose output digests to failing test ids, merge/gate.rs reruns only those ids, up to 2 times. It uses `cargo nextest run --retries` when cargo-nextest is on PATH, else `cargo test -p <crate> -- <name> --exact`, instead of rerunning the whole verify. A test that then passes is flaky: it is recorded in test_results and the item lands with the flaky signal as today. The base-red check at the target tip runs only the failing ids, with its result cached per tip SHA. Output that yields no test ids falls back to today's whole-verify rerun. Doctests stay in the full verify. Tests that pinned the whole-verify rerun are updated.

Write scope: `crates/thrust/src/service/merge/gate.rs`, `crates/thrust/src/service/merge/classify.rs`, `crates/thrust-core/src/digest.rs`, `crates/thrust/tests/merge.rs`, `crates/thrust/tests/merge_infra.rs`, `crates/thrust/tests/merge_gate_cache.rs`, `crates/thrust/tests/merge_reruns.rs`.

Criteria:

- C1: THE SYSTEM SHALL rerun only the failing test ids and record a test that passes on rerun as flaky (`cargo test -p thrust-board --test merge_reruns`)
- C2: THE SYSTEM SHALL check the target tip on the failing ids only and reuse the result for the same tip (`cargo test -p thrust-board --test merge_reruns`)
- C3: THE SYSTEM SHALL fall back to the whole-verify rerun when the output names no tests (`cargo test -p thrust-board --test merge_gate_cache`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
