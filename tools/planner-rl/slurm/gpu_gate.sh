#!/usr/bin/env bash
# GPU headroom for the allocation group. Source it, then call:
#   gpu_limit       the QOS group GPU limit (GrpTRES gres/gpu)
#   gpu_in_use      GPUs allocated to running jobs of the account, every user
#   gpu_wait N      block until N more GPUs fit while one GPU stays free for the group
#                   (or, when N is the whole limit, until every GPU is free)
#   gpu_check       inside a job: exit 75 when this job's start left the group no free GPU
set -euo pipefail

: "${SLURM_ACCOUNT:?Set SLURM_ACCOUNT}"
: "${SLURM_QOS:?Set SLURM_QOS}"
GPU_POLL_SECS=${GPU_POLL_SECS:-300}

gpu_limit() {
    sacctmgr -nP show qos "$SLURM_QOS" format=GrpTRES | tr ',' '\n' | sed -n 's#^gres/gpu=##p' | head -1
}

gpu_in_use() {
    squeue -A "$SLURM_ACCOUNT" -h -t R,CF -O "tres-alloc:200" \
        | tr ',' '\n' | sed -n 's#^gres/gpu=##p' | awk '{s += $1} END {print s + 0}'
}

gpu_wait() {
    local need=$1 limit used
    limit=$(gpu_limit)
    [[ $limit =~ ^[0-9]+$ ]] || { echo "gpu_gate: no GPU limit for QOS $SLURM_QOS" >&2; return 1; }
    while true; do
        used=$(gpu_in_use)
        if (( need >= limit )); then
            (( used == 0 )) && return 0
        elif (( used + need <= limit - 1 )); then
            return 0
        fi
        echo "gpu_gate: $(date -Is) need $need, group uses $used of $limit; waiting ${GPU_POLL_SECS}s" >&2
        sleep "$GPU_POLL_SECS"
    done
}

gpu_check() {
    local limit used mine
    limit=$(gpu_limit)
    used=$(gpu_in_use)
    mine=${SLURM_GPUS_ON_NODE:-1}
    if (( mine < limit && used > limit - 1 )); then
        echo "gpu_gate: started with $used of $limit group GPUs in use; deferring" >&2
        exit 75
    fi
}
