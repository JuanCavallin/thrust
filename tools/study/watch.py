"""Follow a wave live: `python watch.py <wave folder>`. Only reads; closing it stops nothing."""

import json
import re
import subprocess
import sys
import time
from pathlib import Path


def clean(text, width=170):
    """One line without control characters: this is model output going to a terminal."""
    return re.sub(r"[\x00-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]+", " ", str(text)).strip()[:width]


def describe(row):
    """What one stream line shows, as text lines."""
    if row.get("type") == "result":
        yield f"SESSION ENDED {row.get('subtype', '')} ${row.get('total_cost_usd') or 0:.2f}"
    message = row.get("message")  # some system rows hold a plain string here
    content = message.get("content") if isinstance(message, dict) else None
    for part in content if row.get("type") == "assistant" and isinstance(content, list) else []:
        if part.get("type") == "text" and part["text"].strip():
            yield "says: " + part["text"]
        elif part.get("type") == "tool_use":
            given = part.get("input") or {}
            what = next((given[k] for k in ("description", "command", "file_path", "pattern") if given.get(k)), "")
            yield f"{part.get('name')}: {what}"


def status(out, started, thinking=()):
    log = subprocess.run(["git", "log", "--oneline", "main"], cwd=out / "repo", capture_output=True, text=True,
                         encoding="utf-8", errors="replace").stdout.splitlines()
    ledger = out / "spend" / "ledger.tsv"
    rows = [x.split("\t") for x in ledger.read_text(encoding="utf-8").splitlines()] if ledger.exists() else []
    done = {r[0]: float(r[2]) for r in rows if r[1] == "spent"}
    running = len({r[0] for r in rows} - set(done))
    return (f"--- {(time.time() - started) / 60:.0f} min | {running} sessions running, {len(done)} ended | "
            f"${sum(done.values()):.2f} from ended sessions | {len(log)} commits on main, last: "
            f"{clean(log[0], 70) if log else 'none'}"
            + "".join(f" | {name} is thinking (about {n} tokens so far)" for name, n in thinking))


def main(out):
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    seen, names, thinking, next_status = {}, {}, {}, 0
    print(f"Watching {out}. Closing this tab does not stop the run.", flush=True)
    while True:
        record = out / "run.json"
        run = json.loads(record.read_text(encoding="utf-8") or "{}") if record.exists() else {}
        for path in sorted((out / "spend").glob("*.jsonl")):
            with open(path, "rb") as f:
                f.seek(seen.get(path, 0))
                for line in f:
                    if not line.endswith(b"\n"):
                        break
                    seen[path] = seen.get(path, 0) + len(line)
                    try:
                        row = json.loads(line)
                    except ValueError:
                        continue
                    if row.get("cwd"):
                        names[path] = clean(Path(row["cwd"]).name, 24)
                    if row.get("subtype") == "thinking_tokens":
                        thinking[path] = row.get("estimated_tokens") or 0
                    elif row.get("type") in ("assistant", "result"):
                        thinking.pop(path, None)
                    for text in describe(row):
                        print(f"{time.strftime('%H:%M:%S')} [{names.get(path, '?')} {path.stem[-5:]}] {clean(text)}",
                              flush=True)
        if run and time.time() >= next_status:
            print(status(out, run["started"], [(names.get(p, "?"), n) for p, n in thinking.items()]), flush=True)
            next_status = time.time() + 60
        if run.get("stopped"):
            print(f"RUN ENDED: {clean(json.dumps(run), 400)}", flush=True)
            return
        time.sleep(1)


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve())
