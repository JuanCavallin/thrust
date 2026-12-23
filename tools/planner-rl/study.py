"""The planner training study for `thrust loop` (`.thrust/studies.json`): facts, launch, status, collect.

Each command prints one JSON object as its last line. Exit 75 means no free GPU, 77 a login the
person has to do. The cluster is reached through the person's own SSH host alias in
THRUST_SSH_HOST; cluster settings are read there from ~/.config/thrust-rl.env, never sent."""

import argparse
import hashlib
import json
import os
import re
import shlex
import statistics
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
# What the plan reward is made of: live evidence counts only for the version it was measured on.
REWARD = ("crates/thrust-core/src/planreward.rs", "tools/planner-rl/reward.py")
PAIRS = REPO / "eval/planner-live-pairs.jsonl"
MIN_PAIRS = 6
CAPACITY, LOGIN = 75, 77
STAGES = "sft eval-sft dpo grpo eval-grpo"
STEPS = {"sft_steps": "THRUST_RL_STEPS_SFT", "dpo_steps": "THRUST_RL_STEPS_DPO", "grpo_steps": "THRUST_RL_STEPS_GRPO"}
INFRA = {"NODE_FAIL", "BOOT_FAIL", "PREEMPTED", "TIMEOUT", "OUT_OF_MEMORY", "DEADLINE"}
WAITING = {"PENDING", "CONFIGURING", "REQUEUED", "SUSPENDED"}
RUNNING = {"RUNNING", "COMPLETING", "STAGE_OUT", "RESIZING"}

PRELUDE = r"""
set -euo pipefail
[[ -f ~/.config/thrust-rl.env ]] || { echo "no ~/.config/thrust-rl.env on the cluster" >&2; exit 2; }
set -a; source ~/.config/thrust-rl.env; set +a
base=${THRUST_RL_ROOT:?Set THRUST_RL_ROOT}
code=${THRUST_RL_CODE:?Set THRUST_RL_CODE}
"""

FACTS = PRELUDE + r"""
frozen=0
python3 "$code/freeze.py" check --root "$base" >&2 && frozen=1
printf '===%s %s\n' "$frozen" "$(cat "$base/series" 2>/dev/null || echo 1)"
cat "$base/freeze.json"
"""

LAUNCH = PRELUDE + r"""
name="thrust-$key-$attempt"
# Every attempt of the run writes in the same folder, so none may still be there.
names=$(seq -s, -f "thrust-$key-%g" 1 "$attempt")
[[ -z $(squeue -h --me -n "$names" -o %i) ]] || { echo "a job of run $key exists" >&2; exit 3; }
python3 "$code/freeze.py" check --root "$base" >&2
bash "$code/slurm/gpu_capacity.sh" 2 >&2
# A run writes only in its own folder; the frozen inputs are linked, never copied over.
root="$base/studies/$key"
mkdir -p "$root/logs"
for f in thrust gepa-prompt.md freeze.json dataset dataset-waves rollouts.jsonl baseline.jsonl venv cache; do
    [[ ! -e $base/$f || -e $root/$f ]] || ln -s "$base/$f" "$root/$f"
done
export THRUST_RL_ROOT=$root
job=$(sbatch --parsable --job-name "$name" --account "${SLURM_ACCOUNT:?}" \
    --qos "${THRUST_RL_DRIVER_QOS:-${SLURM_QOS:?}}" \
    ${THRUST_RL_DRIVER_PARTITION:+--partition "$THRUST_RL_DRIVER_PARTITION"} \
    --time "$driver_time" --output "$root/logs/driver-%j.log" --error "$root/logs/driver-%j.log" \
    "$code/slurm/pipeline.sbatch" $stages)
printf '===%s\n' "${job%%;*}"
"""

STATUS = PRELUDE + r"""
name="thrust-$key-$attempt"
live=$(squeue -h --me -n "$name" -o %T)
past=$(sacct -X -n -P --name "$name" -S now-60days -o End,State)
last=$(ls -t "$base/studies/$key"/runs/*/*/gate-*.json 2>/dev/null | grep -v passed | head -1 || true)
gate=
[[ -z $last ]] || gate=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["pass"])' "$last" 2>/dev/null || true)
printf '===%s\n===%s\n===%s\n' "$gate" "$(head -1 <<< "$live")" "$(sort <<< "$past" | tail -1)"
"""

