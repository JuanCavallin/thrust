# Ledger: full config fingerprint, wasted turns, per-test timings and fmt/clippy/test split

The outcome Fingerprint gains worker-profile hash and scaffold flag, and record() fills thrust version, skill hash, model, effort, tier and plan-rules version from the real config. activity.rs computes wasted turns from the parsed stream: re-reads of unchanged files, identical failing reruns, and calls after the last green test. OutcomeRecord carries the count. service/timings.rs record_gate_output() stores per-test outcomes and durations in test_results (from nextest lines when present, otherwise libtest names with no duration). For `cargo xtask ci` it also stores fmt, clippy and test as separate gate_steps rows, using step timing lines that xtask ci now prints.

Write scope: `crates/thrust-core/src/outcome.rs`, `crates/thrust/src/service/outcome.rs`, `crates/thrust/src/service/activity.rs`, `crates/thrust/src/service/timings.rs`, `xtask/src/main.rs`, `crates/thrust/tests/outcome.rs`, `crates/thrust/tests/ledger_timings.rs`.

Criteria:

- C1: THE SYSTEM SHALL record the full fingerprint and the wasted-turn count for a landed task from a recorded stream (`cargo test -p thrust-board --test outcome`)
- C2: THE SYSTEM SHALL store per-test results with durations and separate fmt, clippy and test step rows from gate output (`cargo test -p thrust-board --test ledger_timings`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
