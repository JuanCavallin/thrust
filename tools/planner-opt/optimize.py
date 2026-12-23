"""Tune the frontier planner via Claude Code subscription sessions."""

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import hashlib
import json
import os
from pathlib import Path
import random
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from threading import Event, Lock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "planner-rl"))
from reward import MODES, completion_text, corpus, prompt_for, reward_input, score_batch

API_ENV_PREFIXES = ("ANTHROPIC_", "CLAUDE_CODE_USE_", "AWS_BEARER_TOKEN_BEDROCK")


def claude(prompt, model, timeout=None, *, effort=None, record_usage=None):
    # Multi-feature (wave) plans can take several minutes to write.
    timeout = timeout or int(os.environ.get("THRUST_PLANNER_TIMEOUT_SECS", "240"))
    binary = os.environ.get("CLAUDE_BIN", "claude")
    executable = shutil.which(binary)
    # An auto-update replaces the executable in place: wait out a short gap.
    for _ in range(30):
        if executable:
            break
        time.sleep(10)
        executable = shutil.which(binary)
    if not executable or Path(executable).suffix.lower() in {".cmd", ".bat"}:
        raise RuntimeError("Set CLAUDE_BIN to the native Claude Code executable")
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(API_ENV_PREFIXES) and key not in {"CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT"}}
    # One turn in a new directory: no later call reads the cache, so don't pay to write it.
    env["DISABLE_PROMPT_CACHING"] = "1"
    command = [str(Path(executable).resolve()), "-p", "--model", model, "--tools", "", "--setting-sources", "",
               "--mcp-config", '{"mcpServers":{}}', "--strict-mcp-config",
               "--output-format", "json", "--max-turns", "1"]
    if effort:
        command.extend(("--effort", effort))
    with tempfile.TemporaryDirectory(prefix="thrust-gepa-") as cwd:
        result = subprocess.run(
            command,
            input=prompt, encoding="utf-8", capture_output=True,
            cwd=cwd, env=env, timeout=timeout,
        )
    try:
        data = json.loads(result.stdout)
    except json.JSONDecodeError as error:
        raise RuntimeError(f"Claude {model} returned no JSON (exit {result.returncode})") from error
    if record_usage:
        record_usage({key: data[key] for key in ("usage", "modelUsage", "total_cost_usd",
                                                 "duration_ms", "duration_api_ms") if key in data})
    if result.returncode or data.get("is_error") or data.get("subtype") != "success":
        message = (str(data.get("result", "")) + result.stderr).lower()
        if "limit" in message or "quota" in message:
            reason = "usage or rate limit"
        elif "auth" in message or "login" in message:
            reason = "authentication"
        else:
            reason = data.get("subtype")
        raise RuntimeError(f"Claude {model} failed ({reason}, exit {result.returncode})")
    return data["result"], data.get("stop_reason") == "max_tokens"


def generate(candidate, task, mode, variant, model, effort=None, path_hints=0):
    prompt = prompt_for(candidate, task, mode, variant, path_hints=path_hints)
    reply, truncated = claude(prompt, model, effort=effort)
    return prompt, completion_text(reply), truncated


