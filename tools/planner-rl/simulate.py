"""Simulated plans for SFT and DPO, built only from what the planner can see.

For each training task, the files of the landing that the brief itself names (the
architecture map or the Likely files section) are split into candidate plans: one task,
one task per directory, the same directories chained, and one task per file. Each is
scored by the deterministic thrust reward in every mode and written in the rollout format,
so SFT picks the best plan per (task, mode) among simulated, teacher and Opus rows and DPO
pairs it with a weaker one. A file the brief never shows is never a target, so the model
is not taught to name files it cannot know.
"""

import argparse
from collections import defaultdict
import json
from pathlib import Path, PurePosixPath
import re

from draft_plan import MAX_TASKS, components, preview_plan, scope_path
from reward import MODES, corpus, prompt_for, reward_input, score_batch

PATH_TOKEN = re.compile(r"[\w./-]+")


def visible(task, oracle=False):
    """Label brief-visible writes using historical outcomes for replay."""
    mentioned = {token.removeprefix("./").removesuffix(".")
                 for token in PATH_TOKEN.findall(task["brief"])}
    return sorted(path for path in set(task["changed"]) if oracle or path in mentioned)


def plan(task, scopes, chained=False):
    tests_for = task["facts"].get("testsFor", {})
    groups = []
    for index, files in enumerate(scopes, 1):
        tests = sorted({t for path in files for t in tests_for.get(path, [])})
        checks = tests or [path for path in files if "test" in path.lower()]
        groups.append({
            "key": f"t{index}",
            "writeScope": [scope_path(path) for path in files],
            "dependsOnKeys": [f"t{index - 1}"] if chained and index > 1 else [],
            "suggestedChecks": checks,
            "tier": "standard",
            "estimate": {"low": 5 * len(files), "mode": 10 * len(files), "high": 20 * len(files)},
        })
    request = task.get("request") or task["brief"].partition("## Request\n")[2].partition("\n## ")[0]
    return json.dumps(preview_plan(groups, request.strip()), ensure_ascii=False)


def strategies(task, oracle=False):
    files = visible(task, oracle)
    if not files:
        return []
    by_dir = defaultdict(list)
    for path in files:
        by_dir[str(PurePosixPath(path).parent)].append(path)
    groups = list(by_dir.values())
    out = [("single", plan(task, [files]))]
    if 2 <= len(groups) <= MAX_TASKS:
        out.append(("directory", plan(task, groups)))
        out.append(("serial", plan(task, groups, chained=True)))
    if 2 <= len(files) <= MAX_TASKS and len(files) != len(groups):
        out.append(("file", plan(task, [[path] for path in files])))
    parts = components(files, {}, task["facts"].get("churn", {}).get("pairs", []))
    if 2 <= len(parts) <= MAX_TASKS:
        out.append(("component", plan(task, parts)))
    return out


def export(tasks, instructions, thrust, out, *, split="train", oracle=False):
    rows, inputs = [], []
    for task in tasks:
        for strategy, completion in strategies(task, oracle):
            for mode in MODES:
                inputs.append(reward_input(task, mode, completion))
                rows.append({
                    "id": task["id"], "repo": task["repo"], "mode": mode, "variant": "stripped",
                    "split": split, "prompt": prompt_for(instructions, task, mode, "stripped"),
                    "completion": completion, "truncated": False,
                    "teacher": f"{'oracle' if oracle else 'sim'}:{strategy}",
                })
    if not rows:
        raise ValueError("No replay examples had eligible write paths")
    out.parent.mkdir(parents=True, exist_ok=True)
    tmp = out.with_suffix(".tmp")
    with tmp.open("w", encoding="utf-8", newline="\n") as stream:
        for start in range(0, len(rows), 512):
            scores = score_batch(inputs[start:start + 512], thrust)
            for row, reward in zip(rows[start:start + 512], scores, strict=True):
                row["reward"] = reward
                stream.write(json.dumps(row, ensure_ascii=False) + "\n")
    tmp.replace(out)
    valid = sum(1 for row in rows if row["reward"]["valid"])
    covered = len({row["id"] for row in rows})
    print(f"simulate: {len(rows)} plans for {covered}/{len(tasks)} tasks, {valid} valid -> {out}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dataset", type=Path, action="append", required=True)
    parser.add_argument("--prompt", type=Path, required=True)
    parser.add_argument("--thrust", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--split", choices=("train", "heldout"), default="train")
    parser.add_argument("--oracle", action="store_true",
                        help="plan every changed file: an upper bound for analysis, never training data")
    args = parser.parse_args()
    tasks = [task for root in args.dataset for task in corpus(root, args.split)]
    export(tasks, args.prompt.read_text(encoding="utf-8"), args.thrust, args.out,
           split=args.split, oracle=args.oracle)


if __name__ == "__main__":
    main()
