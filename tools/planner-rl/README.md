# Planner optimization and RL

The planner brief remains the CLI default. These tools learn and evaluate an optional
planner against that brief plus GEPA instructions. The reward is deterministic and does
not execute planner output. Training data comes from thrust replay exports and the
supported base weights are Apache-2.0 Qwen3 models.

## Replay and corpus

Build the binary with `cargo build --release -p thrust-board --bin thrust`.
Set `THRUST_BOARD_DB` to a scratch SQLite path when using a development binary
against a checkout with an installed thrust database.

```sh
thrust plan score --export-facts --json > facts.json
thrust plan score --reward --plan plan.json --diff-files diff.txt --facts facts.json --mode turbo --json
thrust plan score --reward --facts facts.json --batch completions.jsonl --json
cargo xtask eval rescore /path/to/eval-run
```

A batch row contains `completion` (bare plan JSON or a string), `changed` (an array
of repo-relative paths), and optional `mode` and `facts` overrides. Each input row
gets a reward row, including invalid plans and malformed nonblank input rows. Use
`--batch -` for stdin. A batch never opens a repository. On Windows, write redirected
JSON as UTF-8. The rescore command writes `reward.jsonl` beside the original results.
New cells retain the pre-repair completion, facts and changed paths. For older cells,
`--facts` supplies a base snapshot, and `hasFacts` identifies rows scored without one.

The vector reports validity, coverage, seams, verifiability, critical-path gain and
startup/rework tax as terms to maximize. A schema or DAG failure yields zero in every
term. Coverage combines landing recall, tree precision and the fraction of tasks
with grounded work. The critical path uses fixed per-file work divided among owners,
with a floor per task. The gain is discounted for uncovered work and seam faults.
Expected rework uses overlaps and observed coupling. `FAKE_EDGE` flags a direct edge
without evidence from a consumed interface, scope overlap or strong historical
coupling. The simulator uses default cost priors until live results justify fitting
them. Verifiability measures distinct named tests and does not execute them.

```sh
cargo xtask eval mine /path/to/repo --repo-id owner/repo --titles titles.json --out dataset
```

`titles.json` maps full landing commit SHAs to existing PR or issue titles. The
miner also recognizes GitHub squash subjects ending in `(#number)` and the current
thrust repo's curated pre-work requests. It drops merge commits and filters the
first-parent patch to 2–15 non-test files and at most 1,500 edited lines. The base
checkout supplies the brief and architecture facts. The diff only supplies reward
evidence and filenames to redact. Repeat mining for each authorized repo, using
the same canonical repository ID for all its clones. The hash puts roughly a
quarter of repos in `heldout/`, with every task of that repo in the same split.
Each JSONL row is self-contained and includes both request variants. For a
full experiment, collect 500–2,000 tasks across thrust and 20–40 additional TS,
Python and Go repositories. Only the portable `train/` and `heldout/` folders are
required on the cluster.

## Stage 0

Use a native Claude Code executable authenticated through the user's subscription.
`CLAUDE_BIN` can select the binary. Both generation and reflection run with tools
disabled. GEPA uses the vector as Pareto objectives and selects the prompt on
normalized mode-weighted reward after the validity gate. The validation
fold is drawn only from the training split and stays fixed when the budget
increases. The default runs one Claude session at a time and drafts one plan per
example, then scores that plan locally under all four mode weights. Each example
uses the mean normalized mode reward. Use `--mode-specific` to make each mode
its own generation and evaluation example. Session concurrency affects launcher
wall time and rate-limit pressure. Worker startup, critical path and merge costs
belong to the planned execution and can be estimated offline with `speedup.py`.
Its `cost×` column prices tokens by the models in `.thrust/settings.json` `tiers`.
Each score carries `costVersion`. Version 3 charges 1.8 minutes of work per changed
file and 0.68 minutes of spin-up per task (both measured), and half of a conflicting
task's minutes as rework (assumed). Its `crit` term compares `boardMinutes` with
`singleMinutes`, one plain agent doing the same work, so a plan that is no faster
than one agent earns no speed reward. Merge gates are not in either number.
Scalars from different versions do not compare: rescore both sides first.

