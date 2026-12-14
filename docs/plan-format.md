# Plan format

The task format both board plugins teach. `node scripts/sync-skills.mjs` copies the block below into
`plugins/tide/skills/plan-and-run/SKILL.md` and `plugins/tide-board/skills/board/SKILL.md`
(installed plugins only carry their own directory, so it cannot be a link); `pnpm checks` (plugin-bundle) fails
when a skill's copy differs. Edit it here. The rules come from `plannedTaskSchema`
(`packages/shared/src/operator.ts`) and `checkPlan` (`packages/board-core/src/planCheck.ts`).

<!-- plan-format:begin -->
<!-- Generated from docs/plan-format.md by `node scripts/sync-skills.mjs`: edit that file, not this block. -->

Each task is a `PlannedTaskInput`:

- `key`: short unique id; other tasks name it in `dependsOnKeys`.
- `title` and `acceptance`: what done means, checkable from evidence (tests, git), not from what
  an agent says.
- `writeScope`: narrow forward-slash globs. Tasks that can run at the same time need disjoint
  scopes; overlapping scopes need a dependency path between them, or the plan check reports
  `SCOPE_CONFLICT`.
- `dependsOnKeys`: keys this task waits for. No cycles.
- `workflowId`: the workstream the task belongs to; `default` unless the board has several.
- `criteria` (optional): structured acceptance, `[{ "id", "text", "test" }]`, where `test` is the
  command or test file that proves it (`null` with `"manual": true` when only a person can
  check). Give each task at least one runnable test. An edit that changes `acceptance` drops the
  criteria unless the same edit sets them.

At most 32 tasks. Check the plan until it reports ok before creating a board; fix every problem
it lists.

<!-- plan-format:end -->
