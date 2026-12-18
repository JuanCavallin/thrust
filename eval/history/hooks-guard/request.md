# Hook guards: stuck guard, denial escalation, past attempts and clippy on Stop

A new hooks/guard.rs counts, per session, the same failing Bash 3 times or the same file edited 6 times, and adds one context line suggesting `task block --until` (it never blocks). After 3 denials in the last 8 calls it switches the deny text to "these stay denied; propose instead" (it reads the refusal record and does not write it). A bound worker's SessionStart context gets 2-3 full-text hits over done and failed tasks with red reasons, inside the existing 1,600-char related budget and untrusted-wrapped; the agent's own claims are not shown. The headless Stop check runs `cargo clippy -p <crates holding changed files> --all-targets -- -D warnings` when the board check argv starts with cargo, else the board check, with the same 25 s limit and 2-block cap. Interactive behaviour is unchanged.

Write scope: `crates/thrust/src/hooks/mod.rs`, `crates/thrust/src/hooks/guard.rs`, `crates/thrust/src/hooks/stopcheck.rs`, `crates/thrust/src/hooks/context.rs`, `crates/thrust/tests/hooks.rs`, `crates/thrust/tests/hooks_stop.rs`, `crates/thrust/tests/hooks_guard.rs`.

Criteria:

- C1: THE SYSTEM SHALL add one stuck note after the same failing Bash 3 times and escalate the deny text after 3 denials in 8 calls (`cargo test -p thrust-board --test hooks_guard`)
- C2: THE SYSTEM SHALL show past attempts with red reasons to a bound worker within the related budget (`cargo test -p thrust-board --test hooks_guard`)
- C3: THE SYSTEM SHALL run clippy on the affected crates in the headless Stop check and leave interactive stops alone (`cargo test -p thrust-board --test hooks_stop`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
