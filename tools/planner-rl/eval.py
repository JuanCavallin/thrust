"""Score held-out plans and apply the SFT, GRPO and live A/B gates."""

import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import random
import shutil
import statistics
import subprocess
import sys
import tempfile

import study
from reward import MODES, TERMS, completion_text, corpus, prompt_for, read_jsonl, reward_input, score_batch
from train import add_model_options, load_model, render_prompt


def generate(args):
    import torch

    if not args.smoke and not (os.environ.get("SLURM_JOB_ID") and os.environ.get("THRUST_HPG") == "1"):
        raise ValueError("Full model evaluation needs the HiPerGator SLURM job. Use --smoke locally.")
    model, tokenizer = load_model(args, args.adapter)
    device = "cuda" if torch.cuda.is_available() else "cpu"
    model.to(device).eval()
    instructions = args.prompt.read_text(encoding="utf-8")
    tasks = corpus(args.dataset, "heldout")
    if args.smoke:
        tasks = tasks[:1]
    retry_from = getattr(args, "retry_from", None)
    previous = matched_rows(retry_from, {task["id"]: task for task in tasks}, args.thrust) if retry_from else {}
    if args.max_completion <= 0 or args.batch_size <= 0:
        raise ValueError("--max-completion and --batch-size must be positive")
    limit = min(args.max_completion, 32) if args.smoke else args.max_completion
    path_hints = getattr(args, "path_hints", 0)
    tokenizer.padding_side = "left"
    with args.out.open("x", encoding="utf-8", newline="\n") as output:
        for task in tasks:
            rows = [
                {"id": task["id"], "repo": task["repo"], "split": "heldout", "mode": mode,
                 "variant": variant, "prompt": prompt_for(instructions, task, mode, variant, path_hints=path_hints)}
                for mode in MODES for variant in ("stripped", "raw")
            ]
            pending = defaultdict(list)
            for row in rows:
                old = previous.get((row["id"], row["mode"], row["variant"]))
                if old and old["prompt"] != row["prompt"]:
                    raise ValueError(f"Retry prompt changed for {row['id']}/{row['mode']}/{row['variant']}")
                if old and not old["truncated"]:
                    row.update(completion=old["completion"], truncated=False)
                else:
                    pending[row["prompt"]].append(row)
            prompts = list(pending)
            options = {"no_repeat_ngram_size": 24} if retry_from else {}
            for start in range(0, len(prompts), args.batch_size):
                batch = prompts[start:start + args.batch_size]
                inputs = tokenizer(
                    [render_prompt(tokenizer, prompt) for prompt in batch],
                    padding=True, return_tensors="pt", add_special_tokens=False,
                ).to(device)
                with torch.inference_mode():
                    ids = model.generate(**inputs, max_new_tokens=limit, do_sample=False, **options)
                completions = ids[:, inputs["input_ids"].shape[1]:].tolist()
                for prompt, tokens in zip(batch, completions, strict=True):
                    truncated = tokenizer.eos_token_id not in tokens
                    if not truncated:
                        tokens = tokens[:tokens.index(tokenizer.eos_token_id)]
                    completion = completion_text(tokenizer.decode(tokens, skip_special_tokens=True))
                    for row in pending[prompt]:
                        row.update(completion=completion, truncated=truncated)
                        if retry_from:
                            row["decode_retry"] = "no_repeat_24"
            scores = score_batch([
                reward_input(task, row["mode"], "" if row["truncated"] else row["completion"]) for row in rows
            ], args.thrust)
            for row, reward in zip(rows, scores, strict=True):
                output.write(json.dumps({**row, "reward": reward}, ensure_ascii=False) + "\n")
            output.flush()


