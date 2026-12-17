# Task creation: the evidence behind the board's rules

Status: 2026-12-17. Records, for each rule the board enforces or tunes, the thrust data behind
it, the literature behind it, how strong that evidence is, and the tasks that implement it.
Other docs and task notes point here for their sources.

Repo docs this builds on:
[planner design](../superpowers/specs/2026-12-15-planner-design.md),
[measurement](../measurement.md), [benchmarks](../BENCHMARKS.md),
[bench harness](../../tools/bench/README.md), [plan format](../plan-format.md),
[ADR 0001 tiered gate](../adr/0001-tiered-command-gate.md),
[ADR 0002 plan scaffold](../adr/0002-plan-scaffold.md).

## How to read this

- **Strength**: `strong` (several independent sources agree, or a controlled study on coding
  agents), `weak` (one source, a different task type, older models, or a single author), or
  `unverified` (only practitioner evidence or search summaries; nothing read that tests it).
- **Figures**: the literature figures below came second-hand, from research agents' digests
  and not from reading the papers here. Each is marked *(second-hand)*; a figure that came only
  from a search summary is marked *(unverified)*. Check the paper before relying on one.
- **Thrust data**: 11 boards, 212 tasks, 123 sessions in the local board history. n is small,
  and gate behavior changed between boards (headless `unknown` denials before
  [ADR 0001](../adr/0001-tiered-command-gate.md), the tiers after), so numbers from different
  boards are not strictly comparable. Each entry gives its own n.
- **Machine-local paths**: paths marked *tide (machine-local)* are in the tide repo on the
  author's machine, not in this repo; they are not links and cannot be checked from here.
  Other external code (atel, nanocode) is the same.

## Rules

### 1. Single agent by default; a board only for decomposable work

- Rule: `plan route` picks one session unless the work splits into parallel waves (route
  thresholds `CP_SHARE_SINGLE` 0.7, `MIN_GAIN` 0.15, `COUPLING_SINGLE` 60 in
  `crates/thrust-core/src/sim/mod.rs`), and those thresholds are tuned only with evidence.
- Thrust data: the bench kit fixture's tasks were estimated at 7 min each and the whole board
  ran in about 1 min (n=1 board). Route accuracy is not measured yet: 16 fixtures with zero
  misroutes would certify only about 83% accuracy at 95% confidence.
- Literature: Kim et al., arXiv 2512.08296: multi-agent +80.8% on decomposable work, minus 39
  to 70% on sequential work, error amplification 17.2x for independent vs 4.4x for centralized
  agents *(second-hand)*. CooperBench, arXiv 2601.13295: two agents about 30% worse than one
  *(second-hand)*. Anthropic's multi-agent research system, about 15x tokens *(second-hand)*: https://www.anthropic.com/engineering/multi-agent-research-system.
  Serial-vs-parallel threshold 1.9 on generation tasks: SquidAgent, arXiv 2610.08647
  *(second-hand, single source)*.
- Strength: strong (the threshold values themselves: weak).
- Tasks: `fixtures-strata`, `fixtures-edge`, `bench-check`, `replay-eval`, `tuning-registry`
  (`route.*` parameters), `preflight-context` (FusableChain).

### 2. Disjoint, declared write scopes

- Rule: concurrent tasks have disjoint write scopes (`SCOPE_CONFLICT`), the gate holds a worker
  to its scope, and scope holes are widened through audited, bounded edits.
- Thrust data: scope holes were the top recurring failure: 6 of 7 task proposals cited a path
  outside the write scope, 3 of 4 blocks, two fix chains looped for 148 and 180 failed minutes,
  and one task sat blocked 658 min (tuning boards, n=7 proposals, 4 blocks).
- Literature: CooperBench, arXiv 2601.13295: overlapping work and divergent architecture are
  the main failures; a plan message cut conflicts from 51.5% to 29.4% *(second-hand)*. Declared
  scopes: Nerveplane, arXiv 2610.07261, and Claim Plane, arXiv 2607.21909 *(second-hand,
  single author)*.
