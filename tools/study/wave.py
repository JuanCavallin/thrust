"""Run and grade one wave of a large task: one plain agent, or a thrust board.

`setup` and `grade` cost nothing. `run` starts paid sessions only with `--spend`; without it, it
prints what it would do. The task and its grader come from `projects/` here, or else from a Tide
checkout, which is only read.
"""

import argparse
import contextlib
import ctypes
import json
import math
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
EXE = ".exe" if os.name == "nt" else ""
GIT = ("git", "-c", "user.name=study", "-c", "user.email=study@localhost", "-c", "commit.gpgsign=false")
TOOLS = "Bash,Read,Edit,Write,Glob,Grep,Agent"
SESSION = ("-p", "--strict-mcp-config", "--setting-sources", "project,local")
# The only words that differ between the arms.
SUBAGENTS = "\n\nYou may use subagents."
NOTE = "\n\nCommit your work with git as you go. Build the widest correct coverage first."
# A session once cleared a hung test with `taskkill /IM python.exe`: that also stopped this controller.
RULE = ("\n\nOther work is running on this computer. Stop only processes you started, by process id: never "
        "stop processes by name.")
MORE = ("\n\nThe repository already holds part of this. Read what is there, then build the most valuable "
        "missing scope. Do not redo finished work.")
TIERS = {"cheap": "claude-haiku-5-5", "standard": "claude-sonnet-5-6", "frontier": "claude-opus-5-6"}
MERGE = {"fix-scope": "fixScope", "wait-for-fix": "waitForFix", "group-conflicts": "groupConflicts",
         "join-running": "joinRunning", "fold-ready": "foldReady"}
# Look at main as a whole after this many landings.
CHECKUP = 6
# What only a board has. `--off <name>` leaves one out, to measure it.
SWITCHES = ("routing", "scaffold", *MERGE, "checkup")
# Minutes a board gets past its own time limit to stop by itself, and how often one that crashed is started again.
SPARE, RESTARTS = 5, 3
# How often a run looks for a usage limit, and what a limit that names no reset is given, as `thrust run` does.
LOOK, BACKOFF = 5, 300
# `thrust run` starts nothing new once a usage window is this full (`LOW_USAGE`), before any session is refused.
CLOSED = 0.95
# Strings that show a session went looking for the hidden grader.
LEAKS = ("project-bench", "chibicc", "c-testsuite", "sqllogictest", "js-conformance", "test262/test",
         "test262/harness", "unit/type/", "c-torture", "intl402", "unit/scripting", "unit/functions", "redismore",
         "sqlfiles", "cnative")


def project(tide, name):
    own = HERE / "projects" / name
    if own.is_dir():
        return own
    if not tide:
        raise ValueError(f"{name} is not in {own.parent}: name a Tide checkout with --tide")
    return Path(tide) / "tools" / "project-bench" / "projects" / name


def parts(tide, name):
    """The folders of a project made of several others: {folder: (its project, the older one it must keep)}.

    `parts.json` is a list of projects, each in a folder of its own name, or {folder: {"new", "keep"}}.
    """
    listed = project(tide, name) / "parts.json"
    rows = json.loads(listed.read_text(encoding="utf-8")) if listed.is_file() else []
    return {f: (r["new"], r["keep"]) for f, r in rows.items()} if isinstance(rows, dict) else {f: (f, None) for f in rows}


def statement(tide, name):
    text = (project(tide, name) / "statement.md").read_text(encoding="utf-8")
    return text + "".join(f"\n\n# Part `{folder}/`\n\n{statement(tide, new)}"
                          for folder, (new, _) in parts(tide, name).items())


def git(repo, *args):
    return subprocess.run([*GIT, *args], cwd=repo, check=True, capture_output=True, text=True,
                          encoding="utf-8").stdout.strip()


