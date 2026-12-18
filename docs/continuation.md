# Continuation and the context knee

When a headless session stops, or its context grows past the point where its turns start going
to waste, thrust can choose how the task goes on: resume the session, restart it in place with
a handoff, or recommend an escalation to the planner. All of it is off by default.

## Switches

- `THRUST_CONTINUATION=1` turns the decisions on. Unset (or any other value), `thrust run`
  behaves as before. `thrust run --mode overnight` turns them on when the variable is not set
  (the variable, set, always wins; [operations.md](operations.md#execution-modes)).
- The context knee is the `meta` value `restart.knee_tokens` (`regulate::set_knee_tokens`), else
  the tuning registry's `restart.knee_tokens`, and for a session on a recorded model that
  model's own `restart.knee_tokens.<model>` first ([per-model profiles](#per-model-profiles)).
  With no knee for a session, the regulation tick decides nothing for it, so it does not restart
  early.

## The rules

`thrust_core::continuation::choose_continuation` is a pure function over the stop facts. In
order, the first rule that holds decides:

1. **Accuracy.** The session is stuck (`stuck`), the same test went red in two sessions in a row
   (`same_red_twice`), or its context reached the knee (`context_knee`): a fresh session in the
   same worktree with the last checkpoint's handoff.
2. **Untrusted transcript.** A resume already failed (`resume_failed`), the worktree was
   recreated (`worktree_recreated`) or the transcript was compacted (`compacted`): fresh.
3. **Tokens.** No turn for over 60 minutes (`cold_context_over`) or another model
   (`model_changed`): resuming would rewrite the whole prompt cache anyway, so fresh.
4. **Otherwise** resume the warm session (`resume_warm`); an interrupted one is forked
   (`fork_interrupted`) so a transcript cut mid-call stays as it was.

Token cost only breaks ties: rule 3 applies only when no accuracy rule did. Unknown numbers
(no usage in the stream, no knee) never trigger a rule.

`thrust_core::reeval::path::decide_path` wraps it (the reason codes are the same) and adds one
rule: a task already restarted twice with at least half its criteria unmet is not restarted a
third time. The planner gets a message listing the unmet criteria (`escalate_unmet`). That is a
recommendation only (decision D1): nothing on the board changes. A criterion counts as met once
a passing `test` evidence ran exactly its `test` command.

## Where it runs

- **Recovery** (`runner::recover::on_start`): each interrupted session that is requeued gets
  `choose_continuation`, recorded as a `session.restart` event.
- **Regulation tick** (`Service::restart_tick`, from `regulate_tick` every minute while
  `thrust run` is up): a live session whose context (the last point of its series) reached the
  knee gets `decide_path`. A restart sends the runner's wind-down message with the reason; when
  the session ends without `task done` its outcome is `RESTARTED`, its leftovers are
  checkpointed, and its task goes back to ready without counting as `NOT_DONE`. The next
  session's prompt carries the handoff. A session that stopped without landing its task gets
  the same decision, recorded only.

Every decision is one `session.restart` event: `{source, path, reason, contextTokens,
kneeTokens, restarts}` (`contextTokens` null when unknown). Each session is decided once.

## Measuring the knee

Each session records its turns and wasted turns per 10k-token bin of context
(`activity.ctxbins:<session>` in `meta`), next to its context series
(`run_sessions.ctx_series_json`, at most 64 points keeping the first, the last and the peak).
`reeval::knee::knee` returns the lowest bin where the wasted-turn rate is at least 25 percent
above the same sessions' early-turn (first bin) rate for two consecutive bins, and nothing
under 30 sessions. `regulate::measured_knee` runs it over the recorded sessions. The knee is
measured here, never borrowed from a paper.

## Per-model profiles

Where a context goes stale depends on the model, so the knee can be kept per model.

- **Recording.** A session stores the model its `system/init` line names in `meta` as
  `activity.model:<session>`, next to `activity.ctxbins:<session>` (a stream with no init, or a
  name that is not a model id, stores nothing: the model is unknown, never guessed). It is the id
  the CLI reports, which can differ from the alias in `.thrust/settings.json` `tiers`.
- **Measuring.** `regulate::measured_knee_by_model` runs `reeval::knee::knee` over each model's
  own sessions: a model needs 30 sessions of its own, or it has no knee and uses the global one.
  A session with no recorded model counts only in `measured_knee`, so a repo that recorded no
  model has no per-model knee and everything is as before.
- **Using.** The registry holds `restart.knee_tokens.<model>` (docs/tuning.md), promoted like
  `restart.knee_tokens` (30 pairs). The regulation tick gives each session the knee of its own
  model, else the global one; the `meta` knee is an explicit pin and wins over both. A session
  with no recorded model, or on a model with no knee, uses the global knee; with neither it is
  left alone. The `session.restart` event carries the `model` (when known) beside `kneeTokens`.
  The registry is read from the repo's main checkout on each tick.
- **The router.** The tier router (`thrust_core::router`) judges a tier by how often its tasks
  landed first try, but a tier is a name that `settings.json` can point at another model. Each
  past task now carries the model of its last session that recorded one. Where one tier and
  effort has run on more than one recorded model, each model is judged on its own tasks (the
  best qualifying rate wins), tasks with no recorded model count for none of them, and the
  suggestion names the model (`tier cheap high on <model>`, `suggestion.model` in `--json`).
  With one model, or none recorded, the tasks pool as they always did.

Per-model context rot is not modeled: `plan route` keeps the one curve over every session.

## Context rot in `plan route`

Once 30 sessions of the repo have recorded bins and a knee exists, `plan route` can charge long
contexts: `sim::rot::RotCurve` is the chance an attempt fails at a given context, zero up to the
knee, then rising by a fixed number of points per 10k tokens (capped at 50 percent). The slope is
the least-squares fit, through the origin, of each bin's excess wasted-turn rate over the early
rate against its distance past the knee (`knee::excess_by_bin`). A wasted turn stands in for a
failed attempt: the sessions record nothing closer. Each failure adds rework like a merge conflict
does (`duration * rework_frac`), as an expectation, so the simulation stays deterministic.

The curve comes from the repo's own sessions (`Service::rot_curve`, over `activity.ctxbins`); a
task's context is the peak context the token calibration predicts for its shape (the median of
finished tasks of that shape, needing 5), and one session doing every task is charged its spin-up
plus each task's growth over it, so the single-session route pays for its long context too. A task
with no prediction does not rot. Without 30 sessions, a knee, a positive slope or predictions
nothing changes and `plan route --json` has no `context_rot`; with a curve it lists the curve, each
affected task's failure probability and the single session's context, and the reasons gain one
line (numbers only). The optimizer's suggestions and `board report`'s simulations ignore the
curve. The restart policy is separate: a curve describes sessions that run past the knee, so
restarting at the knee (`THRUST_CONTINUATION=1`) is not modeled.

## Evidence

- Accuracy falls as a session's context grows: arXiv 2605.08580 (Slipstream).
- Compaction at modest thresholds matched full context on SWE-bench Verified for some
  non-Claude models (arXiv 2609.26779, CliffCompaction), but loses information on harder tasks
  (arXiv 2611.25673, CompAct-Bench).
- A structured handoff carries what a fresh session needs: arXiv 2611.24357 (Semantic Context
  Handoff); sharing context beats splitting it: cognition.com/blog/dont-build-multi-agents.
- A resume beat a fresh start 85 percent to 17 percent when the context was short and relevant
  (tide `docs/superpowers/specs/2026-12-05-w4-agent-catalog-and-session-choice.md`).
- A resume after a pause over an hour, or on another model, rewrites the whole cache (tide
  `docs/superpowers/plans/2026-12-13-session-cache-and-handoff-plan.md`).
- The re-evaluation envelope this lives in: `docs/superpowers/specs/2026-12-15-planner-design.md`
  section 6.

Caveat: no controlled study shows that restarting beats one long run. That is why the default
is off and the knee must be measured on this repo's own sessions before it is set.
