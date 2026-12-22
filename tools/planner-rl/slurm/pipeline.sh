#!/usr/bin/env bash
# Drive the training stages one job at a time, keeping one group GPU free.
# Usage: pipeline.sh <stage>...   stages: teacher sft eval-sft dpo grpo eval-grpo
# Run it inside a long CPU-only job (see pipeline.sbatch) or under nohup on a login node.
# A stage that times out resumes from its checkpoint in the next job, up to THRUST_RL_ATTEMPTS.
set -euo pipefail
dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
export THRUST_RL_CODE=${THRUST_RL_CODE:-$(dirname -- "$dir")}
export THRUST_RL_ROOT=${THRUST_RL_ROOT:?Set THRUST_RL_ROOT}
source "$dir/gpu_gate.sh"
# The driver's own job settings must not leak into the jobs it submits.
unset SLURM_MEM_PER_NODE SLURM_MEM_PER_CPU SLURM_MEM_PER_GPU SLURM_CPUS_PER_TASK SLURM_NTASKS \
    SLURM_NPROCS SLURM_TRES_PER_TASK SLURM_TIMELIMIT SLURM_JOB_NAME
model=${THRUST_RL_MODEL:-Qwen/Qwen3-4B}
run="$THRUST_RL_ROOT/runs/${model##*/}"
attempts=${THRUST_RL_ATTEMPTS:-4}
mkdir -p "$THRUST_RL_ROOT/logs" "$run"

log() { echo "pipeline[${model##*/}] $(date -Is) $*"; }

done_marker() {
    case $1 in
        teacher) echo "$THRUST_RL_ROOT/teacher.done" ;;
        eval-sft) echo "$run/sft/gate-passed.json" ;;
        eval-grpo) echo "$run/grpo/gate-passed.json" ;;
        *) echo "$run/$1/_SUCCESS" ;;
    esac
}

submit() {
    local stage=$1 script gpus extra=()
    # Training fits any listed partition (an empty type takes whichever GPU frees first);
    # the teacher's weights need its own, larger GPUs.
    local partition=${THRUST_RL_PARTITION:?Set THRUST_RL_PARTITION} type=${THRUST_RL_GPU_TYPE-b200}
    case $stage in
        teacher)
            script=teacher; gpus=${THRUST_RL_TEACHER_GPUS:-2}
            partition=${THRUST_RL_TEACHER_PARTITION:-$partition}
            type=${THRUST_RL_TEACHER_GPU_TYPE-$type}
            extra=(--time "${THRUST_RL_TEACHER_WALLTIME:-12:00:00}") ;;
        eval-*) script=eval; gpus=1; extra=(--export "ALL,THRUST_RL_EVAL_STAGE=${stage#eval-}") ;;
        *)
            script=$stage; gpus=1
            local steps_var="THRUST_RL_STEPS_${stage^^}" default_steps
            case $stage in sft) default_steps=2600 ;; dpo) default_steps=1300 ;; *) default_steps=300 ;; esac
            extra=(--export "ALL,THRUST_RL_STEPS=${!steps_var:-$default_steps}") ;;
    esac
    gpu_wait "$gpus"
    sbatch --parsable --account "$SLURM_ACCOUNT" --qos "$SLURM_QOS" \
        --partition "$partition" \
        --gres "gpu:${type:+$type:}$gpus" --time "${THRUST_RL_WALLTIME:-1-00:00:00}" \
        --output "$THRUST_RL_ROOT/logs/$stage-%j.out" --error "$THRUST_RL_ROOT/logs/$stage-%j.err" \
        "${extra[@]}" "$dir/$script.sbatch"
}

wait_job() {
    local job=$1 state
    while true; do
        state=$(sacct -j "$job" -X -n -P -o State,ExitCode 2>/dev/null | head -1)
        case ${state%%|*} in
            ""|PENDING|RUNNING|CONFIGURING|REQUEUED|RESIZING|SUSPENDED|COMPLETING) sleep 120 ;;
            *) echo "$state"; return 0 ;;
        esac
    done
}

merge_rollouts() {
    # SFT and DPO read one file: subscription, simulated, then teacher rollouts.
    local out="$THRUST_RL_ROOT/rollouts.jsonl" parts=()
    for part in "$THRUST_RL_ROOT"/opus-rollouts*.jsonl "$THRUST_RL_ROOT"/sim-rollouts*.jsonl \
            "$THRUST_RL_ROOT/teacher-rollouts.jsonl"; do
        [[ -s $part ]] && parts+=("$part")
    done
    (( ${#parts[@]} )) || { log "no rollouts to train on"; exit 1; }
    cat "${parts[@]}" > "$out.tmp" && mv "$out.tmp" "$out"
    log "rollouts: $(wc -l < "$out") rows from ${parts[*]}"
}

for stage in "$@"; do
    marker=$(done_marker "$stage")
    if [[ -e $marker ]]; then
        log "$stage already done"
        continue
    fi
    [[ $stage == sft ]] && merge_rollouts
    for ((attempt = 1; ; attempt++)); do
        job=$(submit "$stage")
        log "$stage attempt $attempt: job $job"
        result=$(wait_job "$job")
        log "$stage job $job ended: $result"
        if [[ $stage == teacher && ${result%%|*} == COMPLETED ]]; then
            touch "$marker"
        fi
        [[ -e $marker ]] && break
        if [[ ${result#*|} == 75:0 ]]; then
            log "$stage deferred by the GPU gate; retrying"
            ((attempt--))
            continue
        fi
        if (( attempt >= attempts )); then
            log "$stage failed after $attempt attempts; stopping"
            exit 1
        fi
    done
done
log "stages complete: $*"