def setup(args):
    """A repository with the request, and the code to start from if any, and the capped Claude, in a new folder."""
    out = args.out.resolve()
    if out.is_relative_to(HERE.parents[1]):
        raise ValueError("Keep --out outside this repository: the agents would see its instructions")
    out.mkdir(parents=True)
    (out / "repo").mkdir()
    (out / "spend").mkdir()
    if args.start:
        # One commit without its history: how the code came to be is not part of the task.
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
            git(args.start.resolve(), "archive", "-o", str(Path(tmp) / "start.tar"), args.commit)
            with tarfile.open(Path(tmp) / "start.tar") as tar:
                tar.extractall(out / "repo", filter="data")
    for path in (out / "request.md", out / "repo" / "REQUEST.md"):
        path.write_text(statement(args.tide, args.project), encoding="utf-8", newline="\n")
    git(out / "repo", "init", "-q", "-b", "main")
    git(out / "repo", "add", ".")
    git(out / "repo", "commit", "-q", "-m", "the starting code and the request" if args.start else "the request")
    subprocess.run(["rustc", "--edition", "2021", "-O", "-o", str(out / f"capped_claude{EXE}"),
                    str(HERE / "capped_claude.rs")], check=True)
    start = {"start": git(args.start.resolve(), "rev-parse", args.commit)} if args.start else {}
    (out / "wave.json").write_text(json.dumps({"project": args.project, **start}), encoding="utf-8")


def switch_on(out, off):
    """Commit the board's settings, so every worktree has them, without what `off` names."""
    settings = {"merge": {key: True for name, key in MERGE.items() if name not in off}}
    if "checkup" not in off:
        settings["merge"].update({"checkupEvery": CHECKUP, "checkupReview": True})
    if "routing" not in off:
        settings["tiers"] = {tier: {"model": model} for tier, model in TIERS.items()}
    if "scaffold" not in off:
        settings["scaffold"] = True
    path = out / "repo" / ".thrust" / "settings.json"
    path.parent.mkdir(exist_ok=True)
    path.write_text(json.dumps(settings, indent=2) + "\n", encoding="utf-8", newline="\n")
    git(out / "repo", "add", "-f", ".thrust/settings.json")
    git(out / "repo", "commit", "-q", "-m", "board settings")


def carry_memory(out, last):
    """Start from the memory per session that an earlier wave measured: a new database has no measurement."""
    key = "runner.sessionMem"
    with contextlib.closing(sqlite3.connect(f"{(last / 'board.sqlite').resolve().as_uri()}?mode=ro", uri=True)) as db:
        found = db.execute("SELECT value FROM meta WHERE key = ?", (key,)).fetchone()
    if found:
        with contextlib.closing(sqlite3.connect(out / "board.sqlite")) as db, db:
            db.execute("INSERT OR IGNORE INTO meta (key, value) VALUES (?, ?)", (key, found[0]))
    return found and int(found[0])


def capped_env(out, claude, cap, session_cap, model, route=False):
    """The environment every session of the wave runs in: no API keys, no outer session."""
    drop = ("ANTHROPIC_", "CLAUDE", "THRUST_")
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(drop)}
    caps = {"THRUST_CAP_USD": str(cap), "THRUST_CAP_SESSION_USD": str(session_cap)} if cap else {}
    caps.update({"THRUST_CAP_ROUTE": "1"} if route else {})
    return {**env, **caps, "THRUST_CLAUDE_BIN": str(out / f"capped_claude{EXE}"), "THRUST_CAP_BIN": str(claude),
            "THRUST_CAP_LEDGER": str(out / "spend" / "ledger.tsv"), "THRUST_CAP_MODEL": model,
            "THRUST_BOARD_DB": str(out / "board.sqlite"), "CLAUDE_CODE_SUBAGENT_MODEL": model,
            # Wait for subagents as long as they work: only the time limit of the run ends them.
            "CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS": "0"}


def contain(child):
    """Put a new process in a job, which also holds processes whose own parent has exited."""
    if os.name != "nt":
        return None
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateJobObjectW.restype = ctypes.c_void_p
    job = ctypes.c_void_p(kernel.CreateJobObjectW(None, None))
    # JOBOBJECT_EXTENDED_LIMIT_INFORMATION, with only LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE.
    limits = bytearray(144 if ctypes.sizeof(ctypes.c_void_p) == 8 else 112)
    limits[16:20] = (0x2000).to_bytes(4, "little")
    if not (job and kernel.SetInformationJobObject(job, 9, bytes(limits), len(limits))
            and kernel.AssignProcessToJobObject(job, ctypes.c_void_p(int(child._handle)))):
        child.kill()
        raise ctypes.WinError(ctypes.get_last_error())
    return job


