#!/usr/bin/env bash
#SBATCH --job-name=thrust-grpo
#SBATCH --cpus-per-task=8
#SBATCH --mem=96G
#SBATCH --signal=B:USR1@600
set -euo pipefail
exec bash "${THRUST_RL_CODE:?}/slurm/run_stage.sh" grpo