def matched_rows(path, tasks, thrust):
    rows = read_jsonl(path)
    keyed = {}
    expected = {(task, mode, variant) for task in tasks for mode in MODES for variant in ("raw", "stripped")}
    for start in range(0, len(rows), 128):
        chunk = rows[start:start + 128]
        to_score = []
        for row in chunk:
            key = (row["id"], row["mode"], row["variant"])
            if key not in expected or key in keyed or row["split"] != "heldout":
                raise ValueError(f"Unexpected or duplicate held-out row {key}")
            task = tasks[row["id"]]
            if row["repo"] != task["repo"]:
                raise ValueError(f"Changed repository ID for {key}")
            to_score.append(reward_input(task, row["mode"], "" if row["truncated"] else row["completion"]))
            keyed[key] = row
        for row, score in zip(chunk, score_batch(to_score, thrust), strict=True):
            row["reward"] = score
    if keyed.keys() != expected:
        raise ValueError(f"{path} is missing {len(expected - keyed.keys())} paired rows")
    return keyed


def interval(deltas, nth=1):
    """The bootstrap interval of the mean: 95 percent, or 1 - 0.05/nth for the nth try of one
    hypothesis on this held-out set (the loop sets THRUST_STUDY_TRY)."""
    if len(deltas) < 2:
        return None
    cut = 50 // max(1, nth)
    rng = random.Random(42)
    samples = sorted(statistics.mean(rng.choices(deltas, k=len(deltas))) for _ in range(2000))
    return [samples[cut], samples[1999 - cut]]


def compare(args):
    nth = int(os.environ.get("THRUST_STUDY_TRY") or 1)
    tasks = {task["id"]: task for task in corpus(args.dataset, "heldout")}
    train_repos = {task["repo"] for task in corpus(args.dataset, "train")}
    if train_repos.intersection(task["repo"] for task in tasks.values()):
        raise ValueError("A repository is in both the training and held-out splits")
    candidate = matched_rows(args.candidate, tasks, args.thrust)
    sft_valid = sum(row["reward"]["valid"] for row in candidate.values()) / len(candidate)
    truncations = sum(row["truncated"] for row in candidate.values())
    report = {"rows": len(candidate), "valid_rate": sft_valid, "truncations": truncations}
    if args.baseline is None:
        report["pass"] = sft_valid > 0.95 and truncations == 0
        return report

    baseline = matched_rows(args.baseline, tasks, args.thrust)
    compare_prompts = getattr(args, "compare_prompts", False)
    if compare_prompts:
        report["prompt_comparison"] = True
    report["arms"] = {}
    for label, rows in (("baseline", baseline), ("candidate", candidate)):
        report["arms"][label] = {
            "valid_rate": statistics.mean(row["reward"]["valid"] for row in rows.values()),
            "truncations": sum(row["truncated"] for row in rows.values()),
            "normalized_reward": statistics.mean(
                row["reward"]["scalar"] / sum(row["reward"]["weights"].values()) for row in rows.values()
            ),
            "coverage": statistics.mean(row["reward"]["vector"]["coverage"] for row in rows.values()),
        }
    report["comparisons"] = []
    for mode in MODES:
        for variant in ("stripped", "raw"):
            per_repo = defaultdict(list)
            wins = losses = 0
            for key, row in candidate.items():
                if key[1:] != (mode, variant):
                    continue
                other = baseline[key]
                if not compare_prompts and row["prompt"] != other["prompt"]:
                    raise ValueError(f"Candidate and baseline were prompted differently on {key}")
                reward, ref = row["reward"], other["reward"]
                delta = {term: reward["vector"][term] - ref["vector"][term] for term in TERMS}
                delta["scalar"] = reward["scalar"] - ref["scalar"]
                delta["collision"] = int(reward["collisions"] > 0) - int(ref["collisions"] > 0)
                per_repo[row["repo"]].append(delta)
                wins += all(delta[t] >= 0 for t in TERMS) and any(delta[t] > 0 for t in TERMS)
                losses += all(delta[t] <= 0 for t in TERMS) and any(delta[t] < 0 for t in TERMS)
            means = {
                k: [statistics.mean(d[k] for d in ds) for ds in per_repo.values()]
                for k in (*TERMS, "scalar", "collision")
            }
            ci = interval(means["scalar"], nth)
            report["comparisons"].append({
                "mode": mode, "variant": variant, "repos": len(per_repo),
                "pairs": sum(len(ds) for ds in per_repo.values()),
                "mean_deltas": {k: statistics.mean(v) for k, v in means.items()},
                "pareto_wins": wins, "pareto_losses": losses, "scalar_95_ci": ci, "try": nth,
                "pass": bool(ci and ci[0] > 0 and wins > losses and statistics.mean(means["validity"]) >= 0),
            })
    report["pass"] = all(point["pass"] for point in report["comparisons"])
    return report


