"""Sample training rollouts from a large open teacher with vLLM on HiPerGator.

Rows match `planner-opt/optimize.py collect`, so SFT and DPO read Opus and teacher
rollouts alike. Scoring uses the deterministic thrust reward; nothing is executed.
A rerun skips (task, mode) groups already written, so a preempted job resumes.
"""

import argparse
import json
import os
from pathlib import Path

from reward import MODES, completion_text, corpus, prompt_for, reward_input, score_batch


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dataset", type=Path, action="append", required=True,
                        help="dataset root; repeat to combine singles and waves")
    parser.add_argument("--prompt", type=Path, required=True)
    parser.add_argument("--thrust", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--model", default="Qwen/Qwen3-235B-A22B-Instruct-2507-FP8")
    parser.add_argument("--revision", default="main")
    parser.add_argument("--samples", type=int, default=8)
    parser.add_argument("--max-completion", type=int, default=8192)
    parser.add_argument("--temperature", type=float, default=0.8)
    parser.add_argument("--chunk", type=int, default=64, help="groups per vLLM batch")
    args = parser.parse_args()
    if not (os.environ.get("SLURM_JOB_ID") and os.environ.get("THRUST_HPG") == "1"):
        parser.error("Teacher sampling runs in the HiPerGator SLURM job")
    if args.samples < 2 or args.chunk < 1:
        parser.error("--samples must be at least 2 for DPO pairs and --chunk positive")

    from vllm import LLM, SamplingParams

    instructions = args.prompt.read_text(encoding="utf-8")
    tasks = [task for root in args.dataset for task in corpus(root, "train")]
    if len({task["id"] for task in tasks}) != len(tasks):
        raise ValueError("Datasets share task IDs")
    done = set()
    if args.out.exists():
        with args.out.open(encoding="utf-8") as stream:
            done = {(row["id"], row["mode"]) for row in map(json.loads, filter(str.strip, stream))}
    groups = [(task, mode) for task in tasks for mode in MODES if (task["id"], mode) not in done]
    print(f"teacher: {len(done)} groups done, {len(groups)} to go", flush=True)
    if not groups:
        return

    llm = LLM(model=args.model, revision=args.revision,
              tensor_parallel_size=int(os.environ.get("SLURM_GPUS_ON_NODE", "1")),
              max_model_len=32768, gpu_memory_utilization=0.9, enable_prefix_caching=True)
    sampling = SamplingParams(n=args.samples, temperature=args.temperature, top_p=0.95,
                              max_tokens=args.max_completion)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("a", encoding="utf-8", newline="\n") as stream:
        for start in range(0, len(groups), args.chunk):
            chunk = groups[start:start + args.chunk]
            prompts = [prompt_for(instructions, task, mode, "stripped") for task, mode in chunk]
            outputs = llm.chat([[{"role": "user", "content": p}] for p in prompts], sampling, use_tqdm=False)
            rows, inputs = [], []
            for (task, mode), prompt, output in zip(chunk, prompts, outputs, strict=True):
                for sample in output.outputs:
                    truncated = sample.finish_reason == "length"
                    plan = completion_text(sample.text)
                    inputs.append(reward_input(task, mode, "" if truncated else plan))
                    rows.append({
                        "id": task["id"], "repo": task["repo"], "mode": mode, "variant": "stripped",
                        "split": "train", "prompt": prompt, "completion": plan,
                        "truncated": truncated, "teacher": args.model,
                    })
            for row, reward in zip(rows, score_batch(inputs, args.thrust), strict=True):
                row["reward"] = reward
                stream.write(json.dumps(row, ensure_ascii=False) + "\n")
            stream.flush()
            valid = sum(row["reward"]["valid"] for row in rows)
            print(f"teacher: {start + len(chunk)}/{len(groups)} groups, {valid}/{len(rows)} valid", flush=True)


if __name__ == "__main__":
    main()
