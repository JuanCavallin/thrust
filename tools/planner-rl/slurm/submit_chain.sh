#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 2 || ! $1 =~ ^(sft|dpo|grpo|eval|teacher)$ || ! $2 =~ ^[1-9][0-9]*$ ]]; then
    echo "Usage: submit_chain.sh <sft|dpo|grpo|eval|teacher> <n-jobs>" >&2
    exit 2
fi
stage=$1
count=$2
dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
export THRUST_RL_CODE=${THRUST_RL_CODE:-$(dirname -- "$dir")}
export THRUST_RL_ROOT=${THRUST_RL_ROOT:-/blue/${THRUST_RL_GROUP:?Set your /blue group}/$USER/thrust-rl}
mkdir -p "$THRUST_RL_ROOT/logs"

settings=(
    --parsable
    --account "${SLURM_ACCOUNT:?Set SLURM_ACCOUNT}"
    --qos "${SLURM_QOS:?Set SLURM_QOS}"
    --partition "${THRUST_RL_PARTITION:?Choose a partition using sinfo}"
    --gres "${THRUST_RL_GRES:?Choose the A100 80GB or B200 GRES using sinfo}"
    --time "${THRUST_RL_WALLTIME:-1-00:00:00}"
    --output "$THRUST_RL_ROOT/logs/$stage-%j.out"
    --error "$THRUST_RL_ROOT/logs/$stage-%j.err"
)
while true; do
    capacity=0
    bash "$dir/gpu_capacity.sh" 2 || capacity=$?
    (( capacity != 0 )) || break
    (( capacity == 75 )) || exit "$capacity"
    sleep 60
done

dependency=()
for ((i = 1; i <= count; i++)); do
    submission=$(sbatch "${settings[@]}" "${dependency[@]}" "$dir/$stage.sbatch")
    job=${submission%%;*}
    [[ $job =~ ^[0-9]+$ ]] || { echo "Unexpected sbatch reply: $submission" >&2; exit 1; }
    printf '%s\n' "$job"
    dependency=(--dependency "afterany:$job")
done