def ranks(values):
    result = [0.0] * len(values)
    order = sorted(range(len(values)), key=values.__getitem__)
    start = 0
    while start < len(order):
        end = start + 1
        while end < len(order) and values[order[start]] == values[order[end]]:
            end += 1
        for i in order[start:end]:
            result[i] = (start + end - 1) / 2
        start = end
    return result


def live_gate(args):
    rows = read_jsonl(args.pairs) if args.pairs else live_cells(args)
    if len({row["id"] for row in rows}) != len(rows):
        raise ValueError("Live gate needs unique matched pairs")
    first_pass, speedup, collisions, reward_delta = [], [], [], []
    for row in rows:
        ref, candidate = row["baseline"], row["candidate"]
        if not all(arm["wall_sec"] > 0 for arm in (ref, candidate)):
            raise ValueError("Live wall times must be positive")
        first_pass.append(float(candidate["first_pass"]) - float(ref["first_pass"]))
        speedup.append(ref["wall_sec"] / candidate["wall_sec"])
        collisions.append(int(candidate["collision"]) - int(ref["collision"]))
        reward_delta.append(row["tier2_delta"])
    try:
        rho = statistics.correlation(ranks(reward_delta), ranks(speedup))
    except statistics.StatisticsError:
        rho = None
    passed = len(rows) >= 6 and sum(first_pass) > 0 and statistics.geometric_mean(speedup) > 1 \
        and sum(collisions) <= 0 and rho is not None and rho > 0
    return {
        "pairs": len(rows), "first_pass_delta": statistics.mean(first_pass),
        "speedup": statistics.geometric_mean(speedup), "collision_rate_delta": statistics.mean(collisions),
        "spearman": rho, "pass": passed,
    }


def live_inputs(args):
    mapping = json.loads(args.mapping.read_text(encoding="utf-8"))
    tasks = {task["id"]: task for task in corpus(args.dataset, "heldout")}
    candidate = matched_rows(args.candidate, tasks, args.thrust)
    baseline = matched_rows(args.baseline, tasks, args.thrust)
    if len(mapping) < 6 or len(set(mapping.values())) != len(mapping):
        raise ValueError("Use at least six unique held-out tasks as live pairs")
    args.out.mkdir(parents=True, exist_ok=True)
    plans = {"candidate": {}, "baseline": {}}
    deltas = {}
    for live_task, heldout_task in mapping.items():
        key = (heldout_task, args.mode, "stripped")
        for name, rows in (("candidate", candidate), ("baseline", baseline)):
            row = rows[key]
            if not row["reward"]["valid"]:
                raise ValueError(f"{name} has no valid plan for {live_task}")
            plans[name][live_task] = json.loads(row["completion"])
        deltas[live_task] = candidate[key]["reward"]["scalar"] - baseline[key]["reward"]["scalar"]
    write_live_inputs(args.out, args.mode, plans, deltas)

def write_live_inputs(out, mode, plans, deltas, **arm):
    for name, data in plans.items():
        (out / f"{name}-plans.json").write_text(json.dumps(data, indent=2), encoding="utf-8")
    (out / "tier2-deltas.json").write_text(json.dumps(deltas, indent=2), encoding="utf-8")
    (out / "reward-version").write_text(study.reward_version(), encoding="utf-8")
    arms = {name: {"kind": "thrust", "mode": mode, "plansFile": f"{name}-plans.json", **arm} for name in plans}
    (out / "arms.json").write_text(json.dumps({"arms": arms}, indent=2), encoding="utf-8")


def run_thrust(thrust, repo, env, *command):
    result = subprocess.run(
        [str(thrust), *command], cwd=repo, env=env, capture_output=True, encoding="utf-8", timeout=300)
    if result.returncode or not result.stdout.strip():
        raise RuntimeError(f"thrust {' '.join(command[:2])} failed: {(result.stderr or result.stdout).strip()[-600:]}")
    return result.stdout


