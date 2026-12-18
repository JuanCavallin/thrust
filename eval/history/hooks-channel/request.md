# Unread board messages delivered through PostToolUse

A new hooks/channel.rs reads the session's unread inbox messages with one indexed query per tool call. PostToolUse returns them as additionalContext inside <untrusted-board-content>, merged with any other context the hook already returns, and marks them read. With no unread messages the output is unchanged. Interactive sessions still exit 0 and the DB is never created. The planner's `msg send` to a running worker reaches it on its next tool call.

Write scope: `crates/thrust/src/hooks/mod.rs`, `crates/thrust/src/hooks/channel.rs`, `crates/thrust/src/hooks/context.rs`, `crates/thrust/src/service/messages.rs`, `crates/thrust/tests/hooks_channel.rs`.

Criteria:

- C1: THE SYSTEM SHALL return an unread message once as untrusted additionalContext on the next PostToolUse (`cargo test -p thrust-board --test hooks_channel`)
- C2: THE SYSTEM SHALL leave PostToolUse output unchanged when nothing is unread (`cargo test -p thrust-board --test hooks_channel`)

Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
