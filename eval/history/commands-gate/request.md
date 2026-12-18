# commands.json related-test gating and setup in the merge gate

commands.rs gains a pure `select(c: &Commands, changed: &[String]) -> Selection` that returns Related(argv with {files} replaced by the changed files) when testRelated is set and no changed path matches fullSuitePaths (manifests, lockfiles, configs and contract files are always full), else Full. merge/gate.rs loads commands.json from the gate worktree, runs setup once per gate worktree before the first verify, and runs the related argv before the verify when selected. The board verify still runs when Full is selected. Without commands.json the gate is unchanged. Gate steps are recorded under their own names (setup, related) and go through the timings seam.

Write scope: `crates/thrust/src/service/merge/gate.rs`, `crates/thrust-core/src/commands.rs`, `crates/thrust/tests/merge_commands.rs`, `crates/thrust/tests/merge_gate_cache.rs`.

Criteria:

- C1: THE SYSTEM SHALL run the related tests for a change outside fullSuitePaths and the full verify for a change touching Cargo.toml (`cargo test -p thrust-board --test merge_commands`)
- C2: THE SYSTEM SHALL gate exactly as before when the repo has no commands.json (`cargo test -p thrust-board --test merge_gate_cache`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
