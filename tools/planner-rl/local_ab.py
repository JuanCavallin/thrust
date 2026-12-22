"""Compare two installed Ollama models on identical scored planner prompts."""

import argparse
import json
from pathlib import Path
import statistics
from urllib.request import Request, urlopen

from reward import MODES, completion_text, corpus, prompt_for, reward_input, score_batch


def ollama(path, payload=None):
    request = Request(
        f"http://127.0.0.1:11434/api/{path}",
        data=json.dumps(payload).encode() if payload is not None else None,
        headers={"Content-Type": "application/json"},
    )
    with urlopen(request, timeout=600) as response:
        return json.load(response)


def evaluate(name, tasks, instructions, args, path):
    rows = []
    total = len(tasks) * len(args.mode)
    with path.open("x", encoding="utf-8", newline="\n") as output:
        for task in tasks:
            cases = []
            for mode in args.mode:
                prompt = prompt_for(instructions, task, mode)
                response = ollama("chat", {
                    "model": name, "messages": [{"role": "user", "content": prompt}],
                    "format": getattr(args, "response_format", "json"), "stream": False, "think": False,
                    "options": {"temperature": 0, "seed": 42, "num_ctx": args.context,
                                "num_predict": args.max_completion},
                    "keep_alive": 0 if len(rows) + len(cases) + 1 == total else "5m",
                })
                cases.append({
                    "id": task["id"], "repo": task["repo"], "split": "heldout",
                    "mode": mode, "variant": "stripped", "prompt": prompt,
                    "completion": completion_text(response["message"]["content"]),
                    "truncated": response.get("done_reason") == "length",
                    "inference_seconds": (response.get("prompt_eval_duration", 0)
                                          + response.get("eval_duration", 0)) / 1e9,
                    "tokens": response.get("eval_count", 0),
                })
            scores = score_batch([
                reward_input(task, row["mode"], "" if row["truncated"] else row["completion"])
                for row in cases
            ], args.thrust)
            for row, score in zip(cases, scores, strict=True):
                row["reward"] = score
                rows.append(row)
                output.write(json.dumps(row, ensure_ascii=False) + "\n")
            output.flush()
            print(f"{name}: {len(rows)}/{total} cases", flush=True)
    return rows


def normalized(row):
    score = row["reward"]
    return score["scalar"] / sum(score["weights"].values())


def summarize(rows):
    return {
        "valid": sum(row["reward"]["valid"] for row in rows),
        "truncations": sum(row["truncated"] for row in rows),
        "normalized_reward": statistics.mean(map(normalized, rows)),
        "coverage": statistics.mean(row["reward"]["vector"]["coverage"] for row in rows),
        "median_inference_seconds": statistics.median(row["inference_seconds"] for row in rows),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("dataset", "prompt", "thrust", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--baseline", required=True)
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--mode", action="append", choices=MODES)
    parser.add_argument("--context", type=int, default=8192)
    parser.add_argument("--max-completion", type=int, default=1200)
    parser.add_argument("--schema", type=Path, help="Use the same JSON Schema constraint for both models")
    args = parser.parse_args()
    args.mode = args.mode or ["default"]
    if args.baseline == args.candidate or len(set(args.mode)) != len(args.mode):
        parser.error("Use two different model tags and unique modes")
    if not 0 < args.max_completion < args.context:
        parser.error("The completion limit must be positive and smaller than the context")
    args.response_format = json.loads(args.schema.read_text(encoding="utf-8")) if args.schema else "json"
    local = {model["name"]: model["digest"] for model in ollama("tags")["models"]}
    if not {args.baseline, args.candidate} <= local.keys():
        parser.error("Both model tags must already be installed locally")

    args.out.mkdir(parents=True, exist_ok=True)
    tasks = sorted(corpus(args.dataset, "heldout"), key=lambda task: task["id"])
    instructions = args.prompt.read_text(encoding="utf-8")
    baseline = evaluate(args.baseline, tasks, instructions, args, args.out / "baseline.jsonl")
    candidate = evaluate(args.candidate, tasks, instructions, args, args.out / "candidate.jsonl")
    report = {"pairs": len(baseline), "arms": {}, "modes": {}}
    for name, rows in ((args.baseline, baseline), (args.candidate, candidate)):
        report["arms"][name] = {"digest": local[name], **summarize(rows)}
    for mode in args.mode:
        deltas = [
            normalized(new) - normalized(old)
            for old, new in zip(baseline, candidate, strict=True) if old["mode"] == mode
        ]
        report["modes"][mode] = {
            "pairs": len(deltas), "mean_reward_delta": statistics.mean(deltas),
            "candidate_wins": sum(delta > 0 for delta in deltas),
            "baseline_wins": sum(delta < 0 for delta in deltas),
        }
    (args.out / "summary.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2), flush=True)


if __name__ == "__main__":
    main()
