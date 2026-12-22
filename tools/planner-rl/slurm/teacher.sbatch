#!/usr/bin/env bash
#SBATCH --job-name=thrust-teacher
#SBATCH --cpus-per-task=16
#SBATCH --mem=200G
#SBATCH --signal=B:USR1@600
set -euo pipefail
exec bash "${THRUST_RL_CODE:?}/slurm/run_stage.sh" teacher
