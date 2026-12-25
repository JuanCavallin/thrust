Planning: turning a request into a verified board

The loop (every command takes --json and --session <id>):
1. `thrust plan prompt --request "<request>"`: triage (fast or full), the rules, the plan file's
   sections, the architecture map, open boards, related tasks, memory hits and intake questions.
2. Intake: only an interactive planner asks, only the brief's questions, in one message.
   Workers and headless runs (THRUST_HEADLESS=1, --no-intake) use the defaults.
3. Draft plan.json (format: docs/plan-format.md, or the plan skill).
4. `thrust plan repair plan.json --write`, `thrust plan check plan.json`, `thrust plan lint
   plan.json`. Repeat until check is ok and lint has no errors.
5. `thrust plan route plan.json [--workers-max N]`: single, board or skeleton, P50/P80, the
   critical path and suggestions.
6. `thrust plan apply plan.json` previews; `--yes` runs it. A planner shows the user the
   preview first.

Rules: one agent is the default and a board must beat it; contracts first (interfaces.produces);
every criterion has a runnable test inside its task's scope; every task has a `tier` (frontier
for contracts, new design and cross-crate work; cheap for tests, docs or wiring only); open
choices go in `decisions` with a default; review focus goes in `review:` constraints; depend on
related work instead of planning it again. Lint codes and the tier rule in full:
docs/plan-format.md.

Structure: with `.thrust/structure.json`, the brief's Structure section lists the areas,
placement rules, limits and likely files near their limit. Scope tasks by those areas; when a
change would take a file past its limit, plan the split by responsibility. Workers see the areas
their scope touches and run `thrust structure check` before `task done`.

Repo tooling: `thrust setup --json` reports the repo's agents, skills and MCP servers, and in
`workerProfile` which MCP servers headless workers get (`.thrust/worker/mcp.json`, approved by
the catalog's `[[mcp]]` list). Name an agent or skills on a task with `agent` and `skills`.

Where `plan apply` lands, in order: a child board under your own task (`--parent <taskId>`, or
the session holds the task the plan is for; a deferred task goes through `plan subplan`), else
add to or replan a related open board (`--board <id>` picks it; plan keys naming pending tasks
make it a replan; started work is never replanned), else a new board (`--mode`, `--target`,
`--approval`). Each step still passes the role gate, so a worker's plan lands as a child board
of its own task; a worker runs it without `--board` (that flag forces add/replan on the board,
which a worker may not edit).

Changing an open board: `task add`, `task update`, `task rm`, or a revised plan applied as a
replan (`board replan plan.json --dry-run` first). Started tasks are never replanned. Tasks a
new plan drops but that are running keep running until the user ends them.

Autonomy: in manual mode (the default) proposals are accepted only on the user's word. With
bounded autonomy (`ui set --autonomy bounded`) the board itself applies only audited ordering
edges and scope widening within caps; each such edit is a `board.autoedit` event.

Running a board: with a reachable Thrust server (`THRUST_URL` or `--api <url>`; `thrust board
push --plan-only` succeeding shows it is reachable) `thrust board push` runs it unattended; push
refuses while a task runs locally, and the local board then pauses. On a worktree board,
`thrust run --board <id>` (see worktree-merge). Otherwise, after `board start`, dispatch one
Agent per ready task with `isolation: "worktree"`, one tagged Agent call per message (two at
once leave both unbound and the gate refuses their writes). A subagent gets no SessionStart
context, so each prompt carries verbatim: the tag `[thrust-task:<taskId>]`, the exact CLI
(`thrust` or the full binary path), `--session <planner session id>` and `--board <boardId>`,
the task id, and "already bound: do not claim; follow the board-worker skill". Example:
`Board task t_123 [thrust-task:t_123]. CLI: thrust <command> --session <planner id> --board
b_456. Already bound to you: do not claim. Follow the board-worker skill.` When a task reaches
review, `thrust task verify <id>` runs the board's verify where `task done` ran; never mark a
task done any other way.
