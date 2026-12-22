#!/usr/bin/env bash
#SBATCH --job-name=thrust-eval
#SBATCH --cpus-per-task=8
#SBATCH --mem=64G
set -euo pipefail
exec bash "${THRUST_RL_CODE:?}/slurm/run_stage.sh" eval
