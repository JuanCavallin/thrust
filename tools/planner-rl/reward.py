"""Portable protocol shared by GEPA, training, and held-out evaluation."""

from collections import Counter
import json
import math
import os
import re
import subprocess

MODES = ("default", "overnight", "thrifty", "turbo")
TERMS = ("validity", "coverage", "seams", "verifiability", "crit", "tax")


def read_jsonl(path):
    paths = sorted(path.glob("*.jsonl")) if path.is_dir() else [path]
    rows = []
    for file in paths:
        with file.open(encoding="utf-8") as stream:
            rows.extend(json.loads(line) for line in stream if line.strip())
    if not rows:
        raise ValueError(f"No rows in {path}")
    return rows


def write_jsonl(path, rows):
    with path.open("w", encoding="utf-8", newline="\n") as stream:
        for row in rows:
            stream.write(json.dumps(row, ensure_ascii=False) + "\n")


def corpus(dataset, split):
    rows = read_jsonl(dataset / split)
    if any(row["schema"] != 1 or row["split"] != split for row in rows):
        raise ValueError(f"Unexpected schema or split in {dataset / split}")
    if len({row["id"] for row in rows}) != len(rows):
        raise ValueError(f"Duplicate task IDs in {dataset / split}")
    return rows


def path_terms(text):
    text = re.sub(r"(?<=[a-z0-9])(?=[A-Z])", " ", text)
    return {word.removesuffix("s") for word in re.findall(r"[a-z]{3,}", text.lower())}


def repo_path_hints(task, brief, variant, limit):
    files = task["facts"].get("files") or ()
    request_key = "raw_request" if variant == "raw" else "request"
    request = task.get(request_key) or brief.partition("## Request\n")[2].partition("\n## ")[0]
    query = path_terms(request)
    paths = {path: path_terms(path.rsplit(".", 1)[0]) for path in files}
    frequency = Counter(term for terms in paths.values() for term in terms)
    ranked = []
    for path, words in paths.items():
        shared = words & query
        if not shared or path in brief:
            continue
        basename = path_terms(path.rsplit("/", 1)[-1].rsplit(".", 1)[0])
        score = sum(math.log1p(len(paths) / frequency[word]) * (2 if word in basename else 1)
                    for word in sorted(shared))
        ranked.append((-score, path))
    return [path for _, path in sorted(ranked)[:limit]]


def prompt_for(instructions, task, mode, variant="stripped", *, path_hints=0):
    brief = task["raw_brief"] if variant == "raw" else task["brief"]
    if path_hints:
        hints = repo_path_hints(task, brief, variant, path_hints)
        if hints:
            brief += ("\n\n## Related paths present in the base checkout\n"
                      "Use these paths only where they fit the request.\n"
                      + "\n".join(f"- `{path}`" for path in hints))
    return (
        (f"Execution mode: {mode}\n\n" if mode else
         "Draft one mode-neutral plan. Preserve safe independent work; execution policy is scored separately.\n\n")
        + f"{instructions.strip()}\n\n"
        f"{brief.strip()}\n\nReturn only one complete thrust plan as JSON."
    )


def completion_text(reply):
    """Accept bare JSON or a single Markdown JSON fence."""
    text = reply.strip()
    if text.startswith(("```json\n", "```\n")) and text.endswith("```"):
        return text.split("\n", 1)[1][:-3].strip()
    return text


def score_batch(rows, thrust=None):
    binary = thrust or os.environ.get("THRUST_BIN", "thrust")
    result = subprocess.run(
        [str(binary), "plan", "score", "--reward", "--batch", "-", "--json"],
        input="".join(json.dumps(row) + "\n" for row in rows),
        capture_output=True,
        encoding="utf-8",
        check=True,
        timeout=300,
    )
    scores = [json.loads(line) for line in result.stdout.splitlines() if line.strip()]
    if len(scores) != len(rows):
        raise RuntimeError(f"thrust returned {len(scores)} scores for {len(rows)} rows")
    return scores


def reward_input(task, mode, completion):
    return {
        "mode": mode,
        "completion": completion,
        "changed": task["changed"],
        "facts": task["facts"],
    }


def functions_and_weights(thrust, eos_id):
    """One reward per term and mode, with TRL applying weights after normalization.

    Inactive mode columns are constant zero within each generation group.
    Keeping the weights in TRL matters because scaling a term before group
    normalization cancels it.
    """
    weights = score_batch([{"completion": "", "mode": mode} for mode in MODES], thrust)
    cached_args = None
    scores = None

    def make_reward(mode, term):
        def reward(completions, completion_ids, task_json, mode_id, log_metric, **_):
            nonlocal cached_args, scores
            args = (completions, completion_ids, task_json, mode_id)
            if cached_args is None or not all(a is b for a, b in zip(args, cached_args)):
                rows = [
                    reward_input(json.loads(task), m, completion_text(text) if ids and ids[-1] == eos_id else "")
                    for task, m, text, ids in zip(task_json, mode_id, completions, completion_ids, strict=True)
                ]
                scores = score_batch(rows, thrust)
                cached_args = args
                valid = [s for s in scores if s["valid"]]
                log_metric("planner/valid_rate", len(valid) / len(scores))
                if valid:
                    log_metric("planner/mean_tasks", sum(s["tasks"] for s in valid) / len(valid))
                    log_metric("planner/fake_edge_rate", sum(s["fakeEdges"] > 0 for s in valid) / len(valid))
                for key in TERMS:
                    log_metric(f"planner/{key}", sum(s["vector"][key] for s in scores) / len(scores))
            return [s["vector"][term] if m == mode else 0.0 for m, s in zip(mode_id, scores, strict=True)]

        reward.__name__ = f"{mode}_{term}"
        return reward

    return (
        [make_reward(mode, term) for mode in MODES for term in TERMS],
        [score["weights"][term] for score in weights for term in TERMS],
    )