class ClaudeQueue:
    """Persist completed responses and account for every attempted invocation."""

    def __init__(self, checkpoint, stopping, max_calls, effort):
        self.cache = checkpoint / "responses"
        self.usage = checkpoint / "usage"
        self.cache.mkdir(exist_ok=True)
        self.usage.mkdir(exist_ok=True)
        self.calls = len(list(self.usage.glob("*.json")))
        self.stopping = stopping
        self.max_calls = max_calls
        self.effort = effort
        self.lock = Lock()

    def call(self, prompt, model, kind):
        signature = json.dumps([model, self.effort, kind, prompt], ensure_ascii=False)
        key = hashlib.sha256(signature.encode()).hexdigest()
        path = self.cache / f"{key}.json"
        if path.exists():
            return json.loads(path.read_text(encoding="utf-8"))
        record = {"model": model, "kind": kind, "key": key, "status": "started"}
        with self.lock:
            if self.stopping.is_set():
                raise RuntimeError("Claude queue stopped")
            if self.max_calls is not None and self.calls >= self.max_calls:
                self.stopping.set()
                raise RuntimeError("Cumulative Claude call budget reached")
            usage_path = self.usage / f"{self.calls + 1:08}.json"
            write_atomic(usage_path, json.dumps(record))
            self.calls += 1
        started = time.monotonic()
        try:
            reply, truncated = claude(prompt, model, effort=self.effort, record_usage=record.update)
            write_atomic(path, json.dumps([reply, truncated], ensure_ascii=False))
            record["status"] = "truncated" if truncated else "success"
            return reply, truncated
        except (RuntimeError, OSError, subprocess.SubprocessError):
            record["status"] = "failed"
            self.stopping.set()
            raise
        finally:
            record["elapsed_seconds"] = round(time.monotonic() - started, 3)
            write_atomic(usage_path, json.dumps(record))

    def write_summary(self, path):
        summary = {}
        for record_path in sorted(self.usage.glob("*.json")):
            record = json.loads(record_path.read_text(encoding="utf-8"))
            totals = summary.setdefault(record["kind"], {
                "attempts": 0, "attempts_without_usage": 0, "session_seconds": 0.0,
                "reported_cost_usd": 0.0, "usage": {},
            })
            totals["attempts"] += 1
            usage = record.get("usage") or {}
            totals["attempts_without_usage"] += not usage
            totals["session_seconds"] += record.get("elapsed_seconds", 0)
            totals["reported_cost_usd"] += record.get("total_cost_usd") or 0
            for key in ("input_tokens", "output_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"):
                if key in usage:
                    totals["usage"][key] = totals["usage"].get(key, 0) + usage[key]
        write_atomic(path, json.dumps(summary, indent=2) + "\n")


def cached_plans(prompts, model, queue, pool, jobs):
    results = {}
    unique = list(dict.fromkeys(prompts))
    for start in range(0, len(unique), jobs):
        pending = {pool.submit(queue.call, prompt, model, "draft"): prompt
                   for prompt in unique[start:start + jobs]}
        for future in as_completed(pending):
            reply, truncated = future.result()
            results[pending[future]] = (completion_text(reply), truncated)
    return [results[prompt] for prompt in prompts]