def plan_problem(thrust, repo, env, path):
    """Repair the plan in place; what still fails its check, or None."""
    try:
        run_thrust(thrust, repo, env, "plan", "repair", str(path.resolve()), "--write", "--json")
        run_thrust(thrust, repo, env, "plan", "check", str(path.resolve()))
    except RuntimeError as error:
        return str(error)
    return None


def planner_claude():
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "planner-opt"))
    from optimize import claude

    return claude


REPLY = """

## Reply

You have no tools, so do not run the commands above. Reply with the complete plan file as one
JSON object and nothing else: no prose and no code fence."""


def fixture_inputs(args):
    """Plan one bench fixture with two planner prompts and write its live eval inputs."""
    task = f"fixtures/{args.fixture.name}"
    request = (args.fixture / "request.md").read_text(encoding="utf-8")
    solution = args.fixture / "solution"
    changed = sorted(p.relative_to(solution).as_posix() for p in solution.rglob("*") if p.is_file())
    claude = planner_claude()
    args.out.mkdir(parents=True, exist_ok=True)
    thrust = args.thrust.resolve() if args.thrust.exists() else args.thrust
    prompts = {"baseline": args.baseline_prompt, "candidate": args.candidate_prompt}
    plans, rows, usage = {}, [], []
    with tempfile.TemporaryDirectory(prefix="thrust-fixture-", ignore_cleanup_errors=True) as tmp:
        repo = Path(tmp) / "repo"
        shutil.copytree(args.fixture / "repo", repo)
        git = ("git", "-c", "user.name=eval", "-c", "user.email=eval@localhost", "-c", "commit.gpgsign=false")
        for command in (("init", "-q"), ("add", "-A"), ("commit", "-q", "--allow-empty", "-m", "base")):
            subprocess.run([*git, *command], cwd=repo, check=True, capture_output=True)
        env = {**os.environ, "THRUST_BOARD_DB": str(Path(tmp) / "planner.sqlite"), "THRUST_PLANNER_SIDECAR": ""}
        facts = json.loads(run_thrust(thrust, repo, {**env, "THRUST_PLANNER_PROMPT_FILE": ""},
                                      "plan", "score", "--export-facts", "--json"))
        briefs = {}
        for name, prompt in prompts.items():
            env["THRUST_PLANNER_PROMPT_FILE"] = str(prompt.resolve()) if prompt else ""
            briefs[name] = run_thrust(thrust, repo, env, "plan", "prompt", "--request", request, "--no-intake")
            (args.out / f"{name}-brief.md").write_text(briefs[name], encoding="utf-8")

        def plan(name):
            """Ask for the plan, with one correction turn, as a planner reading `plan repair` gets."""
            path = args.out / f"{name}-plan.json"
            own = {**env, "THRUST_BOARD_DB": str(Path(tmp) / f"{name}.sqlite")}
            prompt = briefs[name] + REPLY
            for _ in range(2):
                reply, _ = claude(prompt, args.model, 900, effort=args.effort, record_usage=usage.append)
                path.write_text(completion_text(reply), encoding="utf-8")
                problem = plan_problem(thrust, repo, own, path)
                if not problem:
                    return
                prompt = f"{briefs[name]}\n\n## Your last reply\n\n{reply}\n\n## Its errors\n\n{problem}{REPLY}"
            raise ValueError(f"The {name} plan fails plan check: {problem}")

        try:
            with ThreadPoolExecutor(2) as pool:
                list(pool.map(plan, prompts))
        finally:
            # What planning cost is worth knowing even when a plan is refused.
            cost = sum(row.get("total_cost_usd", 0) for row in usage)
            (args.out / "planning.json").write_text(
                json.dumps({"cost_usd": cost, "sessions": usage}, indent=2), encoding="utf-8")
        for name in prompts:
            path = args.out / f"{name}-plan.json"
            text = path.read_text(encoding="utf-8")
            plans[name] = {task: json.loads(text)}
            rows.append(reward_input({"changed": changed, "facts": facts}, args.mode, text))
    if plans["baseline"] == plans["candidate"]:
        raise ValueError("Both prompts gave the same plan: there is nothing to compare")
    baseline, candidate = score_batch(rows, thrust)
    for name, reward in (("baseline", baseline), ("candidate", candidate)):
        if not reward["valid"]:
            raise ValueError(f"The {name} plan scores as invalid")
    write_live_inputs(args.out, args.mode, plans, {task: candidate["scalar"] - baseline["scalar"]},
                      workers=args.workers)
    print(json.dumps({"baseline": baseline, "candidate": candidate, "cost_usd": cost}, indent=2))


