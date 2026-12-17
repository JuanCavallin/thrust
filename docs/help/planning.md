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
every criterion has a runnable test; open choices go in `decisions` with a default; review focus
goes in `review:` constraints; depend on related work instead of planning it again.

Where `plan apply` lands: a child board under your own task, else add to or replan a related
open board (`--board <id>`), else a new board (`--mode`, `--target`, `--approval`). A worker runs
it without `--board`.

Changing an open board: `task add`, `task update`, `task rm`, or a revised plan applied as a
replan (`board replan plan.json --dry-run` first). Started tasks are never replanned.
