#!/usr/bin/env bash
#SBATCH --job-name=thrust-gepa
#SBATCH --signal=B:USR1@900
set -euo pipefail

root=${THRUST_RL_ROOT:?Set the planner workspace}
run=${THRUST_GEPA_RUN:?Set the GEPA output directory}
code=${THRUST_GEPA_CODE:-$root/src/tools/planner-opt}
mkdir -p "$run"
options=()
if [[ -n ${THRUST_GEPA_MAX_CALLS:-} ]]; then
    options+=(--max-claude-calls "$THRUST_GEPA_MAX_CALLS")
fi
if [[ -n ${THRUST_GEPA_EFFORT:-} ]]; then
    options+=(--effort "$THRUST_GEPA_EFFORT")
fi
if [[ ${THRUST_GEPA_MODE_SPECIFIC:-0} == 1 ]]; then
    options+=(--mode-specific)
fi
exec flock --no-fork --nonblock "$run/job.lock" \
    "${THRUST_GEPA_PYTHON:-$run/venv/bin/python}" -u "$code/optimize.py" optimize \
    --dataset "${THRUST_GEPA_DATASET:-$root/dataset}" \
    --seed "${THRUST_GEPA_SEED:-$code/seed.md}" --out "$run" --thrust "$root/thrust" \
    --max-evals "${THRUST_GEPA_EVALS:?Set the cumulative evaluation budget}" \
    --validation-tasks "${THRUST_GEPA_VALIDATION_TASKS:-6}" \
    --jobs "${THRUST_GEPA_JOBS:-1}" --model "${THRUST_GEPA_MODEL:-opus}" \
    --reflection-model "${THRUST_GEPA_REFLECTION_MODEL:-opus}" \
    --path-hints "${THRUST_GEPA_PATH_HINTS:-0}" "${options[@]}"