def end_tree(child, job):
    """Stop everything the process started."""
    if job:
        kernel = ctypes.WinDLL("kernel32")
        kernel.TerminateJobObject(job, 1)
        kernel.CloseHandle(job)
    else:
        try:
            os.killpg(child.pid, 9)
        except ProcessLookupError:
            pass


def moment(started, minutes, pauses):
    """When a run had worked for `minutes`: time it could only wait for a usage limit to reset is not counted."""
    at = started + minutes * 60
    for start, until in pauses:
        if start < at:
            at += until - start
    return at


def limit_in(line, is_board, now):
    """(when it ends, whether a session was refused) if this line of a session's output reports a usage limit."""
    if b"rate_limit_info" not in line:
        return None
    try:
        row = json.loads(line)
    except ValueError:
        return None
    # Only the event's own fields: a session may quote such a line in a message.
    info = isinstance(row, dict) and row.get("type") == "rate_limit_event" and row.get("rate_limit_info")
    if not isinstance(info, dict):
        return None
    if info.get("status") == "rejected":
        return info.get("resetsAt") or now + BACKOFF, True
    # The fullest window, read as `plan_window` in the runner does: above 2 it is a percentage.
    windows = [(w["utilization"] / (100 if w["utilization"] > 2 else 1), w.get("resetsAt"))
               for w in (info, *(info.get("unifiedWindows") or {}).values()) if w.get("utilization") is not None]
    used, until = max(windows, key=lambda w: w[0], default=(0, None))
    return (until or now + BACKOFF, False) if is_board and used >= CLOSED else None


class Clock:
    """The time a run has left. It stands still from a usage limit's last work until the limit resets."""

    def __init__(self, out, started, minutes, at_least=0, is_board=False, pauses=(), save=lambda: None):
        self.out, self.started, self.minutes, self.at_least = out, started, minutes, at_least
        self.is_board, self.save = is_board, save
        self.pauses, self.refused_until = [list(p) for p in pauses], 0
        self.read = {path: (size, size) for path, size in self.files()}

    def files(self):
        """What grows while the run works: each session's output, and git's record of when main moved."""
        main = self.out / "repo" / ".git" / "logs" / "refs" / "heads" / "main"
        for path in (*(self.out / "spend").glob("*.jsonl"), main):
            with contextlib.suppress(FileNotFoundError):
                # Through a handle: Windows updates the folder's own record of an open file's size late.
                with open(path, "rb") as file:
                    yield path, file.seek(0, os.SEEK_END)

    def paused(self):
        """When each wait for Claude that thrust recorded ends: its planner and reviewer calls report no event."""
        with contextlib.suppress(sqlite3.OperationalError):  # no board yet, or a busy one: look again
            return [datetime.fromisoformat(at).timestamp() for at, in rows(
                self.out, "SELECT until_at FROM usage_pauses WHERE provider = 'claude' AND reason <> 'auth'")]
        return []

    def look(self):
        """Note a limit that a session has met since the last look."""
        now, worked, found = time.time(), False, []
        for path, size in list(self.files()):
            start, last = self.read.get(path, (0, 0))
            if size == last:
                continue
            worked = True
            with open(path, "rb") as file:
                file.seek(start)
                new = file.read(size - start)
            whole = new.rfind(b"\n") + 1
            self.read[path] = (start + whole, size)
            if path.suffix == ".jsonl":
                found += [x for x in (limit_in(line, self.is_board, now) for line in new[:whole].splitlines()) if x]
        if self.is_board:
            found += [(until, True) for until in self.paused()]
        before = json.dumps(self.pauses)
        # Sessions already at work may go on under a limit: the pause starts with the last sign of work.
        if worked and self.pauses and now < self.pauses[-1][1]:
            self.pauses[-1][0] = now
        for until, refused in found:
            if until <= now:
                continue
            if refused:
                self.refused_until = max(self.refused_until, until)
            if self.pauses and now < self.pauses[-1][1]:
                self.pauses[-1][1] = max(self.pauses[-1][1], until)
            else:
                self.pauses.append([now, until])
        if json.dumps(self.pauses) != before:
            self.save()

    def left(self):
        self.look()
        return moment(self.started, self.minutes, self.pauses) - time.time()

    def least_left(self):
        return moment(self.started, self.at_least, self.pauses) - time.time()

    def rest(self):
        """Wait until sessions are no longer refused; False if they are not."""
        self.look()
        if time.time() >= self.refused_until:
            return False
        print(f"usage limit: waiting until {time.ctime(self.refused_until)}", flush=True)
        while (wait := self.refused_until + LOOK - time.time()) > 0:
            time.sleep(min(wait, 60))
        return True


