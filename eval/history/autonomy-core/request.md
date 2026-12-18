# Bounded autonomy policy and stall counter (pure)

thrust-core gains reeval/autonomy.rs and reeval/stall.rs (declared from reeval.rs): Autonomy (default Manual), AutoLimits, the pure plan_auto that returns ordering-edge edits for sibling conflicts only in Bounded mode and within the caps, and stall_step, a counter that rises on no progress and falls on progress and asks for a re-evaluation at 3. Manual mode returns nothing.

Write scope: `crates/thrust-core/src/reeval.rs`, `crates/thrust-core/src/reeval/autonomy.rs`, `crates/thrust-core/src/reeval/stall.rs`, `crates/thrust-core/tests/autonomy.rs`, `crates/thrust/tests/cli_reeval.rs`.

Criteria:

- C1: Manual mode returns no edits (`cargo test -p thrust-core --test autonomy manual_returns_nothing`)
- C2: Bounded mode adds one edge for an unordered overlapping pair, respects both caps, never creates a cycle and never touches a running task (`cargo test -p thrust-core --test autonomy autonomy_never_cycles_or_touches_running`)
- C3: Stall score reaches 3 after three no-progress steps, falls by 1 on progress, and asks once (`cargo test -p thrust-core --test autonomy stall_emits_once`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
