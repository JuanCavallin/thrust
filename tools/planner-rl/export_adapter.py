"""Merge an approved planner adapter locally for llama.cpp GGUF conversion."""

import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from train import BASES, load_model


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", choices=BASES, required=True)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--adapter", type=Path, required=True)
    parser.add_argument("--heldout-gate", type=Path, required=True)
    parser.add_argument("--live-gate", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--llama-cpp", type=Path, help="llama.cpp checkout containing convert_hf_to_gguf.py")
    parser.add_argument("--llama-quantize", type=Path, help="llama-quantize executable for GGUF export")
    parser.add_argument("--quantization", choices=("Q4_K_M", "Q5_K_M", "Q8_0"), default="Q4_K_M")
    args = parser.parse_args()
    args.smoke = False
    heldout = json.loads(args.heldout_gate.read_text(encoding="utf-8"))
    live = json.loads(args.live_gate.read_text(encoding="utf-8"))
    if heldout.get("pass") is not True or len(heldout.get("comparisons", [])) != 8:
        parser.error("Provide a passing GRPO report for all modes and both request variants")
    if live.get("pass") is not True or live.get("pairs", 0) < 6:
        parser.error("Provide a passing live A/B report")
    if args.out.exists():
        parser.error("--out already exists")
    if bool(args.llama_cpp) != bool(args.llama_quantize):
        parser.error("Provide both --llama-cpp and --llama-quantize to produce GGUF")
    args.out.parent.mkdir(parents=True, exist_ok=True)
    model, tokenizer = load_model(args, args.adapter)
    with tempfile.TemporaryDirectory(dir=args.out.parent) as tmp:
        staged = Path(tmp) / "merged"
        model.merge_and_unload(safe_merge=True).save_pretrained(staged)
        tokenizer.save_pretrained(staged)
        if args.llama_cpp:
            intermediate = Path(tmp) / "planner-f16.gguf"
            subprocess.run(
                [sys.executable, str(args.llama_cpp / "convert_hf_to_gguf.py"), str(staged),
                 "--outtype", "f16", "--outfile", str(intermediate)],
                check=True,
            )
            subprocess.run(
                [str(args.llama_quantize.resolve()), str(intermediate),
                 str(staged / f"planner-{args.quantization}.gguf"), args.quantization],
                check=True,
            )
        staged.rename(args.out)


if __name__ == "__main__":
    main()
