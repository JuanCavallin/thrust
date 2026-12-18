# Gate T4: shape records, automatic promotion and strikes, thrust gate review|rules

gate/rules.rs promotes a shape with at least 5 clean T2 runs across at least 2 tasks and 0 strikes to a gate_rules allow row with provenance, and pins a shape with 2 strikes to deny. It logs both through the refusal record. T1 in gate/tiers.rs consults active gate_rules for the repo, so a promoted shape is allowed and a pinned shape is denied, with paths generalized to "inside scope" or "scratch". `thrust gate review` lists T2 runs, strikes and T3 denies grouped by shape (text with commands untrusted-wrapped, and --json). `thrust gate rules` lists rules, and `gate rules rm <id>` revokes one. Nothing waits on a person.

Write scope: `crates/thrust/src/gate/rules.rs`, `crates/thrust/src/gate/tiers.rs`, `crates/thrust/src/hooks/refusals.rs`, `crates/thrust/src/hooks/audit.rs`, `crates/thrust/src/cli/gate.rs`, `crates/thrust/tests/gate_rules.rs`.

Criteria:

- C1: THE SYSTEM SHALL promote a shape after 5 clean runs across 2 tasks and allow it through T1 until `gate rules rm` revokes it (`cargo test -p thrust-board --test gate_rules`)
- C2: THE SYSTEM SHALL pin a shape with 2 strikes to deny (`cargo test -p thrust-board --test gate_rules`)
- C3: THE SYSTEM SHALL list runs, strikes and denies by shape in gate review, text and --json (`cargo test -p thrust-board --test gate_rules`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
