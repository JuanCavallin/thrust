#!/usr/bin/env bash
# Exit 75 when capacity is below the reserve.
set -euo pipefail

account=${SLURM_ACCOUNT:-${SLURM_JOB_ACCOUNT:?Set SLURM_ACCOUNT}}
qos=${SLURM_QOS:-${SLURM_JOB_QOS:?Set SLURM_QOS}}
partition=${THRUST_RL_PARTITION:-${SLURM_JOB_PARTITION:?Set THRUST_RL_PARTITION}}
gres=${THRUST_RL_GRES:?Choose a typed GPU GRES}
[[ $gres =~ ^gpu:([a-zA-Z0-9_]+):1$ ]] || { echo "Planner stages require one typed GPU" >&2; exit 2; }
gpu=${BASH_REMATCH[1]}
needed=${1:?Set the number of free GPUs required}

limits=$(sacctmgr -nP show qos where name="$qos" format=GrpTRES%200)
if [[ ! $limits =~ (^|,)gres/gpu=([0-9]+)(,|\||$) ]]; then
    echo "Could not read the GPU allocation for $qos" >&2
    exit 2
fi
limit=${BASH_REMATCH[2]}
(( limit >= 2 )) || { echo "$qos cannot fit a planner stage and its GPU reserve" >&2; exit 2; }

allocated=$(squeue -h -A "$account" -t R,CF,CG -O tres-alloc:300)
used=$(awk -F, '{
    for (i = 1; i <= NF; ++i) {
        sub(/^[[:space:]]+/, "", $i)
        if ($i ~ /^gres\/gpu=/) {
            sub(/^gres\/gpu=/, "", $i)
            total += $i
        }
    }
} END { print total + 0 }' <<< "$allocated")

nodes=$(sinfo -h -N -p "$partition" -t idle,mix -O 'gres:80,gresused:160')
free=$(awk -v prefix="gpu:$gpu:" '{
    if (index($1, prefix) == 1) {
        total = substr($1, length(prefix) + 1) + 0
        used = index($2, prefix) == 1 ? substr($2, length(prefix) + 1) + 0 : 0
        free += total - used
    }
} END { print free + 0 }' <<< "$nodes")
echo "Free GPUs: $((limit - used)) in $account, $free $gpu in $partition; need $needed"
(( limit - used >= needed && free >= needed )) || exit 75
