# Planner speedup ceiling and training status (2026-12-21)

Goal under test: plans with 10x wall-time improvement over one agent, maximum accuracy, token
spend within 1.5x of one agent.

## Data (v4)

- Mined from tide, HTN-2026 (train) and thrust, auto-apply, world-compiler (heldout) with
  `cargo xtask eval mine`, singles plus `--wave 3` and `--wave 5` (consecutive requested
  landings joined into one multi-feature request).
- Train 323 tasks (241 singles, 64 w3, 18 w5); heldout sample 72 (48 singles, 24 waves).
- Brief changes since v1, each measured before it was kept:
  - `decisions` and `spec` field lists in the plan-file sections: 19 of 24 invalid seed plans
    lacked `question`. Seed validation score went from -0.37 to +0.20.
  - **Likely files** section (`archmap::likely`): request words matched against paths and
    exported names, plus files that past landings with similar subjects changed. Changed-file
    recall in the top 20 (with their tests) is 0.326, against 0.148 for path matching alone and
    0.212 for history alone.
  - Root-level files written `./README.md`: a slash-less glob matches the name in every
    directory, and 46 of 195 Opus write scopes had one.
  - The GEPA base score on the same seed rose from 0.609 (v1 mix) to 0.647 (v4 mix).

## Ceiling

`tools/planner-rl/simulate.py --oracle` plans every changed file. That's an upper bound only and is
never used as training data. Turbo mode, waves:

| strategy  | plan speedup | seam-clean |
|-----------|-------------:|-----------:|
| one task per file | 13.2x | 30/69 |
| connected components (shared scope or coupling >= 40) | 9.4x | 72/74 |
| one task per directory | 3.9x | 46/81 |

Single PRs: 4.8x mean at best (median 5 files), so 10x on average needs multi-feature
requests.

The same plans, through `speedup.py` (oracle, best of strategies, turbo):

| cost model | wall speedup | token ratio | goal met |
|------------|-------------:|------------:|---------:|
| default (3 min merge gate per task, 20k spin-up tokens) | 1.5x | 1.46 | 0/82 |
| merges batched 8 per 0.5 min gate | 6.6x | 1.46 | 0/82 |
| batched merges + 10k cached spin-up tokens | 6.6x | 1.24 | 15/82 |

Past ~8x plan speedup, the bottleneck is the runner. A serial per-task merge gate caps wall time
whatever the planner does. Batched merges (`service/merge/runner/batch.rs`) and cached
spin-up are prerequisites for 10x on average.

A plan built only from what the brief shows reaches 5.2x on waves with coverage 0.59. Of the
changed files, 27% are new (no retrieval can name them) and 39% of the existing ones never
appear in the brief. Tools-off planning (GEPA, the eval gates) is a lower bound: a live
planner can read the repository.

## Running

- GEPA stage 3: 1500 evaluations on the v4 mix, 16 validation tasks, seed `seed-stage1.md`
  (`thrust-rl/stage3`, log `gepa3.log`).
- HiPerGator: `pipeline.sbatch` driver on `dream_team-b` (CPU only) runs teacher
  (Qwen3-235B-A22B FP8 on 2 B200), sft, eval-sft, dpo, grpo and eval-grpo for Qwen3-4B on the
  v4 mix. Every GPU stage waits until at least one group GPU would stay free. Training stages
  take whichever of B200 or RTX PRO 6000 frees first.
- Training rows: simulated brief-visible plans (`sim-rollouts-v4.jsonl`, 4256 rows, the
  components strategy best on waves) plus teacher samples; SFT takes the best per (task,
  mode), and DPO pairs it with a weaker one.
