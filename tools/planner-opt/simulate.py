"""Compatibility entry point for brief-visible training simulations."""

import argparse
from pathlib import Path

from optimize import corpus, sample_tasks
from simulate import export


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("dataset", "prompt", "out", "thrust"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--limit", type=int)
    args = parser.parse_args()
    if args.limit is not None and args.limit < 1:
        parser.error("--limit must be positive")
    tasks = corpus(args.dataset, "train")
    if args.limit:
        tasks = sample_tasks(tasks, args.limit)
    export(tasks, args.prompt.read_text(encoding="utf-8"), args.thrust,
           args.out / "simulated-rollouts.jsonl")