def bounded(command, cwd, env, left, log, stdin=""):
    """Run a command until it ends or no time is left; True if it was stopped. Nothing it started stays."""
    with open(log, "ab") as sink:
        child = subprocess.Popen(command, cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=sink, stderr=sink,
                                 start_new_session=os.name != "nt")
        job = contain(child)
        try:
            data, wait = stdin.encode(), max(1, left())
            while wait > 0:
                try:
                    child.communicate(data, timeout=min(wait, LOOK))
                    return False
                except subprocess.TimeoutExpired:
                    # A limit met since then moves the end.
                    data, wait = None, left()
            return True
        finally:
            end_tree(child, job)
            child.wait()


def thrust(args, env, *command):
    done = subprocess.run([str(args.thrust.resolve()), *command], cwd=args.out.resolve() / "repo", env=env,
                          capture_output=True, text=True, encoding="utf-8")
    if done.returncode:
        text = done.stderr or done.stdout
        # The reason comes first and the usage text after it, so a cut must keep the start.
        text = text if len(text) <= 2000 else f"{text[:1000]}\n[...]\n{text[-1000:]}"
        raise RuntimeError(f"thrust {' '.join(command[:2])}: {text}")
    return done.stdout


def run(args):
    out = args.out.resolve()
    if (args.cap is None) != (args.session_cap is None):
        raise ValueError("--cap and --session-cap go together")
    if args.at_least and (args.cap is not None or args.at_least > args.minutes):
        raise ValueError("--at-least needs a --minutes that is no shorter, and no --cap")
    is_board = args.arm == "board"
    env = capped_env(out, args.claude, args.cap, args.session_cap, args.model, is_board and "routing" not in args.off)
    # Both arms hear the same words: whatever else a board's planner or workers need to know is thrust's to say.
    request = (out / "request.md").read_text(encoding="utf-8") + NOTE + RULE
    what = {"arm": args.arm, "model": args.model, "cap_usd": args.cap, "session_cap_usd": args.session_cap,
            "minutes": args.minutes, "at_least": args.at_least, "workers": args.workers if is_board else 1}
    if is_board:
        what.update({"on": [s for s in SWITCHES if s not in args.off],
                     "reserve": args.reserve, "memory_from": str(args.memory_from) if args.memory_from else None})
    if not args.spend:
        print(json.dumps({"would_run": what, "note": "add --spend to start paid sessions"}, indent=2))
        return
    record = out / "run.json"
    past = json.loads(record.read_text(encoding="utf-8")) if record.exists() else None
    if args.resume and (not past or past.get("stopped") or past["arm"] != args.arm):
        raise ValueError(f"{record} holds no interrupted {args.arm} run to resume")
    if past and not args.resume:
        raise ValueError(f"{record} exists: this folder already ran. Use a new one for another run")
    started = past["started"] if past else time.time()
    if past:
        what["resumed_after_sec"] = round(time.time() - started)
        what.update({k: past[k] for k in ("crashes", "idle_rounds") if k in past})

    def save():
        record.write_text(json.dumps(what, indent=2), encoding="utf-8")

    clock = Clock(out, started, args.minutes, args.at_least, is_board, past.get("pauses", ()) if past else (), save)
    what.update({"started": started, "pauses": clock.pauses, "pid": os.getpid()})
    save()

    def note(rounds, stopped):
        what.update({"wall_sec": round(time.time() - started), "rounds": rounds, "stopped": stopped,
                     "cost_usd": spent(out), "sessions_without_a_cost": unsettled(out)})
        save()

    (one_board if is_board else sessions)(args, env, request, clock, what, note, past)
    print(record.read_text(encoding="utf-8"))


