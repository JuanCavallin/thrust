"""Shared training setup for the pinned TRL release."""

import argparse
from collections import defaultdict
import hashlib
import json
import os
from pathlib import Path
import random
import signal

from reward import MODES, corpus, functions_and_weights, prompt_for, read_jsonl

BASES = ("Qwen/Qwen3-4B", "Qwen/Qwen3-8B")
SMOKE_BASE = "Qwen/Qwen3-0.6B"  # Smallest dense Qwen3 base in this model family.
END_OF_TURN = "<|im_end|>"


def add_model_options(parser):
    parser.add_argument("--model", choices=(*BASES, SMOKE_BASE))
    parser.add_argument("--revision", default="main")
    parser.add_argument("--smoke", action="store_true")


def model_id(args):
    model = args.model or (SMOKE_BASE if args.smoke else BASES[0])
    if (model == SMOKE_BASE) != args.smoke:
        raise ValueError("Use the 0.6B model for smoke runs and 4B or 8B for full runs")
    return model


def load_model(args, adapter=None, trainable=False):
    import torch
    from peft import PeftModel
    from transformers import AutoModelForCausalLM, AutoTokenizer

    model_name = model_id(args)
    tokenizer = AutoTokenizer.from_pretrained(model_name, revision=args.revision)
    tokenizer.eos_token = END_OF_TURN
    if tokenizer.encode(END_OF_TURN, add_special_tokens=False) != [tokenizer.eos_token_id]:
        raise ValueError("Qwen end-of-turn token must encode as exactly one token")
    if tokenizer.pad_token_id in (None, tokenizer.eos_token_id):
        raise ValueError("Qwen needs a padding token distinct from the end-of-turn token")
    model = AutoModelForCausalLM.from_pretrained(
        model_name, revision=args.revision,
        dtype=torch.bfloat16 if torch.cuda.is_available() else torch.float32,
    )
    model.config.eos_token_id = tokenizer.eos_token_id
    model.generation_config.eos_token_id = tokenizer.eos_token_id
    model.generation_config.pad_token_id = tokenizer.pad_token_id
    if adapter:
        model = PeftModel.from_pretrained(model, adapter, is_trainable=trainable)
    return model, tokenizer


def render_prompt(tokenizer, prompt):
    return tokenizer.apply_chat_template(
        [{"role": "user", "content": prompt}],
        tokenize=False, add_generation_prompt=True, enable_thinking=False,
    )


def target_ids(tokenizer, target):
    tokens = tokenizer.encode(target, add_special_tokens=False)
    if not tokens or tokenizer.eos_token_id in tokens:
        raise ValueError("A training target must contain text and end-of-turn only at the end")
    return tokens + [tokenizer.eos_token_id]


def seed_examples(args, tokenizer, stage):
    groups = defaultdict(list)
    for row in read_jsonl(args.rollouts):
        if row["split"] != "train" or row["variant"] != "stripped" or row["mode"] not in MODES:
            raise ValueError("Seed rollouts must come from the stripped training split")
        if (row.get("teacher") or "").startswith("oracle:") or row.get("source") == "simulated_replay":
            raise ValueError("Seed rollouts contain oracle paths. Regenerate them with planner-rl/simulate.py.")
        if row["truncated"]:
            continue
        if not row["completion"].strip():
            continue
        groups[(row["id"], row["mode"])].append(row)
    rows = []
    for group in groups.values():
        # Validity precedes mode reward. Remove duplicate plans before selecting a pair.
        ranked = sorted(group, key=lambda r: (r["reward"]["valid"], r["reward"]["scalar"]), reverse=True)
        best = ranked[0]
        if not best["reward"]["valid"]:
            continue
        prompt = render_prompt(tokenizer, best["prompt"])
        prompt_ids = tokenizer.encode(prompt, add_special_tokens=False)
        chosen = target_ids(tokenizer, best["completion"])
        if stage == "sft":
            rows.append({"input_ids": prompt_ids + chosen, "completion_mask": [0] * len(prompt_ids) + [1] * len(chosen)})
            continue
        weaker = next((other for other in reversed(ranked)
                       if other["prompt"] == best["prompt"]
                       and other["reward"]["scalar"] < best["reward"]["scalar"]
                       and other["completion"] != best["completion"]), None)
        if weaker:
            rejected = target_ids(tokenizer, weaker["completion"])
            for completion in (best["completion"], weaker["completion"]):
                combined = tokenizer.encode(prompt + completion + END_OF_TURN, add_special_tokens=False)
                if combined[:len(prompt_ids)] != prompt_ids or combined[-1] != tokenizer.eos_token_id:
                    raise ValueError("DPO tokenization must preserve the prompt boundary and end-of-turn token")
            rows.append({
                "prompt": prompt,
                "chosen": best["completion"] + END_OF_TURN,
                "rejected": weaker["completion"] + END_OF_TURN,
            })
            assert chosen[-1] == rejected[-1] == tokenizer.eos_token_id
    return rows