def optimize(args):
    from gepa.optimize_anything import EngineConfig, GEPAConfig, ReflectionConfig, optimize_anything
    from gepa.core.result import GEPAResult
    from gepa.core.state import GEPAState

    tasks = sorted(corpus(args.dataset, "train"), key=lambda row: row["id"])
    if len(tasks) < 2:
        raise ValueError("GEPA needs at least two training tasks for a disjoint validation set")
    # GEPA associates checkpoint scores with positional example IDs.
    val_count = min((len(tasks) + 4) // 5, args.validation_tasks)
    val_tasks = sample_tasks(tasks, val_count)
    val_ids = {row["id"] for row in val_tasks}
    train_tasks = [row for row in tasks if row["id"] not in val_ids]
    draft_modes = MODES if args.mode_specific else (None,)
    if args.max_evals < len(val_tasks) * len(draft_modes) + 6:
        raise ValueError("Increase --max-evals or reduce --validation-tasks to leave room for reflection")

    seed = args.seed.read_text(encoding="utf-8")
    checkpoint = args.out / "search"
    manifest = checkpoint / "inputs.json"
    with args.thrust.open("rb") as binary:
        scorer_digest = hashlib.file_digest(binary, "sha256").hexdigest()
    inputs = {
        "version": 2,
        "train_ids": [row["id"] for row in train_tasks],
        "val_ids": [row["id"] for row in val_tasks],
        "dataset_sha256": hashlib.sha256(json.dumps(tasks, sort_keys=True).encode()).hexdigest(),
        "seed_sha256": hashlib.sha256(seed.encode()).hexdigest(),
        "scorer_sha256": scorer_digest,
        "models": [args.model, args.reflection_model],
        "effort": args.effort,
        "path_hints": args.path_hints,
        "draft_modes": list(draft_modes),
        "evaluator_sha256": {
            path.name: hashlib.sha256(path.read_bytes()).hexdigest()
            for path in (Path(__file__), Path(sys.modules["reward"].__file__))
        },
        "modes": list(MODES),
    }
    checkpoint.mkdir(parents=True, exist_ok=True)
    state = checkpoint / "gepa_state.bin"
    if manifest.exists():
        if json.loads(manifest.read_text(encoding="utf-8")) != inputs:
            raise ValueError("GEPA inputs changed. Use a new output directory and seed it with the previous winner.")
    elif state.exists():
        raise ValueError("GEPA checkpoint has no input manifest. Start a new run from its best prompt.")
    else:
        write_atomic(manifest, json.dumps(inputs, indent=2) + "\n")

    stopping = Event()
    queue = ClaudeQueue(checkpoint, stopping, args.max_claude_calls, args.effort)
    reflection_failure = None
    if hasattr(signal, "SIGUSR1"):
        signal.signal(signal.SIGUSR1, lambda *_: stopping.set())

    def reflect(prompt):
        nonlocal reflection_failure
        if reflection_failure:
            raise reflection_failure
        try:
            revision, truncated = queue.call(prompt, args.reflection_model, "reflection")
            if truncated:
                raise RuntimeError("Claude truncated the reflection response")
        except (RuntimeError, OSError, subprocess.SubprocessError) as error:
            # GEPA can catch reflector exceptions and continue trying new proposals.
            reflection_failure = error
            stopping.set()
            raise
        return revision

    def evaluate_batch(items):
        outputs = []
        items = list(items)
        for start in range(0, len(items), 64):
            chunk = items[start:start + 64]
            prompts = [prompt_for(candidate, task, mode, path_hints=args.path_hints)
                       for candidate, (task, mode) in chunk]
            drafted = cached_plans(prompts, args.model, queue, pool, args.jobs)
            rows = []
            group_sizes = []
            for (_, (task, mode)), (plan, truncated) in zip(chunk, drafted, strict=True):
                score_modes = (mode,) if mode else MODES
                group_sizes.append(len(score_modes))
                rows.extend(reward_input(task, m, "" if truncated else plan) for m in score_modes)
            scores = iter(score_batch(rows, args.thrust))
            for (_, (task, _)), (plan, truncated), size in zip(chunk, drafted, group_sizes, strict=True):
                group = [next(scores) for _ in range(size)]
                values = [score["scalar"] / sum(score["weights"].values())
                          if score["valid"] else -1.0 for score in group]
                diagnostics = sorted({message for score in group for message in score["diagnostics"]})
                outputs.append((sum(values) / size, {
                    "request": task.get("request", "")[:1500],
                    "mode_rewards": {score["mode"]: round(value, 4)
                                     for score, value in zip(group, values, strict=True)},
                    "scores": group[0]["vector"],
                    "diagnostics": "Truncated Claude response" if truncated else "\n".join(diagnostics),
                    "plan": plan[:6000],
                }))
        return outputs

    print(f"GEPA {'resume' if state.exists() else 'start'}: {len(train_tasks)} train and "
          f"{len(val_tasks)} validation tasks; {len(draft_modes)} draft(s) and {len(MODES)} mode scores per task; "
          f"{args.max_evals} cumulative evaluations", flush=True)
    try:
        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            result = optimize_anything(
                seed,
                batch_evaluator=evaluate_batch,
                dataset=[(task, mode) for task in train_tasks for mode in draft_modes],
                valset=[(task, mode) for task in val_tasks for mode in draft_modes],
                objective=("Improve general planner instructions using coverage, seams, verification, "
                           "time, and cost. Keep the revised instructions short and reusable across repositories."),
                config=GEPAConfig(
                    engine=EngineConfig(
                        run_dir=str(checkpoint), frontier_type="hybrid", parallel=False,
                        max_metric_calls=args.max_evals,
                    ),
                    reflection=ReflectionConfig(reflection_lm=reflect),
                    stop_callbacks=[lambda _: stopping.is_set()],
                ),
            )
    except (RuntimeError, OSError, subprocess.SubprocessError):
        if state.is_file():
            saved = GEPAResult.from_state(
                GEPAState.load(str(checkpoint)), str_candidate_key="current_candidate",
            )
            write_atomic(args.out / "gepa-prompt.md", saved.best_candidate)
            print(f"Saved the best checkpoint prompt at {saved.total_metric_calls} evaluations",
                  file=sys.stderr)
        raise
    finally:
        queue.write_summary(args.out / "usage-summary.json")
    write_atomic(args.out / "gepa-prompt.md", result.best_candidate)
    print(f"GEPA validation score {result.val_aggregate_scores[result.best_idx]:.4f} "
          f"after {result.total_metric_calls} evaluations", flush=True)
    if reflection_failure:
        raise reflection_failure


def write_atomic(path, content):
    temp = path.with_suffix(path.suffix + ".tmp")
    temp.write_text(content, encoding="utf-8")
    temp.replace(path)


def collect(args):
    if args.mode_neutral and args.split != "heldout":
        raise ValueError("--mode-neutral is for a held-out comparison")
    instructions = args.prompt.read_text(encoding="utf-8")
    tasks = corpus(args.dataset, args.split)
    args.out.mkdir(parents=True, exist_ok=True)
    if args.split == "heldout":
        output = args.out / ("baseline-mode-neutral.jsonl" if args.mode_neutral else "baseline.jsonl")
        checkpoint = args.out / f"{output.stem}-calls"
        checkpoint.mkdir(exist_ok=True)
        queue = ClaudeQueue(checkpoint, Event(), None, args.effort)
        repeats = 1
    else:
        output = args.out / "rollouts.jsonl"
        repeats = args.samples
    if args.limit:
        tasks = sample_tasks(tasks, args.limit)
    variants = ("stripped", "raw") if args.split == "heldout" else ("stripped",)
    modes = (None,) if args.mode_neutral else MODES
    groups = [(task, mode, variant) for task in tasks for mode in modes for variant in variants]
    # A rerun resumes: groups already written are skipped, so a usage limit or crash loses
    # only the groups in flight. Rows are written per complete group, never partially.
    done = set()
    if output.exists():
        with output.open(encoding="utf-8") as stream:
            for line in stream:
                if line.strip():
                    row = json.loads(line)
                    done.add((row["id"], row["mode"], row["variant"]))
    completed_modes = done
    if args.mode_neutral:
        done = {(task_id, None, variant) for task_id, _, variant in done
                if all((task_id, m, variant) in done for m in MODES)}
    pending = [g for g in groups if (g[0]["id"], g[1], g[2]) not in done]
    print(f"collect: {len(groups) - len(pending)} groups done, {len(pending)} to go", file=sys.stderr)

    def run_group(group):
        task, mode, variant = group
        if args.split == "heldout":
            prompt = prompt_for(instructions, task, mode, variant, path_hints=args.path_hints)
            reply, truncated = queue.call(prompt, args.model, "draft")
            plans = [(prompt, completion_text(reply), truncated)]
        else:
            plans = [generate(instructions, task, mode, variant, args.model, args.effort, args.path_hints)
                     for _ in range(repeats)]
        scored = [(m, prompt, plan, truncated) for prompt, plan, truncated in plans
                  for m in ((mode,) if mode else MODES)
                  if (task["id"], m, variant) not in completed_modes]
        scores = score_batch(
            [reward_input(task, m, "" if truncated else plan) for m, _, plan, truncated in scored],
            args.thrust,
        )
        return [{
            "id": task["id"], "repo": task["repo"], "mode": m, "variant": variant,
            "split": args.split, "prompt": prompt, "completion": plan,
            "truncated": truncated, "reward": reward,
        } for (m, prompt, plan, truncated), reward in zip(scored, scores, strict=True)]

    with output.open("a", encoding="utf-8", newline="\n") as stream, \
            ThreadPoolExecutor(max_workers=args.jobs) as pool:
        for start in range(0, len(pending), args.jobs):
            futures = {pool.submit(run_group, group): group for group in pending[start:start + args.jobs]}
            failures = []
            for future in as_completed(futures):
                try:
                    rows = future.result()
                except (RuntimeError, OSError, subprocess.SubprocessError, json.JSONDecodeError) as error:
                    task, mode, variant = futures[future]
                    failures.append(f"{task['id']}/{mode}/{variant}: {error}")
                    continue
                stream.write("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows))
                stream.flush()
            if failures:
                if args.split == "heldout":
                    queue.write_summary(args.out / f"{output.stem}-usage.json")
                raise SystemExit("collect stopped; rerun the same command to resume\n" + "\n".join(failures))
    if args.split == "heldout":
        queue.write_summary(args.out / f"{output.stem}-usage.json")


def sample_tasks(tasks, limit):
    """A deterministic round-robin sample over repositories."""
    by_repo = {}
    for task in sorted(tasks, key=lambda t: t["id"]):
        by_repo.setdefault(task["repo"], []).append(task)
    rng = random.Random(7)
    for rows in by_repo.values():
        rng.shuffle(rows)
    picked = []
    while len(picked) < min(limit, len(tasks)):
        for rows in by_repo.values():
            if rows and len(picked) < limit:
                picked.append(rows.pop())
    return sorted(picked, key=lambda t: t["id"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    shared = argparse.ArgumentParser(add_help=False)
    shared.add_argument("--dataset", type=Path, required=True)
    shared.add_argument("--out", type=Path, required=True)
    shared.add_argument("--thrust", type=Path, required=True)
    shared.add_argument("--model", default="opus")
    shared.add_argument("--jobs", type=int, default=1, help="concurrent planning sessions")
    shared.add_argument("--effort", choices=("low", "medium", "high"), help="Claude session effort")
    shared.add_argument("--path-hints", type=int, default=0, help="append this many base-checkout path suggestions")
    sub = parser.add_subparsers(dest="command", required=True)
    tune = sub.add_parser("optimize", parents=[shared])
    tune.add_argument("--seed", type=Path, required=True)
    tune.add_argument("--max-evals", type=int, required=True)
    tune.add_argument("--reflection-model", default="opus")
    tune.add_argument("--validation-tasks", type=int, default=6)
    tune.add_argument("--mode-specific", action="store_true", help="generate a separate plan for each mode")
    tune.add_argument("--max-claude-calls", type=int, help="hard cumulative cap on uncached drafts and reflections")
    rollouts = sub.add_parser("collect", parents=[shared])
    rollouts.add_argument("--prompt", type=Path, required=True)
    rollouts.add_argument("--split", choices=("train", "heldout"), required=True)
    rollouts.add_argument("--samples", type=int, choices=range(4, 9), default=4)
    rollouts.add_argument("--limit", type=int, help="collect a repo-stratified sample of this many tasks")
    rollouts.add_argument("--mode-neutral", action="store_true", help="draft once and rescore each held-out mode")
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    if args.path_hints < 0:
        parser.error("--path-hints must be nonnegative")
    if args.command == "optimize":
        if args.max_evals < 1 or args.validation_tasks < 1:
            parser.error("evaluation budget and validation size must be positive")
        if args.max_claude_calls is not None and args.max_claude_calls < 1:
            parser.error("--max-claude-calls must be positive")
        optimize(args)
    else:
        if args.limit is not None and args.limit < 1:
            parser.error("--limit must be positive")
        collect(args)


if __name__ == "__main__":
    main()