COLLECT = PRELUDE + r"""
cd "$base/studies/$key"
jobs=$(ls logs | sed -n 's/^.*-\([0-9][0-9]*\)\.out$/\1/p' | sort -u | paste -sd, -)
echo ===
[[ -z $jobs ]] || sacct -j "$jobs" -X -n -P -o ElapsedRaw,AllocTRES
for stage in sft grpo; do
    gate=$(ls -t runs/*/$stage/gate-*.json 2>/dev/null | grep -v passed | head -1 || true)
    [[ -n $gate ]] || continue
    printf '===%s %s\n' "$stage" "$(sha256sum "$gate" | cut -d' ' -f1)"
    cat "$gate"
done
"""


class Miss(Exception):
    def __init__(self, code, why):
        super().__init__(why)
        self.code = code


def remote(script, **values):
    """Runs `script` on the cluster; its output from the first `===` line on."""
    host = os.environ.get("THRUST_SSH_HOST", "")
    if not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.@-]*", host):
        raise Miss(1, "no SSH host: run `thrust loop allow --ssh-host <alias>`")
    head = "".join(f"export {k}={shlex.quote(str(v))}\n" for k, v in values.items())
    done = subprocess.run(
        ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=20", host, "bash", "-s"],
        input=(head + script).encode(), capture_output=True, timeout=110,
    )
    err = done.stderr.decode(errors="replace").strip()
    if done.returncode == 255:
        login = re.search(r"permission denied|authentication|passphrase|host key verification", err, re.I)
        raise Miss(LOGIN if login else 1, err[-400:] or "ssh failed")
    if done.returncode:
        raise Miss(CAPACITY if done.returncode == CAPACITY else 1, err[-400:] or f"exit {done.returncode}")
    out = done.stdout.decode(errors="replace").replace("\r", "")
    # A login banner may come first.
    start = out.find("===")
    if start < 0:
        raise Miss(1, "the cluster answered without a result")
    return out[start:]


def reward_version(repo=REPO):
    digest = hashlib.sha256()
    for name in REWARD:
        digest.update((repo / name).read_bytes().replace(b"\r\n", b"\n"))
    return digest.hexdigest()[:16]


def live_evidence(path, version):
    """Whether plan reward tracks live speed, from pairs measured under this reward version."""
    from eval import ranks

    rows = []
    if path.is_file():
        rows = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]
    rows = {row["id"]: row for row in rows if row.get("reward") == version}.values()
    rows = [r for r in rows if r["baseline"]["wall_sec"] > 0 and r["candidate"]["wall_sec"] > 0]
    rho = 0.0
    if len(rows) >= 2:
        try:
            rho = statistics.correlation(
                ranks([r["tier2_delta"] for r in rows]),
                ranks([r["baseline"]["wall_sec"] / r["candidate"]["wall_sec"] for r in rows]),
            )
        except statistics.StatisticsError:
            pass
    landed = sum(int(r["candidate"]["landed"]) - int(r["baseline"]["landed"]) for r in rows)
    alone = [r for r in rows if "single" in r]
    return {"live_pairs": len(rows), "live_spearman": rho, "live_landed_delta": landed,
            "live_single_pairs": len(alone),
            "live_single_delta": sum(int(r["candidate"]["landed"]) - int(r["single"]["landed"]) for r in alone)}


def ready(metrics):
    """Whether live runs support training: enough pairs, and no fewer landed than one agent alone."""
    return min(metrics["live_pairs"], metrics["live_single_pairs"]) >= MIN_PAIRS and metrics["live_spearman"] > 0 \
        and metrics["live_landed_delta"] >= 0 and metrics["live_single_delta"] >= 0


def facts(_key):
    metrics = live_evidence(PAIRS, reward_version())
    if not ready(metrics):
        # Nothing can launch: leave the cluster alone.
        return {"metrics": {**metrics, "frozen": 0}, "manifest": "unchecked"}
    head, _, manifest = remote(FACTS).partition("\n")
    frozen, series = head[3:].split()
    files = json.loads(manifest)["files"]
    heldout = sorted((n, h) for n, h in files.items() if "heldout" in n)
    if not heldout:
        raise Miss(1, "freeze.json names no held-out file")
    digest = lambda v: hashlib.sha256(json.dumps(v, sort_keys=True).encode()).hexdigest()
    return {
        "metrics": {**metrics, "frozen": int(frozen)}, "manifest": digest(files),
        "series": int(series), "heldout": digest(heldout),
    }