def grpo_examples(args, tokenizer):
    instructions = args.prompt.read_text(encoding="utf-8")
    return [
        {
            "prompt": render_prompt(tokenizer, prompt_for(instructions, task, mode)),
            "task_json": json.dumps({"changed": task["changed"], "facts": task["facts"]}),
            "mode_id": mode,
        }
        for task in corpus(args.dataset, "train")
        for mode in MODES
    ]


def training_callback(args):
    from transformers import TrainerCallback

    stop = False
    initial = None

    def pre_time_limit(*_):
        nonlocal stop
        stop = True

    if hasattr(signal, "SIGUSR1"):
        signal.signal(signal.SIGUSR1, pre_time_limit)

    class SaveAndMonitor(TrainerCallback):
        def on_step_end(self, training_args, state, control, **_):
            if stop:
                control.should_save = True
                control.should_training_stop = True

        def on_save(self, training_args, state, control, **_):
            if state.is_world_process_zero:
                (args.output / f"checkpoint-{state.global_step}" / ".complete").touch()

        def on_log(self, training_args, state, control, logs=None, **_):
            nonlocal initial
            values = logs or {}
            metrics = ("planner/mean_tasks", "planner/fake_edge_rate")
            if not all(key in values for key in metrics) or values.get("planner/valid_rate", 0.0) == 0.0:
                return
            if initial is None:
                reference = args.output / "reward-watch.json"
                if reference.exists():
                    initial = json.loads(reference.read_text(encoding="utf-8"))
                else:
                    initial = [values[key] for key in metrics]
                    reference.write_text(json.dumps(initial), encoding="utf-8")
            tasks, fake_edge_rate = (values[key] for key in metrics)
            if tasks > initial[0] + args.task_drift or fake_edge_rate > initial[1] + args.fake_edge_drift:
                (args.output / "REWARD_DRIFT").write_text(json.dumps(values), encoding="utf-8")
                control.should_save = True
                control.should_training_stop = True

    return SaveAndMonitor()


def latest_checkpoint(path):
    checkpoints = [p for p in path.glob("checkpoint-*") if p.name[11:].isdigit()
                   and (p / ".complete").is_file() and (p / "trainer_state.json").is_file()]
    return max(checkpoints, key=lambda p: int(p.name[11:]), default=None)


def data_fingerprint(args, stage):
    if stage == "grpo":
        files = [args.prompt, args.thrust, *sorted((args.dataset / "train").glob("*.jsonl"))]
    else:
        files = sorted(args.rollouts.glob("*.jsonl")) if args.rollouts.is_dir() else [args.rollouts]
    adapter = getattr(args, "init_adapter", None)
    if adapter:
        files.extend(sorted(adapter.glob("adapter*")))
    hashes = {}
    for path in files:
        with path.open("rb") as stream:
            hashes[str(path)] = hashlib.file_digest(stream, "sha256").hexdigest()
    return hashes


