"""Follow a wave live: `python watch.py --out <wave folder>`. It reads the run and never stops it.

What needs a look is shown as an ALERT, once, and kept in the wave's `alerts.jsonl` for the report.
"""

import argparse
import contextlib
import ctypes
import json
import os
import re
import sqlite3
import subprocess
import sys
import time
from datetime import datetime
from pathlib import Path

# Minutes until something that waits, or a board that goes too slowly, is worth a look.
UNDECIDED, NO_MERGE, FEW_WORKERS = 15, 45, 30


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


def worked(start, end, pauses):
    """Seconds from `start` to `end` without the time that a usage limit allowed no work."""
    return end - start - sum(max(0, min(end, until) - max(start, since)) for since, until in pauses)


def when(text):
    return datetime.fromisoformat(text).timestamp()


def alive(pid):
    if os.name != "nt":
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return False
        except PermissionError:
            pass
        return True
    kernel, code = ctypes.WinDLL("kernel32"), ctypes.c_ulong()
    kernel.OpenProcess.restype = ctypes.c_void_p
    handle = ctypes.c_void_p(kernel.OpenProcess(0x1000, False, pid))  # PROCESS_QUERY_LIMITED_INFORMATION
    if not handle:
        return False
    kernel.GetExitCodeProcess(handle, ctypes.byref(code))
    kernel.CloseHandle(handle)
    return code.value == 259  # STILL_ACTIVE


def run_alerts(run, now, is_alive=alive):
    """(key, text) of what `run.json` shows is wrong."""
    for i, tail in enumerate(run.get("crashes", ())):
        yield f"crash:{i}", f"thrust failed and was started again: {tail}"
    stopped = run.get("stopped")
    if stopped:
        minutes = worked(run["started"], run["started"] + run.get("wall_sec", 0), run.get("pauses", ())) / 60
        if stopped not in ("time", "every goal is met") or minutes < run.get("at_least", 0) - 1:
            yield "ended", f"the run ended after {minutes:.0f} minutes of work: {stopped}"
    elif run.get("pid") and not is_alive(run["pid"]):
        yield f"gone:{run['pid']}", "the program that runs the wave is gone: start it again with --resume"


def board_alerts(db, run, now):
    """(key, text) of what the wave's board shows is wrong. A key without a colon can come again once it has cleared."""
    pauses = run.get("pauses", ())

    def waits(at):
        return worked(when(at), now, pauses) / 60

    for board, seq, kind, data in db.execute(
            "SELECT board_id, seq, type, data_json FROM events WHERE type IN ('task.start_failed', 'scaffold.failed')"):
        said = "a task could not be started" if kind == "task.start_failed" else "a scaffold failed"
        yield f"event:{board}:{seq}", f"{said}: {data}"
    # A merge that waits only for main to be repaired needs no reviewer.
    for item, branch, kind, at in db.execute(
            "SELECT m.id, m.branch, coalesce(m.hold_kind, 'mechanical'), m.updated_at FROM merge_items m "
            "JOIN tasks t ON t.id = m.task_id WHERE m.state IN ('held', 'stale') AND t.status = 'review' "
            "AND coalesce(m.hold_kind, '') <> 'base_red' "
            "AND NOT EXISTS (SELECT 1 FROM merge_items n WHERE n.task_id = m.task_id AND n.rowid > m.rowid) "
            "AND NOT EXISTS (SELECT 1 FROM hold_reviews h WHERE h.task_id = m.task_id AND h.at >= m.updated_at)"):
        if waits(at) >= UNDECIDED:
            yield f"hold:{item}:{at}", f"{branch} is held ({kind}) and nobody reviewed it for {waits(at):.0f} minutes"
    for key, title, at in db.execute("SELECT id, title, created_at FROM task_proposals WHERE status = 'proposed'"):
        if waits(at) >= UNDECIDED:
            yield f"proposal:{key}", f"a proposed task is undecided for {waits(at):.0f} minutes: {title}"
    for key, problem, at in db.execute(
            # One that a task at work or a task of its own takes care of is decided.
            "SELECT f.id, f.problem, f.updated_at FROM findings f LEFT JOIN tasks t ON t.id = f.owner_task "
            "WHERE f.state IN ('open', 'planner') "
            "OR (f.state = 'attached' AND coalesce(t.status, 'done') IN ('done', 'failed', 'cancelled'))"):
        if waits(at) >= UNDECIDED:
            yield f"finding:{key}", f"a finding is undecided for {waits(at):.0f} minutes: {problem}"
    if run.get("stopped"):
        return
    begun = db.execute("SELECT min(started_at) FROM runs").fetchone()[0]
    if not begun:
        return
    landed = db.execute("SELECT max(updated_at) FROM merge_items WHERE state = 'landed'").fetchone()[0]
    if waits(landed or begun) >= NO_MERGE:
        yield f"merge:{landed}", f"nothing was merged for {waits(landed or begun):.0f} minutes"
    since = now - FEW_WORKERS * 60
    # Judged only on time in which the board could work all along.
    if when(begun) <= since and worked(since, now, pauses) == now - since:
        busy = sum(max(0, min(now, when(end) if end else now) - max(since, when(start))) for start, end in
                   db.execute("SELECT started_at, ended_at FROM run_sessions WHERE started_at IS NOT NULL"))
        if busy < now - since:
            yield "workers", f"{busy / (now - since):.1f} workers on average in the last {FEW_WORKERS} minutes"


class Alerts:
    """Each alert once, also when the watch is started again."""

    def __init__(self, out):
        self.out, self.path, self.on = out, out / "alerts.jsonl", set()
        if self.path.exists():
            self.on = {json.loads(x)["key"] for x in self.path.read_text(encoding="utf-8").splitlines()}

    def look(self, run, now):
        """The alerts that are new, written down."""
        found = dict(run_alerts(run, now))
        board = self.out / "board.sqlite"
        read = not board.exists()
        if board.exists() and run.get("arm") == "board":
            # A board that is just being made, or busy, is read again a minute later.
            with contextlib.suppress(sqlite3.OperationalError), contextlib.closing(
                    sqlite3.connect(f"{board.as_uri()}?mode=ro", uri=True, timeout=10)) as db:
                found.update(board_alerts(db, run, now))
                read = True
        new = [(key, clean(text, 400)) for key, text in found.items() if key not in self.on]
        with open(self.path, "a", encoding="utf-8", newline="\n") as file:
            for key, text in new:
                file.write(json.dumps({"at": round(now), "key": key, "text": text}) + "\n")
        self.on |= {key for key, _ in new}
        if read:
            self.on -= {key for key in self.on if ":" not in key and key not in found}
        return [text for _, text in new]


def main(out):
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    seen, names, thinking, next_status, alerts = {}, {}, {}, 0, Alerts(out)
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
        if run and (run.get("stopped") or time.time() >= next_status):
            print(status(out, run["started"], [(names.get(p, "?"), n) for p, n in thinking.items()]), flush=True)
            for text in alerts.look(run, time.time()):
                print(f"{time.strftime('%H:%M:%S')} ALERT: {text}", flush=True)
            next_status = time.time() + 60
        if run.get("stopped"):
            print(f"RUN ENDED: {clean(json.dumps(run), 400)}", flush=True)
            return
        time.sleep(1)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True, help="the wave's folder")
    main(parser.parse_args().out.resolve())