def live_cells(args):
    deltas = json.loads(args.deltas.read_text(encoding="utf-8"))
    by_pair = defaultdict(dict)
    for row in read_jsonl(args.cells):
        if row.get("final") and row["arm"] in ("candidate", "baseline"):
            by_pair[row["task"], row["run"]][row["arm"]] = row
    result = []
    for (task, run), arms in by_pair.items():
        if task not in deltas or set(arms) != {"candidate", "baseline"}:
            raise ValueError(f"Unmatched live trial {task}/{run}")
        pair = {"id": f"{task}/{run}", "tier2_delta": deltas[task]}
        for name, row in arms.items():
            if row["status"] == "infra" or not row.get("live"):
                raise ValueError(f"Missing live observations for {task}/{run}/{name}")
            pair[name] = {
                **row["live"], "wall_sec": row["wallSec"],
                "first_pass": row["live"]["first_pass"] if row["status"] == "landed" else 0.0,
                "landed": row["status"] == "landed",
            }
        result.append(pair)
    if set(deltas) != {task for task, _ in by_pair}:
        raise ValueError("Live run did not measure every selected task")
    return result


def record_pairs(args):
    """Append a finished live run to the study's evidence, one row per pair."""
    version = args.deltas.with_name("reward-version").read_text(encoding="utf-8").strip()
    if version != study.reward_version():
        raise ValueError("These deltas were scored by another reward: run live-inputs again")
    rows = [{**row, "id": f"{args.series}/{row['id']}", "reward": version} for row in live_cells(args)]
    if not all(row[arm]["wall_sec"] > 0 for row in rows for arm in ("baseline", "candidate")):
        raise ValueError("Live wall times must be positive")
    old = args.out.read_text(encoding="utf-8") if args.out.is_file() else ""
    seen = {(row["id"], row["reward"]) for row in map(json.loads, filter(str.strip, old.splitlines()))}
    if any((row["id"], version) in seen for row in rows):
        raise ValueError(f"Series {args.series} is already recorded")
    if old and not old.endswith("\n"):
        old += "\n"
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(old + "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8", newline="\n")
    return {"recorded": len(rows), **study.live_evidence(args.out, version)}