def sessions(args, env, request, clock, what, note, past):
    """One plain session after another while there is time and money and the last one added a commit.

    Before the least time, which no session is told, one without a commit only makes the next wait, longer each time.
    """
    out = args.out.resolve()
    rounds, stopped, idle = int(bool(past)), None, 0
    while not stopped:
        before = git(out / "repo", "rev-parse", "main")
        late = single(args, env, request + (MORE if rounds else ""), clock, out / "run.log")
        rounds += 1
        refused = clock.rest()
        if late or clock.left() <= 0:
            stopped = "time"
        elif not refused and git(out / "repo", "rev-parse", "main") == before:
            stopped = "no new commit"  # a refused session ended for the limit, not for want of work
        if stopped and stopped != "time" and clock.least_left() > 0:
            what.setdefault("idle_rounds", []).append(stopped)
            time.sleep(max(0, min(5 * 2 ** min(idle, 7), clock.least_left())))
            idle, stopped = idle + 1, None
        elif not stopped:
            idle = 0
        note(rounds, stopped)


def single(args, env, request, clock, log):
    """One plain session; True when the time limit stopped it."""
    command = [env["THRUST_CLAUDE_BIN"], *SESSION, "--output-format", "stream-json", "--verbose",
               "--permission-mode", "acceptEdits", "--model", args.model, "--tools", TOOLS,
               "--allowedTools", *TOOLS.split(",")]
    return bounded(command, args.out.resolve() / "repo", env, clock.left, log, request + SUBAGENTS)


def one_board(args, env, request, clock, what, note, past):
    """One board from the request to its last goal: `thrust run --unattended` plans, works, reviews and merges.

    A crashed run goes on with the same board, because it asks for the same request and thrust finds the open board.
    """
    out = args.out.resolve()
    if not past:
        switch_on(out, args.off)
    # Listing makes the database, which must be there to take an earlier wave's measurement.
    thrust(args, env, "board", "list", "--json")
    if args.memory_from:
        carry_memory(out, args.memory_from)
    asked, log = out / "unattended-request.md", out / "run.log"
    asked.write_text(request, encoding="utf-8", newline="\n")
    rounds, stopped = past.get("rounds", 1) if past else 0, None
    full = Full(out, args.cap, args.session_cap)
    failed, landed = 0, merged(out)
    while not stopped:
        mine = last_board(out)
        if mine and mine[1] == "done":
            stopped = "every goal is met"  # it ended just before the crash; thrust would start another board
            break
        minutes = max(1, math.ceil(clock.left() / 60))
        least = min(minutes, math.ceil(max(0, clock.least_left()) / 60))
        begun = log.stat().st_size if log.exists() else 0
        rounds += 1
        note(rounds, None)
        late = bounded([str(args.thrust.resolve()), "run", "--unattended", "--request", str(asked), "--json",
                        "--workers", str(args.workers), "--reserve", args.reserve, "--on-usage-limit", "wait",
                        "--minutes", str(minutes), *(("--at-least", str(least)) if least else ())],
                       out / "repo", env, lambda: 0 if full.now() else clock.left() + SPARE * 60, log)
        report, tail = reported(log, begun)
        if late:
            stopped = "the cap" if full.met else "time"
        elif report is None:
            # No report: thrust refused the run or died, which more time does not explain.
            what.setdefault("crashes", []).append(tail)
            # A long run may meet a few: only those in a row, with nothing merged between them, are a reason to stop.
            now = merged(out)
            failed, landed = (failed + 1 if now == landed else 1), now
            if failed > RESTARTS:
                stopped = f"thrust failed {failed} times: {tail}"
            else:
                time.sleep(LOOK)
        elif last_board(out)[1] == "done":
            stopped = "every goal is met"
        else:
            stopped = report["aborted"] or ("time" if clock.left() <= 60 else "thrust ended the run")
        if report:
            what["unmerged"] = report.get("unmerged", [])
    note(rounds, stopped)  # before the details: a run that ended must not look interrupted when one can't be read
    if mine := last_board(out):
        what.update({"board": mine[0], "goals": goals(out, mine[0]),
                     "held": held(thrust(args, env, "merge", "status", "--board", mine[0], "--json"))})
    note(rounds, stopped)