`--max-evals` is cumulative and GEPA checks it at iteration boundaries.
`--max-claude-calls` is a separate cumulative cap that includes reflections and
failed attempts. The cache reuses completed responses after interruptions. Raise
the budget with the same `--out` to resume. Use a new output directory when
changing the dataset, seed, models, effort, evaluation code or mode policy. For
a pre-queue checkpoint, use its existing `gepa-prompt.md` to seed a new run. Use a
dedicated CPU Slurm job and `gepa.sbatch` on HiPerGator.

`usage-summary.json` totals draft and reflection usage, including the CLI's
separate cache-token fields. Attempts that return no usage are counted separately.
The CLI's reported USD figure is an estimate. Summed session time measures work
across sessions and can exceed elapsed wall time with multiple jobs.

```sh
uv run --with-requirements tools/planner-opt/requirements.txt python tools/planner-opt/optimize.py optimize \
  --dataset dataset --seed tools/planner-opt/seed.md --out stage0 --thrust /absolute/path/to/thrust \
  --max-evals 30 --max-claude-calls 24 --validation-tasks 4 --model sonnet --reflection-model sonnet --effort low
uv run --with-requirements tools/planner-opt/requirements.txt python tools/planner-opt/optimize.py collect \
  --dataset dataset --prompt stage0/gepa-prompt.md --out stage0 --thrust /absolute/path/to/thrust --split train --samples 4
uv run --with-requirements tools/planner-opt/requirements.txt python tools/planner-opt/optimize.py collect \
  --dataset dataset --prompt stage0/gepa-prompt.md --out stage0 --thrust /absolute/path/to/thrust --split heldout
```

The collection includes the planner input, completion and vector. SFT picks the
best valid plan for a task and mode. DPO pairs it with a strictly lower-scoring
completion. Held-out collection uses both the raw and stripped request for each mode.

For a small paired comparison, run held-out collection twice with the same
prompt, model and `--limit`. Add `--mode-neutral` on one run. Compare
`baseline.jsonl` with `baseline-mode-neutral.jsonl` and use their corresponding
`*-usage.json` summaries for provider-reported token counts. Use a fresh output
directory for each prompt or model configuration. `--path-hints N` is an
independent retrieval experiment from the base snapshot. Set it consistently
on `optimize` and `collect` when comparing that configuration.

Use the shared simulator to generate training targets from historical writes
that the brief names. This selection uses the historical landing as supervision.
Shared associated tests are checks. An actual test edit appears in the write
scope when it is among the selected historical writes. The preview reports how
many tasks had eligible paths. `--split heldout` scores the same construction for
review. `--oracle` provides an upper bound using the full landing, and SFT/DPO
reject those rows and the older `simulated_replay` exports. Regenerate earlier
`sim-rollouts` exports to get the revised scopes and grouping.

```sh
python tools/planner-rl/simulate.py --dataset dataset --prompt tools/planner-opt/seed.md \
  --out sim-rollouts.jsonl --thrust /absolute/path/to/thrust
```

## Deterministic drafts for Claude and Codex

Use `thrust plan prompt` to surface likely files, then inspect the request and
checkout to confirm existing and new write paths. Save evidence in this shape.
Each `dependsOn` entry points from a consumer to its prerequisites.
Optional `estimates` give `low`, `mode` and `high` minutes per confirmed path. A
group's estimate is their sum, and a group with any path missing one gets no
estimate, so `thrust plan route` uses its calibrated priors.

```json
{
  "request": "Update the schema and use it in the worker",
  "confirmedFiles": ["src/schema.py", "src/worker.py", "README.md"],
  "testEdits": {"src/schema.py": ["tests/test_schema.py"]},
  "checks": {"src/schema.py": ["pytest tests/test_schema.py"]},
  "dependsOn": {"src/worker.py": ["src/schema.py"]},
  "estimates": {"src/schema.py": {"low": 8, "mode": 15, "high": 30}}
}
```

```sh
thrust plan score --export-facts --json > facts.json
python tools/planner-rl/draft_plan.py evidence.json --facts facts.json
python tools/planner-rl/draft_plan.py evidence.json --facts facts.json --plan parallel > parallel.json
```

Use `--plan single` for the single-session draft. The helper anchors root file
scopes and shares the simulator's grouping rule for writes with common ownership
or strong historical coupling. A dependency-only chain can still appear in the
grouped candidate. Use `plan route` to measure whether the DAG has enough
concurrency to justify extra sessions. If combining paths creates a cycle, the
helper returns the single-session option.