- Strength: strong for disjoint scopes; weak for the declared-scope protocols.
- Tasks: `scope-routing`, `co-change`, `context-ppr`, `gate-friction`, `autonomy-apply`.

### 3. Hub files as singletons; shared items scaffolded first

- Rule: files many tasks touch (module roots, manifests, contracts) are written once, by the
  scaffold or one task, before the consumers run ([ADR 0002](../adr/0002-plan-scaffold.md));
  a task with 5 or more dependents is flagged.
- Thrust data: none yet. The scaffold ships off by default with a kill criterion (critical path
  down 20% or more, no rise in red rate), to be measured by `scaffold-prove`.
- Literature: Co-Coder, arXiv 2606.00953 *(second-hand, single source)*.
- Strength: weak.
- Tasks: `rust-codegen`, `scaffold-apply`, `scaffold-lints`, `scaffold-worker`,
  `scaffold-planner`, `scaffold-prove`, `preflight-context` (HighFanoutHub), `adr-scaffold`.

### 4. A runnable oracle per task, and a fast check per board

- Rule: every criterion has a runnable test inside the task's scope; benchmark fixtures are
  valid only when hidden tests pass on the reference solution and fail on the untouched repo;
  a plan sets a fast `check`.
- Thrust data: 8 of 20 merge-gate reds were non-semantic (stale paths, shared target dir,
  format, a pinned test outside scope); 0 of 11 boards set a `check`.
- Literature: MAST, arXiv 2503.13657: failure shares design 44.2%, misalignment 32.4%,
  verification 23.5% *(second-hand)*. Oracle and no-op validation from the
  terminal-bench harness (https://github.com/laude-institute/terminal-bench) and SWE-bench's
  FAIL_TO_PASS and PASS_TO_PASS (https://github.com/SWE-bench/SWE-bench), read as code.
- Strength: strong.
- Tasks: `bench-check`, `fixtures-strata`, `fixtures-edge`, `fixtures-long`, `test-reruns`,
  `report` (red classification), `scaffold-planner` (fast check rule), `preflight-core`.

### 5. Task size limits, and lints judged against outcomes

- Rule: a task fits the runner's per-session cap and a size band (`TOO_SMALL`, `TOO_LARGE`,
  `SCAFFOLD_TOO_BIG`, WaveZeroTooBig); a lint blocks apply only when a backtest shows it
  predicts outcomes.
- Thrust data: scope size, criteria count and test-in-scope showed no signal against reds over
  130 tasks. A task planned at 55 min hit a 30 min session cap and sat blocked 79 min (n=1).
  tide's planner rubric never predicted execution quality *(tide (machine-local):
  docs/TODO.md)*.
- Literature: about 3 files and 100 lines per solvable issue, from solver success on
  SWE-bench-Live, arXiv 2505.23419, and SWE-bench Pro, arXiv 2509.16941 *(second-hand; older
  models, issue resolution not planned tasks)*. METR, arXiv 2503.14499: size tasks to the
  model's 80% time horizon *(second-hand)*.
- Strength: weak.
- Tasks: `preflight-core`, `preflight-wire`, `preflight-context`, `scaffold-lints`,
  `lint-backtest`, `canaries`.

### 6. Estimate in tokens first, then minutes

- Rule: estimates are calibrated per repo, in tokens first, and stay inactive below a sample
  threshold; the plan-time forecast is recorded so its error can be judged.
- Thrust data: estimate mode vs actual minutes Spearman 0.17, median actual/estimate 0.40;
  scope-file and criteria counts correlate about 0.8 with tokens (n=13) but about 0.5 with
  minutes (n=42); the effort tag tracks tokens monotonically (median low 0.15M, medium 3.2M,
  high 8.8M, n=11). Only one board has token data.