class Full:
    """Whether the cap allows no more work: it has no room for a session, and none runs and nothing merges."""

    def __init__(self, out, cap, session_cap):
        self.out, self.cap, self.session_cap, self.looks, self.met = out, cap, session_cap, 0, False

    def now(self):
        if not self.cap:
            return False
        idle = spent(self.out) + self.session_cap > self.cap + 1e-9 and not (unsettled(self.out) and self.working())
        # A session's change is queued to merge a moment after the session ends, so one look says too little.
        self.looks = self.looks + 1 if idle and not self.merging() else 0
        self.met = self.looks >= 3
        return self.met

    def working(self):
        """Whether a session still runs: one that was killed stays unsettled in the ledger for good."""
        return self.any("SELECT 1 FROM tasks WHERE status IN ('queued', 'running') UNION ALL "
                        "SELECT 1 FROM controller_calls WHERE state = 'started' LIMIT 1")

    def merging(self):
        return self.any("SELECT 1 FROM merge_items WHERE state IN ('queued', 'running') LIMIT 1")

    def any(self, query):
        try:
            return bool(rows(self.out, query))
        except sqlite3.OperationalError:
            return True  # busy; look again


def reported(log, begun):
    """(the report `thrust run --json` ended with, or None; the end of what it said) from this byte of the log on."""
    with open(log, "rb") as file:
        file.seek(begun)
        lines = file.read().decode("utf-8", "replace").splitlines()
    for line in reversed(lines):
        if line.startswith("{"):
            with contextlib.suppress(ValueError):
                row = json.loads(line)
                if "runId" in row:
                    return row, line[:500]
    return None, "\n".join(lines[-5:])[-500:]


def rows(out, query, *values):
    """Read the wave's board database without changing it."""
    with contextlib.closing(sqlite3.connect(f"{(out / 'board.sqlite').as_uri()}?mode=ro", uri=True)) as db:
        return db.execute(query, values).fetchall()


def last_board(out):
    """(id, status) of the board that runs unattended here, or None. A deferred task's child board is not one."""
    found = rows(out, "SELECT b.id, b.status FROM boards b JOIN meta m ON m.key = 'run.unattended:' || b.id "
                      "ORDER BY b.created_at DESC, b.rowid DESC LIMIT 1")
    return found[0] if found else None


def merged(out):
    """How many changes have reached main so far."""
    return rows(out, "SELECT count(*) FROM merge_items WHERE state = 'landed'")[0][0]


def goals(out, board):
    """How many of the request's goals ended in each state."""
    return dict(rows(out, "SELECT status, count(*) FROM request_goals WHERE board_id = ? GROUP BY status", board))


def held(status):
    """Finished work that the board kept off main, with why: without it a run looks like it built nothing."""
    return {x["branch"]: x["reason"] for x in json.loads(status) if x["state"] == "held"}


def spent(out):
    """Dollars charged to the wave: a session's settled cost, else what it reserved."""
    ledger, rows = out / "spend" / "ledger.tsv", {}
    for line in ledger.read_text(encoding="utf-8").splitlines() if ledger.exists() else []:
        key, _, amount = line.split("\t")
        rows[key] = float(amount)
    return round(sum(rows.values()), 4)


def unsettled(out):
    """Sessions stopped before they reported a cost: `spent` misses theirs when there is no cap."""
    ledger = out / "spend" / "ledger.tsv"
    rows = [x.split("\t") for x in ledger.read_text(encoding="utf-8").splitlines()] if ledger.exists() else []
    return len({r[0] for r in rows} - {r[0] for r in rows if r[1] == "spent"})


