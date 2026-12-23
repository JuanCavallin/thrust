# Autonomy: stall triggers and automatic board edits

The runner calls one regulation tick per board from its admission loop (every
`UNBLOCK_EVERY`, 60 s, next to the `--until` re-check). The tick does two things:

1. **Stall counter**, in every mode. Each running task has a score that steps once per
   `STALL_STEP_MINUTES` (31): +1 when the task saw no progress since the last step, -1 when it
   did, never below 0. At 3 (`STALL_REPLAN_AT`) the tick sends `Trigger::Stalled { task,
   minutes }` into the re-evaluation loop (`Service::reeval_after`), once per stall: it asks
   again only after progress has brought the score back to 0. Three steps are 93 minutes, past
   the 90-minute resplit threshold (`STALL_MINUTES`), so a stall it reports is one the policy
   acts on: it files a resplit proposal for the planner, or escalates when the board already
   has its open-proposal limit. Progress is any event on the task (a note, evidence, a status
   change, a claim) written by anyone but the re-evaluation loop itself. The counters live in
   `meta` (`regulate.stall:<board>`), so a restarted runner keeps counting; a task that stops
   running loses its counter.
2. **Automatic edits**, in Bounded mode only. `plan_auto` looks at every pair of live tasks
   whose write scopes overlap and that no dependency path orders yet, and adds one edge: the
   task that has not started waits for the other; when neither has started, the larger id
   waits for the smaller. Each edit goes through the board edit path (`Service::edit`, an
   `update` op on `dependsOn`), so the plan check, the cycle check and the ready-to-pending
   move apply as for a person's edit. Running, in-review, queued and settled tasks never gain
   a dependency.

## The setting

`thrust ui set --board <id> --autonomy manual|bounded` (planner only). **Manual is the
default** unless `autonomy` in `.thrust/settings.json` says `bounded` when the board is created. An
unset or unreadable setting is Manual, and Manual makes no automatic edit. The
pane's snapshot shows it as `ui.autonomy`. A settled board, or one managed on a server, gets
neither stall triggers nor edits.

## Caps

| Cap | Value | Counted from |
| --- | --- | --- |
| Edits per re-evaluation generation | 2 | `board.autoedit` events carrying the board's current `reeval_generation` |
| Edits per board, ever | 10 | all `board.autoedit` events on the board |

Automatic edits do not raise the generation; only an applied re-evaluation does. So the runner
adds at most two edges between two re-evaluations of the plan, and at most ten over a board's
life. Stall triggers are bounded by the re-evaluation envelope itself (one resplit proposal per
task while one is open, one escalation per task and trigger kind).

## Audit

Every applied edit writes exactly one `board.autoedit` event on the edited task, by the
session `thrust-reeval`, after the edit itself (which writes its usual `board.edited` event):

```json
{"generation": 0, "autonomy": "bounded",
 "edit": {"kind": "addEdge", "task": "<id>", "after": "<id>", "why": "write scope overlaps with <id> (src/x/**)"},
 "why": "write scope overlaps with <id> (src/x/**)",
 "limits": {"maxPerGeneration": 2, "maxPerBoard": 10}}
```

Stall triggers are audited by the loop's own `reeval.applied` (trigger kind `stalled`) or
`reeval.error` events. The runner log names each stall and each edit.

## Sources

The rule and its evidence are in [research/task-creation.md](research/task-creation.md),
entry 7. The stall counter follows Magentic-One (arXiv 2411.04468; autogen
`_magentic_one_orchestrator.py`, read as code). Resplitting only when the executor fails
follows ADaPT (arXiv 2311.05772). The write-conflict ordering follows langgraph
`channels/last_value.py` (read as code). Strength: weak; several sources agree, none on
coding boards. Thrust's own data: two fix chains looped 148 and 180 failed minutes on a test
outside their scope.
