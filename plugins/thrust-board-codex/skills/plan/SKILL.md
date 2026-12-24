---
name: thrust-plan
description: Break a multi-step coding request into verified Thrust tasks for the current repository using Codex CLI.
---

Inspect AGENTS.md and the affected code. Read board_show and task_related before adding tasks. Use plan_prompt for the current plan contract and map_arch for repository boundaries. Ask only for missing decisions that change the plan.

Build a plan with unique stable keys, a concrete title, verifiable acceptance, writeScope globs, dependsOnKeys and workflowId (`default` unless the board has several workstreams). Put shared contracts before consumers. Keep independent scopes disjoint. Use paths relative to the repository and check the actual test commands. Omit Claude agent names and model flags. Use executor "claude" only for work the user explicitly assigned to Claude Code.

Run plan_lint and resolve errors. Compare worker counts with plan_route. Keep actual dependencies in the graph and choose concurrency at run time. When a single session wins but session limits or adaptive routing justify keeping separate tasks, pass keepTasks: true to both the plan_apply preview and apply (CLI --keep-tasks). One worker can queue those tasks with --workers 1.

Preview plan_apply before applying. Reuse the matching board. For a new board that will run headlessly choose worktree mode. Apply only when the user requested changes. Shell fallback commands must include --provider codex. Read board_show afterward and report the resulting task keys, creators, executors and first ready wave. Do not start workers for a planning-only request.
