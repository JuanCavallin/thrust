---
description: Claim a ready board task (optionally by id)
argument-hint: '[taskId]'
---

Work mode of the board skill. Run `thrust task claim $ARGUMENTS --session <session id>` with the session id injected by the SessionStart hook; omit the task id to take the first ready task. If the claim is refused (worker role, board managed on a server), say why. Then follow the board-worker skill: stay inside the task's writeScope, add progress with `task note`, and finish with `task done` followed by `task verify`.
