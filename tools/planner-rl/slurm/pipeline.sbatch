#!/usr/bin/env bash
#SBATCH --job-name=thrust-pipeline
#SBATCH --cpus-per-task=1
#SBATCH --mem=2G
#SBATCH --time=4-00:00:00
# A CPU-only driver for pipeline.sh. Submit it with a QOS that has CPU and no GPU need,
# passing the stages as arguments: sbatch ... pipeline.sbatch teacher sft eval-sft dpo grpo eval-grpo
set -euo pipefail
exec bash "${THRUST_RL_CODE:?}/slurm/pipeline.sh" "$@"