def record_single(args):
    """Add runs of one plain session (the `native` arm) to the recorded pairs of the same tasks."""
    version = study.reward_version()
    rows = read_jsonl(args.out)
    recorded = 0
    for cell in read_jsonl(args.cells):
        if not cell.get("final") or cell["arm"] != "native":
            continue
        name = f"{cell['task']}/{cell['run']}"
        if cell["status"] == "infra" or not cell["wallSec"] > 0:
            raise ValueError(f"The single-agent run of {name} has no result (infra)")
        pairs = [r for r in rows if r["reward"] == version and r["id"].endswith("/" + name) and "single" not in r]
        if not pairs:
            raise ValueError(f"No pair waits for a single-agent run of {name}")
        for row in pairs:
            row["single"] = {"wall_sec": cell["wallSec"], "landed": cell["status"] == "landed"}
        recorded += 1
    args.out.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8", newline="\n")
    return {"recorded": recorded, **study.live_evidence(args.out, version)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    generate_parser = sub.add_parser("generate")
    add_model_options(generate_parser)
    generate_parser.add_argument("--dataset", type=Path, required=True)
    generate_parser.add_argument("--adapter", type=Path)
    generate_parser.add_argument("--prompt", type=Path, required=True)
    generate_parser.add_argument("--thrust", type=Path, required=True)
    generate_parser.add_argument("--out", type=Path, required=True)
    generate_parser.add_argument("--max-completion", type=int, default=6144)
    generate_parser.add_argument("--batch-size", type=int, default=8)
    generate_parser.add_argument("--path-hints", type=int, default=0, help="Add this many request-matched base-tree paths")
    generate_parser.add_argument("--retry-from", type=Path, help="Regenerate truncated rows from this adapter's evaluation")
    compare_parser = sub.add_parser("compare")
    compare_parser.add_argument("--dataset", type=Path, required=True)
    compare_parser.add_argument("--thrust", type=Path, required=True)
    compare_parser.add_argument("--candidate", type=Path, required=True)
    compare_parser.add_argument("--baseline", type=Path)
    compare_parser.add_argument("--out", type=Path, required=True)
    compare_parser.add_argument("--report-only", action="store_true", help="Write a comparison without enforcing the promotion gate")
    compare_parser.add_argument("--compare-prompts", action="store_true", help="Allow different prompts for the same replay task")
    inputs = sub.add_parser("live-inputs")
    inputs.add_argument("--dataset", type=Path, required=True)
    inputs.add_argument("--thrust", type=Path, required=True)
    inputs.add_argument("--candidate", type=Path, required=True)
    inputs.add_argument("--baseline", type=Path, required=True)
    inputs.add_argument("--mapping", type=Path, required=True)
    inputs.add_argument("--mode", choices=MODES, required=True)
    inputs.add_argument("--out", type=Path, required=True)
    fixture = sub.add_parser("fixture-inputs", help="Plan one bench fixture with two prompts for a live run")
    fixture.add_argument("--fixture", type=Path, required=True)
    fixture.add_argument("--thrust", type=Path, required=True)
    fixture.add_argument("--candidate-prompt", type=Path, required=True)
    fixture.add_argument("--baseline-prompt", type=Path, help="Default: the plain planner brief")
    fixture.add_argument("--mode", choices=MODES, default="default")
    fixture.add_argument("--workers", type=int, default=2)
    fixture.add_argument("--model", default="opus")
    fixture.add_argument("--effort")
    fixture.add_argument("--out", type=Path, required=True)
    record = sub.add_parser("live-pairs", help="Append a finished live run to the study's evidence")
    record.add_argument("--cells", type=Path, required=True)
    record.add_argument("--deltas", type=Path, required=True)
    record.add_argument("--series", required=True, help="A name for this live run, used once")
    record.add_argument("--out", type=Path, default=study.PAIRS)
    single = sub.add_parser("live-single", help="Add single-agent runs to the recorded pairs of the same tasks")
    single.add_argument("--cells", type=Path, required=True)
    single.add_argument("--out", type=Path, default=study.PAIRS)
    live = sub.add_parser("live-gate")
    source = live.add_mutually_exclusive_group(required=True)
    source.add_argument("--pairs", type=Path)
    source.add_argument("--cells", type=Path)
    live.add_argument("--deltas", type=Path)
    live.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "generate":
        if args.path_hints < 0:
            parser.error("--path-hints cannot be negative")
        generate(args)
        return
    if args.command == "compare" and args.compare_prompts and not (args.report_only and args.baseline):
        parser.error("--compare-prompts requires --baseline and --report-only")
    if args.command == "live-pairs":
        print(json.dumps(record_pairs(args), indent=2))
        return
    if args.command == "live-single":
        print(json.dumps(record_single(args), indent=2))
        return
    if args.command == "live-inputs":
        live_inputs(args)
        return
    if args.command == "fixture-inputs":
        fixture_inputs(args)
        return
    if args.command == "live-gate" and args.cells and not args.deltas:
        parser.error("--cells requires --deltas")
    report = compare(args) if args.command == "compare" else live_gate(args)
    args.out.write_text(json.dumps(report, allow_nan=False, indent=2) + "\n", encoding="utf-8")
    raise SystemExit(0 if report["pass"] or getattr(args, "report_only", False) else 1)


if __name__ == "__main__":
    main()
