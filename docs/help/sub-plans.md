Sub-plans: deferred tasks and re-evaluation

A deferred task (its plan has `"expand": {"mode": "deferred"}`, or a note says "sub-plan first")
starts with a sub-plan, not code:
1. Once its dependencies land, write the children as a plan with the plan loop (`thrust help
   planning`, no intake).
2. `thrust plan subplan <taskId> plan.json --session <id>`. The gate needs every node criterion
   id in some child's `covers`, child scopes inside the node's scope, at most 8 children, and no
   under- or over-split.
3. A pass creates a child board and blocks your task until it settles. On a rejection fix what
   it lists and submit once more; a second rejection makes it one task you work yourself.

A task that turns out too large: `plan apply` a plan for it without `--board`; it lands as a
child board of your task. Trees are capped, by default at depth 2, one live
child board per task and 16 live boards under a root (`rails.maxDepth`, `maxChildren` and
`maxDescendants` in `.thrust/settings.json`).

Re-evaluation: after a task lands or verifies, the merge runner and `task verify` run `plan
reeval` on their own. A planner may run `thrust plan reeval [--trigger <kind>:<task>]
[--apply] --session <id>` (kinds: landed, red, blocked, stalled:<task>:<min>,
proposalAccepted) after a block or a stall; `--apply` needs `--session`. The generation counts
only runs that applied something (cap 5; at the cap only degrade and escalate). A resplit
proposal targets a running or failed task, so `task accept` fails on it: dismiss it, `task
cancel` the task, then plan the split together with the old task's pending dependents (their
keys, `dependsOnKeys` moved to the split) and `plan apply` it as a replan.

Subagents inside a task (split without a board):

Read-only subagents (explore, search, review) need nothing: they write no file.

A subagent that writes needs its own part of the task. Put both tags in its prompt:

    [thrust-task:<id>] [thrust-scope:<glob>,<glob>]

- The globs are a part of the task's writeScope. The gate lets that subagent write only where
  both the task scope and its part match.
- Parts of writing subagents that are still running may not overlap: such a dispatch is
  refused. A part frees up when its subagent stops.
- `[thrust-task:<id>]` alone gives the subagent the whole task scope as its part.
- Headless, a subagent bound to no task that writes is refused; you can always make the edit
  yourself.

When it pays: the parts are independent and each is real work (frontend vs backend, an asset
pipeline vs the app that loads it, a test suite written from the acceptance criteria vs the
code). Write the shared contract first (types, signatures, routes, file formats), dispatch one
subagent per part, then integrate and run the full checks yourself. Small parts: do them
yourself; each subagent loads its own context. Parts that need their own verify, merge or
retry belong in separate board tasks (`task propose`), not subagents.

`THRUST_SUBAGENT_HINT=1` on `thrust run` (or `experiments.subagentHint`) lists a task's independent scope parts in the worker
prompt.