def checkpoint(repo, started, minutes, pauses=()):
    """What main held after `minutes` of work, by git's record of when main moved.

    A commit's own time is no guide: work done on a side branch can reach main much later.
    """
    rows = [re.fullmatch(r"(\w+) .*@\{(\d+)\}", r).groups()
            for r in git(repo, "log", "-g", "--date=unix", "--format=%H %gd", "main").splitlines()]
    limit = float("inf") if minutes is None else moment(started, minutes, pauses)
    return next((sha for sha, at in rows if int(at) <= limit), rows[-1][0])


def quality(tree):
    """Facts about the Go code that need no opinion."""
    def ok(*command, cwd=tree):
        try:
            return subprocess.run(command, cwd=cwd, capture_output=True, text=True, timeout=600)
        except (OSError, subprocess.TimeoutExpired):
            return None

    files = [p for p in tree.rglob("*.go")]
    lines = {p: len(p.read_text(encoding="utf-8", errors="replace").splitlines()) for p in files}
    tests = sum(n for p, n in lines.items() if p.name.endswith("_test.go"))
    vet, own = ok("go", "vet", "./..."), ok("go", "test", "./...")
    # A Windows checkout may have CRLF line ends, which gofmt counts as unformatted.
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
        for i, p in enumerate(files):
            (Path(tmp) / f"{i}.go").write_bytes(p.read_bytes().replace(b"\r\n", b"\n"))
        fmt = ok("gofmt", "-l", ".", cwd=tmp)
    return {"code_lines": sum(lines.values()) - tests, "test_lines": tests, "files": len(files),
            "largest_file": max(lines.values(), default=0),
            "vet_clean": bool(vet) and vet.returncode == 0, "own_tests_pass": bool(own) and own.returncode == 0,
            "unformatted_files": len(fmt.stdout.split()) if fmt else None}


def grade_part(args, name, tree, alone, result):
    """Score one program from a copy of its folder alone, with its hidden suite."""
    if not tree.is_dir():
        return {"score": 0, "totals": None, "grader_error": None, "quality": None}
    # A tree may bring its own Dockerfile only when Tide checks its grader.
    shutil.copytree(tree, alone, ignore=shutil.ignore_patterns(".git", ".zbench-own-dockerfile"))
    own = project(args.tide, name).resolve() / "grade.py"
    if own.is_file():
        if not args.tests:
            raise ValueError(f"{name} needs --tests, the zip file its grade.py packed")
        tests = args.tests / f"{name}.zip" if args.tests.is_dir() else args.tests
        command = [sys.executable, "-X", "utf8", str(own), "grade", "--zip", str(tests.resolve())]
    else:
        command = ["node", str(Path(args.tide).resolve() / "tools" / "project-bench" / "grade.mjs"), "--project", name]
    result.unlink(missing_ok=True)
    subprocess.run([*command, "--tree", str(alone), "--out", str(result)], cwd=alone.parent,
                   stdout=subprocess.DEVNULL)
    graded = json.loads(result.read_text(encoding="utf-8"))
    return {"score": graded.get("score"), "totals": graded.get("totals"), "grader_error": graded.get("graderError"),
            "quality": quality(alone)}


