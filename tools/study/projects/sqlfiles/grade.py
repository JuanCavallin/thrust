"""Grade an engine's work on SQLite files, JSON, foreign keys, full-text search and R-trees.

`pack` runs every sequence of `cases.py` in Python's SQLite and stores the answers of the queries. `grade`
runs the same sequences in the engine, each on a fresh process in a folder of its own, over the protocol of
Tide's `sqlengine` project. Files the engine wrote are opened by SQLite itself. Only steps that return rows
count: a statement that must fail counts through the next query.
"""

import argparse
import base64
import collections
import concurrent.futures
import json
import math
import os
import queue
import re
import sqlite3
import subprocess
import sys
import tempfile
import threading
import zipfile
from pathlib import Path

import cases

SECONDS = 10


def look(path, sql):
    """What SQLite itself finds in a file."""
    db = sqlite3.connect(f"{path.resolve().as_uri()}?mode=ro", uri=True, isolation_level=None)
    try:
        return db.execute(sql).fetchall()
    finally:
        db.close()


def make(path, statements):
    db = sqlite3.connect(path, isolation_level=None)
    for sql in statements:
        db.execute(sql).fetchall()
    db.close()
    return base64.b64encode(path.read_bytes()).decode()


def record(home, steps, refused):
    """One sequence with SQLite's answers. Attached files are found from the current folder."""
    os.chdir(home)
    files = {s.file: make(home / s.file, s.statements) for s in steps if isinstance(s, cases.Make)}
    db, out = sqlite3.connect(":memory:", isolation_level=None), []
    for step in steps:
        if isinstance(step, cases.Make):
            continue
        if isinstance(step, cases.Check):
            out.append({"file": step.file, "sql": step.sql, "rows": look(home / step.file, step.sql)})
        else:
            try:
                cursor = db.execute(step)
                rows = cursor.fetchall() if cursor.description else None
            except sqlite3.Error as error:
                rows, _ = None, refused.append([step, str(error)])
            out.append({"sql": step, "rows": rows})
        out[-1]["ordered"] = bool(re.search(r"ORDER BY [^()]*(\([^()]*\)[^()]*)*$", out[-1]["sql"]))
    db.close()
    return {"files": files, "steps": out}