def attempt():
    """Part of the job's name: a retry must not read the state of the job before it."""
    return int(os.environ.get("THRUST_STUDY_ATTEMPT") or 1)


def launch(key):
    params = json.loads(os.environ.get("THRUST_STUDY_PARAMS") or "{}")
    unknown = params.keys() - STEPS.keys()
    if unknown:
        raise Miss(1, f"unknown parameters: {sorted(unknown)}")
    steps = {STEPS[k]: int(v) for k, v in params.items()}
    out = remote(LAUNCH, key=key, attempt=attempt(), stages=STAGES, driver_time="2-00:00:00", THRUST_RL_ATTEMPTS=2,
                 THRUST_RL_WALLTIME="1-00:00:00",
                 THRUST_STUDY_TRY=int(os.environ.get("THRUST_STUDY_TRY") or 1), **steps)
    job = out[3:].strip()
    if not job.isdigit():
        raise Miss(1, f"unexpected sbatch reply: {job[:100]}")
    return {"job_id": job}


def job_state(gate, live, past):
    if live:
        return "queued" if live in WAITING else "running"
    state = past.split("|")[-1].split()[0] if past else ""
    if not state:
        return "absent"
    if state in WAITING:
        return "queued"
    if state in RUNNING:
        return "running"
    # A held-out gate that says no ends the driver with an error, and is a result. An error after
    # a gate that passed is a crash.
    if state == "COMPLETED" or (gate == "False" and state == "FAILED"):
        return "done"
    return "infra_failed" if state in INFRA else "failed"


def status(key):
    gate, live, past = (line[3:].strip() for line in remote(STATUS, key=key, attempt=attempt()).splitlines()[:3])
    return {"state": job_state(gate, live, past)}


def gpu_hours(lines):
    total = 0.0
    for line in lines:
        seconds, _, tres = line.partition("|")
        gpus = re.search(r"gres/gpu=(\d+)", tres)
        if seconds.isdigit() and gpus:
            total += int(seconds) * int(gpus[1]) / 3600
    return total


def results(text):
    first, *gates = re.split(r"^===", text, flags=re.M)[1:]
    metrics, artifacts, stage = {"heldout_pass": 0}, {}, None
    for part in gates:
        head, _, body = part.partition("\n")
        stage, artifacts[f"{head.split()[0]}-gate"] = head.split()
        report = json.loads(body)
        arm = report.get("arms", {}).get("candidate", report)
        metrics.update(valid_rate=arm["valid_rate"], truncations=arm["truncations"])
        passed = report["pass"]
        if stage == "grpo":
            deltas = [c["mean_deltas"]["scalar"] for c in report["comparisons"]]
            # A cluster checkout that ignores the try number would let a later try pass too easily.
            nth = int(os.environ.get("THRUST_STUDY_TRY") or 1)
            if any(c.get("try", 1) < nth for c in report["comparisons"]):
                raise Miss(1, "the cluster's eval.py is older than this study.py")
            metrics.update(reward_delta=statistics.mean(deltas), heldout_pass=int(report["pass"]))
    if stage is None:
        raise Miss(1, "the run left no held-out gate")
    if stage == "sft":
        if passed:
            raise Miss(1, "the first gate passed and the last one is missing")
        # It never got past the first stage: no gain over the baseline.
        metrics["reward_delta"] = 0.0
    return {"metrics": metrics, "artifacts": artifacts, "gpu_hours": gpu_hours(first.splitlines())}


def collect(key):
    return results(remote(COLLECT, key=key))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("facts", "launch", "status", "collect"))
    command = parser.parse_args(argv).command
    key = os.environ.get("THRUST_RUN_KEY", "")
    try:
        if command != "facts" and not re.fullmatch(r"[A-Za-z0-9_-]{1,80}", key):
            raise Miss(1, "no THRUST_RUN_KEY")
        print(json.dumps({"facts": facts, "launch": launch, "status": status, "collect": collect}[command](key)))
    except Miss as miss:
        print(miss, file=sys.stderr)
        return miss.code
    except (OSError, ValueError, KeyError, TypeError, subprocess.TimeoutExpired) as error:
        print(f"{command}: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
