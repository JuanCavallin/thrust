#!/usr/bin/env bash
set -euo pipefail

stage=$1
root=${THRUST_RL_ROOT:?Set THRUST_RL_ROOT to /blue/<group>/$USER/thrust-rl}
model=${THRUST_RL_MODEL:-Qwen/Qwen3-4B}
revision=${THRUST_RL_REVISION:-main}
run="$root/runs/${model##*/}"
code=${THRUST_RL_CODE:?Set THRUST_RL_CODE to tools/planner-rl on HiPerGator}
python=${THRUST_RL_PYTHON:-$root/venv/bin/python}
# Stop before any stage if a pinned input changed or the manifest is missing.
"$python" "$code/freeze.py" check --root "$root"
mkdir -p "$run"
export THRUST_HPG=1
export HF_HOME="${HF_HOME:-$root/cache/huggingface}"
# Train split for teacher and GRPO, heldout split for the eval gates.
data=${THRUST_RL_DATASET:-$root/dataset}
export VLLM_CACHE_ROOT="${VLLM_CACHE_ROOT:-$root/cache/vllm}"
export SLURM_ACCOUNT=${SLURM_ACCOUNT:-${SLURM_JOB_ACCOUNT:-}} SLURM_QOS=${SLURM_QOS:-${SLURM_JOB_QOS:-}}
# Keep one group GPU free: a job that started into the last free GPU hands it back at once.
source "$code/slurm/gpu_gate.sh"
gpu_check

if [[ $stage == teacher ]]; then
    export PATH="$(dirname -- "$python"):$PATH"
    exec "$python" "$code/teacher.py" --dataset "$data" ${THRUST_RL_WAVES:+--dataset "$root/dataset-waves"} \
        --prompt "$root/gepa-prompt.md" --thrust "$root/thrust" \
        --out "${THRUST_RL_TEACHER_OUT:-$root/teacher-rollouts.jsonl}" \
        --model "${THRUST_RL_TEACHER:-Qwen/Qwen3-235B-A22B-Instruct-2507-FP8}" --samples "${THRUST_RL_SAMPLES:-8}"
fi

if [[ ${SLURM_JOB_ID:-} && ${THRUST_RL_GRES:-} ]]; then
    bash "$code/slurm/gpu_capacity.sh" 1
fi

if [[ $stage == eval ]]; then
    tested=${THRUST_RL_EVAL_STAGE:-grpo}
    [[ $tested == sft || $tested == dpo || $tested == grpo ]]
    [[ -f $run/$tested/_SUCCESS ]]
    # Keep per-attempt output files so a rerun can recover from a preemption.
    output="$run/$tested/heldout-${SLURM_JOB_ID}.jsonl"
    retry=()
    if [[ ${THRUST_RL_EVAL_RETRY_FROM:-} ]]; then
        retry=(--retry-from "$THRUST_RL_EVAL_RETRY_FROM")
    fi
    "$python" "$code/eval.py" generate --dataset "$data" \
        --model "$model" --revision "$revision" --adapter "$run/$tested/final" \
        --prompt "$root/gepa-prompt.md" --thrust "$root/thrust" --out "$output" \
        --batch-size "${THRUST_RL_EVAL_BATCH_SIZE:-8}" "${retry[@]}"
    flags=()
    if [[ $tested == grpo ]]; then
        flags+=(--baseline "$root/baseline.jsonl")
    fi
    gate="$run/$tested/gate-${SLURM_JOB_ID}.json"
    "$python" "$code/eval.py" compare --dataset "$data" --thrust "$root/thrust" \
        --candidate "$output" "${flags[@]}" --out "$gate"
    cp -- "$gate" "$run/$tested/gate-passed.json"
    exit 0
fi

flags=(--output "$run/$stage" --model "$model" --revision "$revision"
       --max-steps "${THRUST_RL_STEPS:?Set step count for this stage}"
       --save-steps "${THRUST_RL_SAVE_STEPS:-50}")
case "$stage" in
    sft) flags+=(--rollouts "$root/rollouts.jsonl") ;;
    dpo)
        [[ -f $run/sft/_SUCCESS ]]
        [[ -f $run/sft/gate-passed.json ]] || { echo "SFT held-out gate must pass before DPO" >&2; exit 1; }
        flags+=(--rollouts "$root/rollouts.jsonl" --init-adapter "$run/sft/final")
        ;;
    grpo)
        [[ -f $run/dpo/_SUCCESS ]]
        [[ -f $run/sft/gate-passed.json ]] || { echo "SFT held-out gate must pass before GRPO" >&2; exit 1; }
        flags+=(--dataset "$data" --prompt "$root/gepa-prompt.md"
                --thrust "$root/thrust" --init-adapter "$run/dpo/final")
        ;;
    *) echo "Unknown stage: $stage" >&2; exit 2 ;;
esac
exec 9>"$run/$stage.lock"
flock -n 9 || { echo "Training stage already running: $stage" >&2; exit 1; }
# run_stage is exec'ed by the batch script. Exec here keeps the trainer as the
# batch process that receives SLURM's B:USR1 signal.
exec "$python" "$code/train_$stage.py" "${flags[@]}"
