# Checkpoint WIP commits, handoff note as Previous attempt, continuation requeue, and opt-in push of task and WIP branches

handoff.rs render() lays out STATUS, CHANGED, CHECKS, DECISIONS, OPEN and POINTERS in fixed order, with sorted paths and fixed truncation (hunks about 8k chars, largest first; up to 20 failing tests). It drops sections from the end to fit max_chars, and the agent's own words appear only in NOTES inside untrusted blocks. thrust-git snapshot.rs commits the worktree's full state (tracked and untracked, ignored excluded) as a commit whose parent is HEAD, through a temporary index (GIT_INDEX_FILE, add -A, write-tree, commit-tree, update-ref), without moving HEAD or touching the real index. Whenever the runner ends a session (kill, plan limit, interruption, startup recovery), runner/recover.rs replaces the stash with such a commit on refs/thrust/checkpoints/<key>/<attempt> (message WIP:

Write scope: `crates/thrust-core/src/handoff.rs`, `crates/thrust/src/runner/recover.rs`, `crates/thrust/src/runner/mod.rs`, `crates/thrust/src/runner/spawn.rs`, `crates/thrust/tests/run.rs`, `crates/thrust/tests/run_checkpoint.rs`, `crates/thrust-git/src/snapshot.rs`, `crates/thrust-git/src/push.rs`, `crates/thrust-git/src/lib.rs`, `crates/thrust/src/service/publish.rs`, `crates/thrust/src/service/mod.rs`, `crates/thrust/src/service/task.rs`.

Criteria:



Follow CLAUDE.md. Commit your work with git when the criteria's tests pass.