Replace generic acceptance and checks with behavior-driven criteria, add shared
interface contracts and realistic estimates, and run `thrust plan check`,
`thrust plan lint` and `thrust plan route`. Compare the expected elapsed time
and tokens before choosing a plan. A live run is needed to measure first-pass
quality, elapsed time and worker token spend.

When the forecast favors a single session but the work needs separate checkpoints,
preview `thrust plan apply plan.json --keep-tasks`. Carry that flag through apply.
Use `thrust run --board <id> --workers 1` to queue the graph sequentially or
`--workers 2 --adaptive-route shadow` to record live forecasts before enabling
`--adaptive-route on`. See [adaptive routing](../../docs/operations.md#adaptive-routing).

## Training

The Python lock pins TRL `1.21.0.dev0` by commit. LoRA targets all linear layers.
SFT explicitly masks the prompt and teaches the end-of-turn token. DPO uses beta
0.1. GRPO uses DAPO with beta 0, 8 completions of at most 6,144 tokens, colocated
vLLM and masked truncations. Each mode has separate reward columns so TRL applies
the mode's weights after `normalize_then_sum` normalizes each term.

For a 10-step local smoke run, install with `uv sync --project tools/planner-rl --locked`
and run each trainer with `--smoke` and its usual input paths. The smoke uses
Qwen3-0.6B, the smallest Qwen3 model. Use `--help` on a trainer for its arguments.

For full training, build the release scorer on HiPerGator or stage a matching
Linux CI binary. Stage your authorized dataset, GEPA prompt and rollout files
under `/blue/<group>/$USER/thrust-rl`. Keep the binary there as `thrust`. All
checkpoints, logs and model caches also stay under that directory.

Once the inputs are staged, pin them with the commit the binary was built from:

```sh
python tools/planner-rl/freeze.py write --root "$THRUST_RL_ROOT" --commit <sha>
python tools/planner-rl/freeze.py check --root "$THRUST_RL_ROOT"
```

`write` records the SHA-256 of `thrust`, `gepa-prompt.md` and every file under
`dataset/` and, when present, `dataset-waves/` in `freeze.json`. It replaces an
existing manifest only with `--force`. `run_stage.sh` runs `check` before every
stage, which exits 2 and names each changed, missing or added file, or stops when
there is no manifest. A dataset that `THRUST_RL_DATASET` places elsewhere is not
covered, and neither are the rollout or baseline files.

```sh
module load conda
conda env create -f tools/planner-rl/environment.yml
conda activate thrust-planner-bootstrap
export THRUST_RL_ROOT="/blue/${THRUST_RL_GROUP:?Set the allocation group}/$USER/thrust-rl"
export UV_PROJECT_ENVIRONMENT="$THRUST_RL_ROOT/venv"
uv sync --project tools/planner-rl --locked --extra gpu
sinfo -N -o '%P %N %G %f'
```

Set `SLURM_ACCOUNT`, `SLURM_QOS`, `THRUST_RL_PARTITION`, `THRUST_RL_GRES` (A100
80GB or B200), `THRUST_RL_STEPS` and optionally `THRUST_RL_WALLTIME` and
`THRUST_RL_REVISION` in the login shell. Select names from the allocation and
`sinfo` output. Jobs run one trainer process on one GPU. Start with
`THRUST_RL_MODEL=Qwen/Qwen3-4B`, then repeat the validated recipe for Qwen3-8B.
Adjust the step budget for each stage.

```sh
bash tools/planner-rl/slurm/submit_chain.sh sft 3
THRUST_RL_EVAL_STAGE=sft bash tools/planner-rl/slurm/submit_chain.sh eval 1
bash tools/planner-rl/slurm/submit_chain.sh dpo 3
bash tools/planner-rl/slurm/submit_chain.sh grpo 3
THRUST_RL_EVAL_STAGE=grpo bash tools/planner-rl/slurm/submit_chain.sh eval 1
```

Run the stages in order after the preceding stage and any required gate finish.
Submission waits for two free GPUs in the group allocation and selected partition.
Each scheduled stage checks capacity again before model initialization and exits
with status 75 if it would consume the reserve. Rerun a capacity-limited stage
through `submit_chain.sh` when it is ready to continue.
Set `THRUST_RL_EVAL_RETRY_FROM` to a complete evaluation for the same adapter
and prompt to retry only token-limit truncations with a repeated-sequence guard.
The new file retains every task, mode, and request variant for gate comparison.

For an offline A/B with two installed Ollama model tags, use the same held-out
snapshot, planner instructions, and generation limits for both arms.

```sh
python tools/planner-rl/local_ab.py --dataset dataset --prompt tools/planner-opt/seed.md \
  --thrust /absolute/path/to/thrust --out local-ab --baseline qwen2.5:7b \
  --candidate qwen3:4b --mode default --mode turbo
```

Use `--schema tools/planner-rl/replay-plan.schema.json` to constrain both models
to the same core plan fields. The replay scorer still checks the result.

`eval.py generate` also accepts a base model without an adapter. Add
`--path-hints 32` for a prompt with request-matched paths from the base checkout.
Compare the two prompts on the same held-out cases with `--compare-prompts
--report-only`.
Chains use `afterany`, checkpoint every `THRUST_RL_SAVE_STEPS` and request a final
checkpoint ten minutes before the time limit. Resumes use the most recent
completed checkpoint and require identical run options. TensorBoard reads
`$THRUST_RL_ROOT/runs`. GRPO logs each reward term, valid-plan rate, mean task
count and `FAKE_EDGE` rate among valid plans. Increases over the first interval with valid plans greater
than 2 tasks or 0.20 in edge rate save a checkpoint and stop the chain. They can
be set with `--task-drift` and `--fake-edge-drift` on the trainer.

## Promotion gates and local serving

SFT must pass more than 95% valid plans with zero truncations on held-out repos.
GRPO must beat the Stage 0 baseline in every mode on both request variants. The
report includes paired vector deltas and Pareto wins/losses. It checks for a
positive lower confidence bound on the mode-weighted gain, using a paired
repository bootstrap, with no loss in validity and more Pareto wins than losses.

For live A/B, map task IDs from a thrust eval corpus to held-out task IDs with
identical requests and base snapshots. Use at least six distinct tasks. Run
`eval.py live-inputs` with that JSON mapping, candidate and GEPA baseline JSONL,
and a mode. It writes a pair of fixed-plan eval arms. Run the existing harness
with those arms and the mapped tasks using `cargo xtask eval --arms ... --fingerprint
baseline,candidate --budget ...`. Then use `eval.py live-gate --cells ... --deltas
.../tier2-deltas.json --out live-gate.json`. The live gate checks first-pass rate,
speedup, observed merge collisions and Spearman correlation between Tier 2
reward gain and live speedup. Refit the simulation priors and repeat evaluation
if correlation is zero or negative.

To compare two planner prompts before any planner is trained, `eval.py fixture-inputs --fixture
tools/bench/fixtures/board-w10 --thrust <exe> --candidate-prompt <file> --out <dir>` plans one
bench fixture with each prompt and writes the same eval inputs. The planning sessions use your
Claude login and cost money; `planning.json` has the total. On Windows set `CLAUDE_BIN` to the
native `claude.exe`. Prompts to try live in `tools/planner-opt`.

After separate approval to produce deployable weights, `export_adapter.py`
merges LoRA locally given passing GRPO and live gate reports. Set `--llama-cpp`
and `--llama-quantize` to convert and quantize it to GGUF with your llama.cpp
build. Serve the GGUF with llama.cpp or Ollama on loopback. Use
`THRUST_PLANNER_PROMPT_FILE` to select the GEPA instructions for `plan prompt`.
Set `THRUST_PLANNER_SIDECAR=http://127.0.0.1:8080` and, if needed,
`THRUST_PLANNER_SIDECAR_MODEL` to match the served model name. The optional
`THRUST_PLANNER_SIDECAR_MODE=rerank_n` scores multiple drafts by structure and
verification. `THRUST_PLANNER_SIDECAR_N` defaults to three and
`THRUST_PLANNER_SIDECAR_TIMEOUT_SECS` defaults to 30 seconds for the entire call.
`THRUST_PLANNER_EXEC_MODE` selects a mode for the sidecar prompt. A second invalid
reply or timeout returns control to the normal brief or mechanical repair. The
CLI only writes a repaired draft when called with `plan repair --write`.

## TODO

- Add model tier choice to the training reward, once the board has recorded enough
  Sonnet task outcomes (first-pass rate by tier) to calibrate it. A reward built only on
  plan text would teach the planner a fixed rule, not whether the cheaper model passes.
  `simulate.py` also marks every simulated task `standard` and would need to vary it.
