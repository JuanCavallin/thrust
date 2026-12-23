"""Report the goal metrics for scored plans: wall-time speedup, token ratio and coverage.

Reads any JSONL with a thrust `reward` per row (collect, teacher, eval generate output).
Costs follow `thrust_core::sim::CostModel::default()` unless overridden; wall time adds
setup and a merge gate per task to the critical path, and tokens add setup and rework
to the single-agent cost. A plan meets the goal when it is valid, reaches --target-speedup
and stays within --max-token-ratio.

cost_ratio is token_ratio priced by model: each task's tier picks a model from the `tiers`
in --settings (unmapped tiers run on --solo-model), weighted by the task's estimate. It
compares list prices only, not whether the cheaper model passes first time.
"""

import argparse
from collections import defaultdict
import json
import math
from pathlib import Path
import statistics

from reward import completion_text, read_jsonl

# List price, USD per MTok of base input, from platform.claude.com/docs/en/about-claude/pricing
# (read 2026-12-22). Opus and Sonnet 5.x keep this ratio for output and cache tokens too.
PRICES = {
    "claude-opus-5-6": 4.0, "claude-opus-5-5": 4.0,
    "claude-sonnet-5-6": 2.0, "claude-sonnet-5-5": 2.0,
    "claude-haiku-5-5": 0.1,
}
ALIASES = {"opus": "claude-opus-5-6", "sonnet": "claude-sonnet-5-6", "haiku": "claude-haiku-5-5"}
SETTINGS = Path(__file__).resolve().parents[2] / ".thrust" / "settings.json"


def price(model):
    return PRICES[ALIASES.get(model, model)]


def price_factor(completion, tiers, solo_model):
    """The plan's price per token relative to running all of it on `solo_model`."""
    total = weighted = 0.0
    for task in json.loads(completion_text(completion)).get("tasks", []):
        minutes = (task.get("estimate") or {}).get("mode") or 1
        model = (tiers.get(task.get("tier")) or {}).get("model") or solo_model
        total += minutes
        weighted += minutes * price(model)
    return weighted / (total * price(solo_model)) if total else 1.0


# Spin-up minutes in `taxMinutes` before the reward carried `costVersion` and `reworkMinutes`.
V1_SPINUP_MIN = 0.5


def rework_minutes(reward, tasks):
    if reward.get("reworkMinutes") is not None:
        return reward["reworkMinutes"]
    return max(0.0, (reward.get("taxMinutes") or 0.0) - V1_SPINUP_MIN * tasks)


def metrics(reward, cost):
    if not reward.get("valid"):
        return None
    solo = reward.get("soloMinutes") or 0.0
    critical = reward.get("criticalMinutes") or 0.0
    tasks = reward.get("tasks") or 1
    if solo <= 0 or critical <= 0:
        return None
    rework = rework_minutes(reward, tasks)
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
    # Measured on this repo's board runs, 2026-12-22: 11 sessions and 79 merges.
    parser.add_argument("--spinup-min", type=float, default=0.68)
    parser.add_argument("--spinup-tokens", type=float, default=85_027)
    parser.add_argument("--tokens-per-min", type=float, default=6_000)
    parser.add_argument("--settings", type=Path, default=SETTINGS,
                        help="settings file whose `tiers` price cost_ratio")
    parser.add_argument("--solo-model", default="claude-opus-5-6",
                        help="model of the single-agent baseline and of unmapped tiers")
    parser.add_argument("--merge-gate-min", type=float, default=4.7,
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
    tiers = {}
    if args.settings.exists():
        tiers = json.loads(args.settings.read_text(encoding="utf-8")).get("tiers") or {}
    cells = defaultdict(list)
    for row in rows:
        kind = "wave" if "/w" in row["id"] else "single"
        values = metrics(row["reward"], cost)
        if values:
            values["cost_ratio"] = values["token_ratio"] * price_factor(row["completion"], tiers, args.solo_model)
        cells[(kind, row["mode"])].append(values)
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
            "token_ratio": mean("token_ratio"), "cost_ratio": mean("cost_ratio"), "coverage": mean("coverage"), "tasks": mean("tasks"),
            "meets_goal": len(meets),
        }
    if args.json:
        print(json.dumps(report, indent=2))
        return
    print(f"{'cell':22} {'n':>4} {'valid':>6} {'plan×':>6} {'wall×':>6} {'max×':>6} {'tok×':>6} {'cost×':>6} {'cov':>6} {'tasks':>6} {'goal':>5}")
    for cell, r in report.items():
        fmt = lambda x: "-" if x is None else f"{x:.2f}"  # noqa: E731
        print(f"{cell:22} {r['plans']:>4} {r['valid_rate']:>6.2f} {fmt(r['plan_speedup']):>6} "
              f"{fmt(r['wall_speedup']):>6} {r['max_wall_speedup']:>6.2f} {fmt(r['token_ratio']):>6} "
              f"{fmt(r['cost_ratio']):>6} {fmt(r['coverage']):>6} {fmt(r['tasks']):>6} {r['meets_goal']:>5}")


if __name__ == "__main__":
    main()
