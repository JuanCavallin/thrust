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
child board of your task. Trees are capped: depth 2, one live child board per task, 16 live
boards under a root.

Re-evaluation: after a task lands or verifies, the merge runner and `task verify` run `plan
reeval` on their own. A planner may run `thrust plan reeval [--trigger <kind>:<task>]
[--apply] --session <id>` (kinds: landed, red, blocked, stalled:<task>:<min>,
proposalAccepted) after a block or a stall; `--apply` needs `--session`. The generation counts
only runs that applied something (cap 5; at the cap only degrade and escalate). A resplit
proposal targets a running or failed task, so `task accept` fails on it: dismiss it, `task
cancel` the task, then plan the split together with the old task's pending dependents (their
keys, `dependsOnKeys` moved to the split) and `plan apply` it as a replan.