- Literature: SquidAgent, arXiv 2610.08647: token prediction 0.77 vs wall-clock 0.16
  *(second-hand, single source)*.
- Strength: weak.
- Tasks: `calib-loops`, `tuning-registry`, `preflight-wire` (plan.forecast), `board-replay`,
  `report`.

### 7. Replan on stall, inside a bounded envelope

- Rule: a stall counter (+1 on no progress or a loop, -1 on progress, replan at 3) triggers
  replanning; automatic board edits stay inside the re-evaluation envelope of the planner
  design (section 6) and are audited as `board.autoedit` events; manual mode stays the default.
- Thrust data: two fix chains looped 148 and 180 failed minutes on a failing test outside
  their scope (see entry 2).
- Literature: Magentic-One, arXiv 2411.04468 (stall counter; autogen
  `_magentic_one_orchestrator.py`, https://github.com/microsoft/autogen, read as code). ADaPT,
  arXiv 2311.05772: decompose only when the executor fails. LLMCompiler, arXiv 2312.04511.
  Write-conflict rule after langgraph `channels/last_value.py`
  (https://github.com/langchain-ai/langgraph, read as code).
- Strength: weak (several sources agree, none on coding boards).
- Tasks: `autonomy-core`, `autonomy-apply`, `canaries`, `merge-after`.

### 8. Ask about ambiguity at plan time

- Rule: open choices go into the plan's `decisions` with a default, not into a worker's
  session ([plan format](../plan-format.md)).
- Thrust data: none measured.
- Literature: Ambig-SWE, arXiv 2502.13069 *(second-hand)*.
- Strength: weak.
- Tasks: none on this board (the `decisions` field already exists); `preflight-core` reports
  blocking decisions.

### 9. Context size: accuracy first, restart with a handoff, off by default

- Rule: a session restarts in place with a handoff when it is stuck, has the same red twice, or
  passes the learned context knee; resumes cold over 60 min or on another model go fresh with a
  handoff; tokens only break ties. No knee until 30 sessions; the policy is off by default.
- Thrust data: none yet; `store-v13` and `session-series` start recording peak context and the
  cache split. Cache economics from tide, 7 runs: cache writes 42-48% of cost, a fresh session
  writes at least 41k tokens (median 77k), a same-model resume writes 16-81, a resume after
  over 1 h rewrites the cache; fresh step sessions cost 2.1x tokens and 1.65x wall; a resume
  beat a fresh start 85% vs 17% when the context was short and relevant *(tide
  (machine-local): docs/metrics/step-sessions-2026-11-16.md,
  docs/superpowers/plans/2026-12-13-session-cache-and-handoff-plan.md,
  docs/superpowers/specs/2026-12-05-w4-agent-catalog-and-session-choice.md)*. tide's own tasks
  were too short to show context rot.
- Literature: Slipstream, arXiv 2605.08580: accuracy falls with context length; the 29% to 3%
  figure for 32K to 256K is *(second-hand, unverified)*. Read as search summaries only, all
  *(unverified)*: CliffCompaction, arXiv 2609.26779 (compaction at modest thresholds matched
  full context on SWE-bench Verified for some non-Claude models); CompAct-Bench, arXiv
  2611.25673 (compaction loses information on harder tasks); Semantic Context Handoff, arXiv
  2611.24357; harness design, arXiv 2609.20804 (trajectories collapse without context
  management); behavioral drivers, arXiv 2604.02547 (failed trajectories are longer, possibly
  because they are harder). "Restart beats one long run" is practitioner evidence only.
- Strength: unverified (accuracy falling with length: weak).
- Tasks: `store-v13`, `session-series`, `restart-policy`, `continuation-choice`,
  `fixtures-long`, `preflight-context` (LongSession), `calib-loops`, `report`, `replay-eval`.

### 10. No prompt section by default without an ablation

- Rule: each optional worker-prompt section (archmap, interfaces, observations, memory) can be
  switched off and is part of the config fingerprint; a section becomes default only after a
  paired ablation shows it helps. Memory and recall are evidence-grounded and record-only.
- Thrust data: memory injection has never been A/B tested. Per-turn prompt dominates worker
  tokens (about 43k default, 11k isolated, from task notes; the figure is not in
  [the bench harness doc](../../tools/bench/README.md) at this commit, so *unverified*).
- Literature: SWE-Skills-Bench, arXiv 2603.15401: 92 of 98 skills had no significant effect
  *(second-hand)*.
- Strength: weak.
- Tasks: `context`, `context-ppr`, `memory-evidence`, `plan-recall`, `failure-ledger`,
  `security`, `replay-eval`.

### 11. Paired, frozen-manifest evaluation before any tuning change

- Rule: parameters change only through the tuning registry with at least 6 pairs, an interval
  excluding zero, no loss in landed tasks and a frozen manifest; errors and timeouts stay in the
  denominator; infra faults are separated from agent failures and rerun
  ([measurement: the paired method](../measurement.md)).
- Thrust data: refusals per task vs respawns r=0.93 (n=21, one board): harness behavior moves
  outcomes, so paired arms must differ in one setting only.
- Literature: harness rules from terminal-bench (https://github.com/laude-institute/terminal-bench),
  SWE-bench (https://github.com/SWE-bench/SWE-bench), tau-bench and nanoeval, read as code.
- Strength: strong (standard practice; the 6-pair floor is a choice, not a finding).
- Tasks: `tuning-registry`, `replay-eval`, `fake-bench`, `lint-backtest`, `tune-loop`,
  `judge-shadow`, `report`.

## Where the research points elsewhere

Most lost time on past boards came from operations, not from plan quality:

- **Queueing and admission**: idle capacity was 59% admission-bound (ready work not run) and
  37% dag-bound (nothing ready). Tasks: `report` (idle split), `worktree-pool`,
  `pool-cargo-env`, `pool-hardening`, `worker-start-held`.
- **Runaway sessions**: one session ran 1301 min. Tasks: `preflight-core` (session cap),
  `restart-policy`.
- **Manual merge waits**: 2079 min waiting on manual merges. Tasks: `merge-after`,
  `test-reruns`.
- **Gate refusals**: 463 headless "cannot tell which files this command writes" refusals, 225
  of them cargo or rustfmt shapes, 46% on fix tasks (tuning boards, before the tiers). Tasks:
  `gate-t2`, `gate-t4`, `gate-friction`; see [ADR 0001](../adr/0001-tiered-command-gate.md).
- **Non-semantic reds**: 8 of 20 reds (entry 4).

The literature above is about plan shape; none of it measures these losses, and none of the
sources measures compaction on Claude in a coding harness. Planner tuning should wait until the
operational losses are down, or its effect will not be visible against them.

## Sources

- arXiv ids, as cited above: 2311.05772, 2312.04511, 2411.04468, 2502.13069, 2503.13657,
  2503.14499, 2505.23419, 2509.16941, 2512.08296, 2601.13295, 2603.15401, 2604.02547,
  2605.08580, 2606.00953, 2607.21909, 2609.20804, 2609.26779, 2610.07261, 2610.08647,
  2611.24357, 2611.25673 (https://arxiv.org/abs/ followed by the id).
- Repos read as code: claude-squad, vibe-kanban, claude-flow, wshobson/agents, langgraph,
  autogen, crewAI, openai-agents-python, MetaGPT, OpenHands, terminal-bench, SWE-bench,
  tau-bench, SWE-agent, aider, nanocode *(machine-local checkout)*, atel *(machine-local)*.
- Thrust data: the local board history (`~/.thrust/board.sqlite`, machine-local) through the
  tuning boards of 2026-12-17; definitions in [measurement](../measurement.md).
