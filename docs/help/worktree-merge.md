Worktree boards and the merge queue

A worktree board (`board create --mode worktree [--target <branch>] [--approval auto|manual]`)
gives each task its own git worktree and branch.

Worker:
- `thrust task start <id> --session <id>` claims the task and prints its worktree; cd there,
  work and commit there.
- Run `task done <id>` from inside that worktree (the main checkout refuses it). It enqueues a
  merge item; `task verify` does not apply.

Merge queue:
- `thrust merge run` (hooks start it in the background) rebases each item, runs the board's
  check and verify commands and lands it on the target.
- `thrust merge status` shows the queue. With manual approval: `thrust merge approve <taskId>`
  or `thrust merge reject <taskId> <reason>`.
- A red gate sends the task back to its worker as running: fix, commit, `task done` again.

Unattended runs: `thrust run --board <id> [--workers N|auto|auto:N] [--reserve 2G]` starts
headless claude sessions on the user's own plan, never an API key (worktree boards only; default
2 workers). Ask the user first. `--workers auto` (or `auto:<max>`, default max 4) sizes
concurrency from free memory, CPUs and ready tasks, and shares the machine with other boards'
runs (their sessions count against the cap). `--reserve <size>` (env THRUST_RUN_RESERVE,
default 2G) is memory kept free: no session starts below it, and when memory gets critically low
the newest session stops and its task is requeued without counting an attempt.

`--mode sprint|overnight` (or `run.mode` in `.thrust/settings.json`) presets workers and the
continuation decisions: overnight is one worker with continuation on. `--workers` and a
`workers` setting win over it; see docs/operations.md.

To free memory, `thrust board pause` (running sessions finish, no new ones start) or fewer
workers. Never kill `thrust run` or its sessions; an interrupted run recovers its tasks on
restart, which happens only when the user agrees.
