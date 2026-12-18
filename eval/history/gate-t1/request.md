# Gate T1: declared commands, runner profiles and the board CLI, with T3 reroute text

gate/tiers.rs declared() returns the board verify and check argv, every task criterion `test` split into argv, and `.thrust/commands.json` argv for the held tasks, read only for shell calls. In gate::decide, a shell call the classifier leaves Unknown is resolved when cwd is in the task's worktree and its argv starts with a declared argv (extra filter arguments allowed, no redirections), matches a runner profile (pytest, node --test, npm/pnpm test, go test, cargo fmt [-p], cargo clippy, cargo test -p) whose writes go only to scratch dirs, or is `thrust task note|propose|block|show|verify|claim` on the bound task with a quoted or full exe path. These allows apply only when ctx.tiered is set, and only after the scope, protected, hot-file and subagent/agent_scope checks. Anything still refused gets T3 deny text that names the matching declared command or run_check, Edit/Write, `task propose --scope`, or `task block --until needs:<program>`. The gate corpus replay, plus the bench part C and tuning board 1 refusals, leaves 0 declared commands unresolved, and a deny corpus gives 0 false allows. Existing gate tests that pinned these refusals are updated.

Write scope: `crates/thrust/src/gate/mod.rs`, `crates/thrust/src/gate/tiers.rs`, `crates/thrust/src/gate/shell.rs`, `crates/thrust/tests/gate.rs`, `crates/thrust/tests/gate_corpus.rs`, `crates/thrust/tests/gate_headless.rs`, `crates/thrust/tests/gate_tiers.rs`, `crates/thrust/tests/fixtures/gate_corpus.json`.

Criteria:

- C1: THE SYSTEM SHALL allow headless the board verify with filter arguments, a criterion test, a commands.json argv, cargo fmt -p x and a quoted-exe `task note` on the bound task (`cargo test -p thrust-board --test gate_tiers`)
- C2: THE SYSTEM SHALL give 0 false allows on the deny corpus and leave 0 declared commands unresolved in the refusal replay (`cargo test -p thrust-board --test gate_corpus`)
- C3: THE SYSTEM SHALL still deny an unbound headless subagent that writes and a declared command run outside the worktree, with T3 reroute text naming a way forward (`cargo test -p thrust-board --test gate_tiers`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