def grade(args):
    """Score the build at one checkpoint with the hidden suite, plus the code facts and leaks."""
    out = args.out.resolve()
    name = json.loads((out / "wave.json").read_text(encoding="utf-8"))["project"]
    ran = json.loads((out / "run.json").read_text(encoding="utf-8"))
    sha = checkpoint(out / "repo", ran["started"], args.minutes, ran.get("pauses", ()))
    label = "final" if args.minutes is None else f"{args.minutes}min"
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
        tree = Path(tmp) / "tree"
        subprocess.run([*GIT, "clone", "-q", "--no-checkout", str(out / "repo"), str(tree)], check=True)
        git(tree, "checkout", "-q", "--detach", sha)
        names = parts(args.tide, name)
        if names:
            # Two at a time: some tests have time limits that a busy computer would break.
            with ThreadPoolExecutor(2) as pool:
                def start(kind, folder, name):
                    return pool.submit(grade_part, args, name, tree / folder, Path(tmp) / f"{kind}-{folder}",
                                       out / f"grade-{label}-{kind}-{folder}.json")

                new = {f: start("new", f, n) for f, (n, _) in names.items()}
                old = {f: start("kept", f, k) for f, (_, k) in names.items() if k}
            each = {f: job.result() for f, job in new.items()}
            kept = {f: job.result() for f, job in old.items()}
            errors = {f"{kind}-{f}": g["grader_error"] for kind, rows in (("new", each), ("kept", kept))
                      for f, g in rows.items() if g["grader_error"]}

            def mean(rows):
                return round(sum(g["score"] or 0 for g in rows.values()) / len(rows), 4) if rows else None

            graded = {"score": mean(each), "parts": each, "kept": mean(kept), "kept_parts": kept or None,
                      "graderError": errors or None}
            facts = None
        else:
            row = grade_part(args, name, tree, Path(tmp) / "alone", out / f"grade-{label}.json")
            graded, facts = {**row, "graderError": row["grader_error"]}, row["quality"]
    streams = [p.read_text(encoding="utf-8", errors="replace") for p in (out / "spend").glob("*.jsonl")]
    row = {"checkpoint": label, "commit": sha, "score": graded.get("score"), "totals": graded.get("totals"),
           "grader_error": graded.get("graderError"), "parts": graded.get("parts"), "quality": facts,
           "kept": graded.get("kept"), "kept_parts": graded.get("kept_parts"),
           "cost_usd": spent(out),
           "leaks": sorted({m for m in LEAKS for s in streams if m in s})}
    (out / f"result-{label}.json").write_text(json.dumps(row, indent=2), encoding="utf-8")
    print(json.dumps(row, indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    for name, act in (("setup", setup), ("run", run), ("grade", grade)):
        p = sub.add_parser(name)
        p.set_defaults(act=act)
        p.add_argument("--out", type=Path, required=True, help="this wave's folder, outside the repository")
        if name != "run":
            p.add_argument("--tide", type=Path, help="a Tide checkout, only read, for its projects")
        if name == "grade":
            p.add_argument("--tests", type=Path, help="the hidden tests of projects with their own grade.py: a zip, or a folder of <project>.zip")
        if name == "setup":
            p.add_argument("--project", default="ccompiler")
            p.add_argument("--start", type=Path, help="start from the code in this repository, not from nothing")
            p.add_argument("--commit", default="main", help="the commit of --start to take")
        if name == "grade":
            p.add_argument("--minutes", type=int, help="grade the build at this many minutes (default: the end)")
        if name == "run":
            p.add_argument("--arm", choices=("single", "board"), required=True)
            p.add_argument("--claude", type=Path, required=True, help="the native Claude Code program")
            p.add_argument("--thrust", type=Path, help="the thrust binary, for a board")
            p.add_argument("--cap", type=float, help="dollars for the whole wave (default: no cap)")
            p.add_argument("--session-cap", type=float, help="dollars for one session, with --cap")
            p.add_argument("--minutes", type=float, default=60, help="the longest the run may take")
            p.add_argument("--at-least", type=float, default=0,
                           help="minutes to go on for even when nothing more seems to be missing; the agents are not told")
            p.add_argument("--workers", default="unlimited",
                           help="the most workers a board may use: a number, or auto:N or unlimited to let free memory decide")
            p.add_argument("--reserve", default="1G", help="memory a board leaves free: only what prevents a crash")
            p.add_argument("--off", action="append", default=[], choices=SWITCHES,
                           help="run a board without this change, to measure it; repeatable")
            p.add_argument("--memory-from", type=Path, help="start from the memory per session this earlier wave measured")
            p.add_argument("--model", default="sonnet", help="the model of every session, on either arm; with routing, of those without a tier")
            p.add_argument("--resume", action="store_true",
                           help="go on with a run whose controller died, inside its first time limit; "
                                "its last session must have ended. A board goes on where it was")
            p.add_argument("--spend", action="store_true", help="start paid sessions")
    args = parser.parse_args()
    if args.command == "run" and args.arm == "board" and not args.thrust:
        parser.error("--arm board needs --thrust")
    args.act(args)


if __name__ == "__main__":
    sys.exit(main())