def main(stage):
    parser = argparse.ArgumentParser(description=f"Train the thrust planner with {stage.upper()}")
    add_model_options(parser)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--max-steps", type=int)
    parser.add_argument("--save-steps", type=int, default=50)
    if stage != "sft":
        parser.add_argument("--init-adapter", type=Path)
    if stage == "grpo":
        parser.add_argument("--dataset", type=Path, required=True)
        parser.add_argument("--prompt", type=Path, required=True)
        parser.add_argument("--thrust", type=Path, required=True)
        parser.add_argument("--task-drift", type=float, default=2.0)
        parser.add_argument("--fake-edge-drift", type=float, default=0.20)
    else:
        parser.add_argument("--rollouts", type=Path, required=True)
    args = parser.parse_args()
    if not args.smoke and not (os.environ.get("SLURM_JOB_ID") and os.environ.get("THRUST_HPG") == "1"):
        parser.error("Full training runs need the HiPerGator SLURM job. Use --smoke locally.")
    if not args.smoke and not args.max_steps:
        parser.error("Full training requires --max-steps")
    if not args.smoke and stage != "sft" and not args.init_adapter:
        parser.error("Pass the previous stage's final adapter with --init-adapter")
    if args.save_steps <= 0 or (args.max_steps is not None and args.max_steps <= 0):
        parser.error("Step counts must be positive")
    if (args.output / "REWARD_DRIFT").exists():
        parser.error("REWARD_DRIFT stopped this run")
    if int(os.environ.get("WORLD_SIZE", "1")) != 1:
        parser.error("These jobs use one trainer process and one GPU")

    import torch
    from datasets import Dataset
    from peft import LoraConfig
    from trl import DPOConfig, DPOTrainer, GRPOConfig, GRPOTrainer, SFTConfig, SFTTrainer
    from transformers import set_seed

    args.output.mkdir(parents=True, exist_ok=True)
    options = {k: str(v) if isinstance(v, Path) else v for k, v in vars(args).items()}
    options.update(stage=stage, inputs=data_fingerprint(args, stage))
    config = args.output / "run.json"
    if config.exists() and json.loads(config.read_text(encoding="utf-8")) != options:
        parser.error("Resume requires the same options as the original run")
    if (args.output / "_SUCCESS").is_file():
        return
    config.write_text(json.dumps(options, indent=2), encoding="utf-8")
    resume = latest_checkpoint(args.output)
    set_seed(42)
    model, tokenizer = load_model(args, getattr(args, "init_adapter", None), trainable=True)
    lora = None if hasattr(model, "peft_config") else LoraConfig(
        r=16, lora_alpha=32, target_modules="all-linear", task_type="CAUSAL_LM",
    )
    examples = grpo_examples(args, tokenizer) if stage == "grpo" else seed_examples(args, tokenizer, stage)
    if not examples:
        raise ValueError(f"No training examples for {stage}")
    random.Random(42).shuffle(examples)
    if args.smoke:
        examples = examples[:4]
    callback = training_callback(args)
    common = dict(
        output_dir=str(args.output), max_steps=10 if args.smoke else args.max_steps,
        save_steps=min(args.save_steps, 10) if args.smoke else args.save_steps,
        save_strategy="steps", save_total_limit=3,
        logging_steps=1 if args.smoke else 10, report_to=["tensorboard"],
        activation_checkpointing=not args.smoke, bf16=torch.cuda.is_available(),
        use_cpu=not torch.cuda.is_available(), learning_rate=1e-5 if stage == "grpo" else 1e-4,
        per_device_train_batch_size=2 if stage == "grpo" and args.smoke else 1,
        gradient_accumulation_steps=8 if stage == "grpo" and not args.smoke else 1,
    )
    trainer = dict(model=model, train_dataset=Dataset.from_list(examples), processing_class=tokenizer,
                   peft_config=lora, callbacks=[callback])
    if stage == "sft":
        instance = SFTTrainer(args=SFTConfig(
            **common, eos_token=END_OF_TURN, completion_only_loss=True, max_length=None,
        ), **trainer)
    elif stage == "dpo":
        instance = DPOTrainer(args=DPOConfig(**common, beta=0.1, max_length=None), **trainer)
    else:
        functions, weights = functions_and_weights(args.thrust, tokenizer.eos_token_id)
        instance = GRPOTrainer(args=GRPOConfig(
            **common, num_generations=2 if args.smoke else 8, beta=0.0, loss_type="dapo",
            use_vllm=not args.smoke, vllm_mode="colocate", vllm_gpu_memory_utilization=0.4,
            max_completion_length=32 if args.smoke else 6144, mask_truncated_completions=True,
            multi_objective_aggregation="normalize_then_sum", scale_rewards="group",
            reward_weights=weights, remove_unused_columns=False,
        ), reward_funcs=functions, **trainer)
    instance.train(resume_from_checkpoint=str(resume) if resume else None)
    if (args.output / "REWARD_DRIFT").exists():
        raise SystemExit("Stopped after reward drift")
    if instance.state.global_step == common["max_steps"]:
        instance.save_model(str(args.output / "final"))
        (args.output / "_SUCCESS").touch()
