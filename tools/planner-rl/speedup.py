"""Report the goal metrics for scored plans: wall-time speedup, token ratio and coverage.

Reads any JSONL with a thrust `reward` per row (collect, teacher, eval generate output).
Costs follow `thrust_core::sim::CostModel::default()` unless overridden; wall time adds
setup and a merge gate per task to the critical path, and tokens add setup and rework
to the single-agent cost. A plan meets the goal when it is valid, reaches --target-speedup
and stays within --max-token-ratio.
"""

import argparse
from collections import defaultdict
import json
import math
from pathlib import Path
import statistics

from reward import read_jsonl


def metrics(reward, cost):
    if not reward.get("valid"):
        return None
    solo = reward.get("soloMinutes") or 0.0
    critical = reward.get("criticalMinutes") or 0.0
    tasks = reward.get("tasks") or 1
    if solo <= 0 or critical <= 0:
        return None
    rework = max(0.0, (reward.get("taxMinutes") or 0.0) - cost.spinup_min * tasks)
    single_tokens = solo * cost.tokens_per_min + cost.spinup_tokens
    tokens = solo * cost.tokens_per_min + tasks * cost.spinup_tokens + rework * cost.tokens_per_min
    single_wall = solo + cost.spinup_min + cost.merge_gate_min
    # Merges land in batches of `merge_batch` tasks, each batch paying one gate.
    wall = critical + cost.spinup_min + rework + math.ceil(tasks / cost.merge_batch) * cost.merge_gate_min
    return {
        "plan_speedup": solo / critical,
        "wall_speedup": single_wall / wall,
        "token_ratio": tokens / single_tokens,
        "coverage": reward["vector"]["coverage"],
        "tasks": tasks,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("rows", type=Path, nargs="+")
    parser.add_argument("--spinup-min", type=float, default=0.5)
    parser.add_argument("--spinup-tokens", type=float, default=20_000)
    parser.add_argument("--tokens-per-min", type=float, default=6_000)
    parser.add_argument("--merge-gate-min", type=float, default=3.0,
                        help="minutes per merge gate run")
    parser.add_argument("--merge-batch", type=int, default=1, help="tasks landed per merge gate run")
    parser.add_argument("--target-speedup", type=float, default=10.0)
    parser.add_argument("--max-token-ratio", type=float, default=1.5)
    parser.add_argument("--best-of", action="store_true", help="keep each group's highest-scalar plan")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    cost = argparse.Namespace(spinup_min=args.spinup_min, spinup_tokens=args.spinup_tokens,
                              tokens_per_min=args.tokens_per_min, merge_gate_min=args.merge_gate_min,
                              merge_batch=max(1, args.merge_batch))

    rows = [row for path in args.rows for row in read_jsonl(path)]
    if args.best_of:
        best = {}
        for row in rows:
            key = (row["id"], row["mode"], row.get("variant", "stripped"))
            if key not in best or row["reward"]["scalar"] > best[key]["reward"]["scalar"]:
                best[key] = row
        rows = list(best.values())
    cells = defaultdict(list)
    for row in rows:
        kind = "wave" if "/w" in row["id"] else "single"
        cells[(kind, row["mode"])].append(metrics(row["reward"], cost))
    report = {}
    for (kind, mode), values in sorted(cells.items()):
        valid = [v for v in values if v]
        meets = [v for v in valid
                 if v["wall_speedup"] >= args.target_speedup and v["token_ratio"] <= args.max_token_ratio]
        mean = lambda key: round(statistics.mean(v[key] for v in valid), 3) if valid else None  # noqa: E731
        report[f"{kind}/{mode}"] = {
            "plans": len(values), "valid_rate": round(len(valid) / len(values), 3),
            "plan_speedup": mean("plan_speedup"), "wall_speedup": mean("wall_speedup"),
            "max_wall_speedup": round(max((v["wall_speedup"] for v in valid), default=0.0), 2),
            "token_ratio": mean("token_ratio"), "coverage": mean("coverage"), "tasks": mean("tasks"),
            "meets_goal": len(meets),
        }
    if args.json:
        print(json.dumps(report, indent=2))
        return
    print(f"{'cell':22} {'n':>4} {'valid':>6} {'plan×':>6} {'wall×':>6} {'max×':>6} {'tok×':>6} {'cov':>6} {'tasks':>6} {'goal':>5}")
    for cell, r in report.items():
        fmt = lambda x: "-" if x is None else f"{x:.2f}"  # noqa: E731
        print(f"{cell:22} {r['plans']:>4} {r['valid_rate']:>6.2f} {fmt(r['plan_speedup']):>6} "
              f"{fmt(r['wall_speedup']):>6} {r['max_wall_speedup']:>6.2f} {fmt(r['token_ratio']):>6} "
              f"{fmt(r['coverage']):>6} {fmt(r['tasks']):>6} {r['meets_goal']:>5}")


if __name__ == "__main__":
    main()