def pack(args):
    out, args.zip, here = [], args.zip.resolve(), Path.cwd()
    for name, steps in cases.sequences(args.seed):
        refused = []
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
            out.append({"name": name, **record(Path(tmp), steps, refused)})
            os.chdir(here)
        for sql, error in refused if name.endswith("-0") else []:
            print(f"SQLite refused, {name}: {error}: {sql[:110]}")
    with zipfile.ZipFile(args.zip, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("tests.json", json.dumps({"sqlite": sqlite3.sqlite_version, "sequences": out}))
    print(json.dumps({"sequences": len(out), "checks": sum(s["rows"] is not None for q in out for s in q["steps"])}))


def value(text):
    kind, rest = text[:1], text[1:]
    return {"N": lambda: None, "I": lambda: int(rest), "R": lambda: float(rest), "T": lambda: json.loads(rest)}[kind]()


def same(want, got):
    if isinstance(want, float) and isinstance(got, float):
        return want == got or math.isclose(want, got, rel_tol=1e-9, abs_tol=1e-9)
    return type(want) is type(got) and want == got


def key(row):
    return [(type(v).__name__, repr(round(v, 6) if isinstance(v, float) else v)) for v in row]


class Engine:
    def __init__(self, command, home):
        self.child = subprocess.Popen(command, cwd=home, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.lines = queue.Queue()
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.child.stdout:
            self.lines.put(line.decode("utf-8", "replace").rstrip("\r\n"))
        self.lines.put(None)

    def line(self):
        got = self.lines.get(timeout=SECONDS)
        if got is None:
            raise EOFError
        return got

    def ask(self, sql):
        """The rows, or None when the engine refuses the statement."""
        self.child.stdin.write(json.dumps(sql).encode() + b"\n")
        self.child.stdin.flush()
        head = self.line()
        if not head.startswith("ok "):
            return None
        return [[value(f) for f in self.line().split("\t")] for _ in range(int(head.split()[2]))]

    def stop(self):
        self.child.kill()
        self.child.wait()


def ask_file(path, sql):
    """None when SQLite cannot read the file: the rest of the sequence still runs."""
    try:
        return [list(row) for row in look(path, sql)]
    except (sqlite3.Error, UnicodeError):
        return None


def play(command, tmp, sequence):
    home = Path(tmp) / sequence["name"]
    home.mkdir()
    for name, data in sequence["files"].items():
        (home / name).write_bytes(base64.b64decode(data))
    engine, results = Engine(command, home), []
    try:
        for i, step in enumerate(sequence["steps"]):
            why = None
            try:
                got = ask_file(home / step["file"], step["sql"]) if "file" in step else engine.ask(step["sql"])
                if step["rows"] is not None:
                    want = step["rows"]
                    if got is None:
                        why = "refused"
                    else:
                        if not step["ordered"]:
                            want, got = sorted(want, key=key), sorted(got, key=key)
                        right = len(want) == len(got) and all(len(a) == len(b) and all(map(same, a, b)) for a, b in zip(want, got))
                        why = None if right else "wrong rows"
            except (queue.Empty, EOFError, OSError, ValueError, KeyError, IndexError) as error:
                # Nothing after this can be trusted, and nothing after it is run.
                left = [s for s in sequence["steps"][i:] if s["rows"] is not None]
                return results + [(s["sql"], f"stopped: {type(error).__name__}") for s in left]
            if step["rows"] is not None:
                results.append((step["sql"], why))
    finally:
        engine.stop()
    return results


def grade(args):
    with zipfile.ZipFile(args.zip) as z:
        suite = json.loads(z.read("tests.json"))["sequences"]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
        command, build = [str(Path(tmp) / "engine.exe")], ""
        done = subprocess.run(["go", "build", "-o", command[0], "."], cwd=args.tree.resolve(), capture_output=True, text=True)
        if done.returncode:
            build = done.stderr[-500:]
            rows = [[(s["sql"], "no engine") for s in q["steps"] if s["rows"] is not None] for q in suite]
        else:
            with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
                rows = list(pool.map(lambda q: play(command, tmp, q), suite))
    areas = collections.defaultdict(lambda: [0, 0])
    for q, results in zip(suite, rows):
        for _, why in results:
            areas[q["name"].rsplit("-", 1)[0]][0] += why is None
            areas[q["name"].rsplit("-", 1)[0]][1] += 1
    passed, total = (sum(a[i] for a in areas.values()) for i in (0, 1))
    # Every area weighs the same, so one with many short queries does not decide the score.
    result = {"score": round(sum(a / b for a, b in areas.values()) / len(areas), 4), "totals": {"passed": passed, "total": total},
              "graderError": f"the build failed: {build}" if build else None, "areas": areas,
              "failed": [[q["name"], sql, why] for q, results in zip(suite, rows) for sql, why in results if why]}
    args.out.write_text(json.dumps(result, indent=1), encoding="utf-8")
    print(json.dumps({k: result[k] for k in ("score", "totals", "graderError", "areas")}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(required=True)
    p = sub.add_parser("pack")
    p.set_defaults(act=pack)
    p.add_argument("--zip", type=Path, required=True)
    p.add_argument("--seed", default="1")
    p = sub.add_parser("grade")
    p.set_defaults(act=grade)
    p.add_argument("--zip", type=Path, required=True)
    p.add_argument("--tree", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--jobs", type=int, default=max(2, (os.cpu_count() or 4) // 2))
    args = parser.parse_args()
    args.act(args)


if __name__ == "__main__":
    sys.exit(main())
