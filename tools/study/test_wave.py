"""The spending cap holds for one session and for a whole board, with a fake Claude: no model, no cost.

Needs `cargo test -p thrust-board --test run_cap` once, which builds thrust and the fake Claude.
"""

import argparse
import contextlib
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

import wave

TARGET = Path(os.environ.get("CARGO_TARGET_DIR", wave.HERE.parents[1] / "target"))
THRUST = TARGET / "debug" / f"thrust{wave.EXE}"
FAKE = TARGET / "fake-claude" / "debug" / f"fake-claude{wave.EXE}"
COST = 0.0125  # what every fake session reports


class CheckpointTest(unittest.TestCase):
    def test_takes_the_last_commit_inside_the_time(self):
        with tempfile.TemporaryDirectory() as tmp:
            wave.git(tmp, "init", "-q", "-b", "main")
            for name, at in (("empty", 900), ("early", 1000 + 59 * 60), ("late", 1000 + 61 * 60)):
                os.environ["GIT_COMMITTER_DATE"] = f"@{at} +0000"
                try:
                    wave.git(tmp, "commit", "-q", "--allow-empty", "-m", name)
                finally:
                    del os.environ["GIT_COMMITTER_DATE"]
            names = [wave.git(tmp, "log", "-1", "--format=%s", wave.checkpoint(tmp, 1000, m)) for m in (1, 60, None)]
        self.assertEqual(names, ["empty", "early", "late"])

    def test_work_merged_after_the_time_does_not_count(self):
        def at(minute, *command):
            os.environ["GIT_COMMITTER_DATE"] = f"@{1000 + minute * 60} +0000"
            try:
                wave.git(tmp, *command)
            finally:
                del os.environ["GIT_COMMITTER_DATE"]

        with tempfile.TemporaryDirectory() as tmp:
            wave.git(tmp, "init", "-q", "-b", "main")
            at(0, "commit", "-q", "--allow-empty", "-m", "request")
            wave.git(tmp, "switch", "-q", "-c", "side")
            at(20, "commit", "-q", "--allow-empty", "-m", "work")
            wave.git(tmp, "switch", "-q", "main")
            at(40, "merge", "-q", "--ff-only", "side")
            names = [wave.git(tmp, "log", "-1", "--format=%s", wave.checkpoint(tmp, 1000, m)) for m in (30, 60)]
        self.assertEqual(names, ["request", "work"])

    def test_minutes_spent_waiting_for_a_limit_are_not_counted(self):
        pauses = [[1000 + 600, 1000 + 1200], [1000 + 7200, 1000 + 9000]]
        self.assertEqual([wave.moment(1000, m, pauses) - 1000 for m in (5, 30, 200)], [300, 2400, 14400])


class ClockTest(unittest.TestCase):
    """Time in which a usage limit allows no work is added to the run."""

    def setUp(self):
        self.out = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.out, ignore_errors=True)
        (self.out / "spend").mkdir()
        self.now, self.saves = 1000, []
        patch = mock.patch.object(wave.time, "time", lambda: self.now)
        patch.start()
        self.addCleanup(patch.stop)

    def clock(self, **more):
        return wave.Clock(self.out, 1000, 10, save=lambda: self.saves.append(self.now), **more)

    def says(self, at, text, end="\n"):
        self.now = at
        with open(self.out / "spend" / "1.jsonl", "a", encoding="utf-8", newline="") as file:
            file.write((text if isinstance(text, str) else json.dumps(text)) + end)

    @staticmethod
    def event(status, **info):
        return {"type": "rate_limit_event", "rate_limit_info": {"status": status, **info}}

    def test_a_refusal_stops_the_time_until_the_reset(self):
        clock = self.clock()
        self.says(1100, self.event("rejected", resetsAt=5000))
        self.assertEqual((clock.left(), clock.pauses, self.saves), (4400, [[1100, 5000]], [1100]))
        self.now = 5000
        self.assertEqual((clock.left(), clock.rest()), (500, False))

    def test_work_that_goes_on_under_a_limit_is_counted(self):
        clock = self.clock()
        self.says(1100, self.event("rejected", resetsAt=5000))
        clock.look()
        self.says(1300, "{}")
        clock.look()
        self.now = 1400
        clock.look()
        self.assertEqual(clock.pauses, [[1300, 5000]])

    def test_an_allowed_or_quoted_event_is_no_limit(self):
        clock = self.clock(is_board=True)
        self.says(1100, self.event("allowed", resetsAt=5000, overageStatus="rejected", utilization=57))
        self.says(1100, {"type": "user", "message": json.dumps(self.event("rejected", resetsAt=5000))})
        clock.look()
        self.assertEqual(clock.pauses, [])

    def test_a_board_also_waits_when_its_window_is_nearly_full(self):
        for is_board, pauses in ((True, [[1100, 6000]]), (False, [])):
            shutil.rmtree(self.out / "spend")
            (self.out / "spend").mkdir()
            self.now = 1000
            clock = self.clock(is_board=is_board)
            self.says(1100, self.event("allowed_warning", unifiedWindows={
                "five_hour": {"utilization": 0.96, "resetsAt": 6000}, "seven_day": {"utilization": 0.5, "resetsAt": 9000}}))
            clock.look()
            self.assertEqual((clock.pauses, clock.refused_until), (pauses, 0))

    def test_a_board_also_waits_for_a_limit_that_only_its_planner_met(self):
        with contextlib.closing(sqlite3.connect(self.out / "board.sqlite")) as db, db:
            db.execute("CREATE TABLE usage_pauses (provider TEXT, until_at TEXT, reason TEXT)")
            db.executemany("INSERT INTO usage_pauses VALUES (?, ?, ?)", [
                ("claude", "1970-01-01T01:23:20.000Z", "usage_limit"),
                ("claude", "1970-01-01T02:00:00.000Z", "auth"), ("codex", "1970-01-01T02:00:00.000Z", "usage_limit")])
        for is_board, pauses in ((True, [[1100, 5000]]), (False, [])):
            clock, self.now = self.clock(is_board=is_board), 1100
            clock.look()
            clock.look()
            self.assertEqual(clock.pauses, pauses)

    def test_a_line_written_in_two_parts_is_read_once_whole(self):
        clock, line = self.clock(), json.dumps(self.event("rejected", resetsAt=5000))
        self.says(1100, line[:40], end="")
        clock.look()
        self.assertEqual(clock.pauses, [])
        self.says(1101, line[40:])
        clock.look()
        self.assertEqual(clock.pauses, [[1101, 5000]])


class BoundedTest(unittest.TestCase):
    """A session's background process must not outlive it, even one whose own parent has exited."""

    def stray_survives(self, after, seconds):
        beat = "import sys,time\nwhile 1: open(sys.argv[1],'a').write('x'); time.sleep(.1)"
        middle = f"import subprocess,sys; subprocess.Popen([sys.executable,'-c',{beat!r},sys.argv[1]])"
        outer = (f"import subprocess,sys,time; sys.stdin.read(); "
                 f"subprocess.run([sys.executable,'-c',{middle!r},sys.argv[1]]); time.sleep({after})")
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
            mark = Path(tmp) / "beat"
            end = time.time() + seconds
            late = wave.bounded([sys.executable, "-c", outer, str(mark)], tmp, None, lambda: end - time.time(),
                                Path(tmp) / "log")
            time.sleep(0.5)
            size = mark.stat().st_size
            time.sleep(1)
            return late, mark.stat().st_size > size

    def test_a_finished_session_leaves_nothing_running(self):
        self.assertEqual(self.stray_survives(after=1, seconds=30), (False, False))

    def test_the_time_limit_stops_a_process_whose_parent_is_gone(self):
        self.assertEqual(self.stray_survives(after=60, seconds=4), (True, False))

    def test_time_added_while_a_session_runs_lets_it_finish(self):
        left = iter([1, 30, 30])
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
            code = "import sys,time; print(len(sys.stdin.read()), flush=True); time.sleep(3)"
            late = wave.bounded([sys.executable, "-c", code], tmp, None, lambda: next(left), Path(tmp) / "log", "x" * 200000)
            self.assertEqual((late, (Path(tmp) / "log").read_text().strip()), (False, "200000"))


class HeldTest(unittest.TestCase):
    def test_only_work_kept_off_main_is_named(self):
        items = [{"branch": "thrust/1/a", "state": "held", "reason": "merge failed: git"},
                 {"branch": "thrust/1/b", "state": "landed", "reason": None}]
        self.assertEqual(wave.held(json.dumps(items)), {"thrust/1/a": "merge failed: git"})


class PartsTest(unittest.TestCase):
    def setUp(self):
        self.tide = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tide, ignore_errors=True)
        projects = self.tide / "tools" / "project-bench" / "projects"
        for name in ("both", "one", "two"):
            (projects / name).mkdir(parents=True)
            (projects / name / "statement.md").write_text(f"Build {name}.", encoding="utf-8")
        (projects / "both" / "parts.json").write_text('["one", "two"]', encoding="utf-8")
        for name in ("one", "two"):
            (projects / name / "grade.py").write_text(
                "import json, os, sys\nfrom pathlib import Path\n"
                "tree, out = (Path(sys.argv[sys.argv.index(x) + 1]) for x in ('--tree', '--out'))\n"
                "alone = sorted(os.listdir(tree)) == ['go.mod'] and not (tree.parent / 'two').exists()\n"
                "out.write_text(json.dumps({'score': 1.0 if alone else 0.5}))\n", encoding="utf-8")

    def test_the_request_holds_every_part(self):
        self.assertEqual(wave.statement(self.tide, "both"),
                         "Build both.\n\n# Part `one/`\n\nBuild one.\n\n# Part `two/`\n\nBuild two.")

    def test_each_part_is_graded_alone_and_a_missing_one_scores_zero(self):
        out = self.tide / "wave"
        (out / "repo" / "one").mkdir(parents=True)
        (out / "spend").mkdir()
        (out / "repo" / "one" / "go.mod").write_text("module one\n", encoding="utf-8")
        (out / "repo" / "one" / ".zbench-own-dockerfile").write_text("", encoding="utf-8")
        wave.git(out / "repo", "init", "-q", "-b", "main")
        wave.git(out / "repo", "add", ".")
        wave.git(out / "repo", "commit", "-q", "-m", "one")
        (out / "wave.json").write_text('{"project": "both"}', encoding="utf-8")
        (out / "run.json").write_text('{"started": 0}', encoding="utf-8")
        subprocess.run([sys.executable, str(wave.HERE / "wave.py"), "grade", "--out", str(out), "--tide",
                        str(self.tide), "--tests", str(out / "wave.json")], check=True, capture_output=True)
        row = json.loads((out / "result-final.json").read_text(encoding="utf-8"))
        self.assertEqual((row["score"], row["parts"]["one"]["score"], row["parts"]["two"]["score"]), (0.5, 1.0, 0))

    def test_an_addition_starts_from_given_code_and_is_graded_on_new_and_old_tests(self):
        projects = self.tide / "tools" / "project-bench" / "projects"
        (projects / "both" / "parts.json").write_text('{"app": {"new": "two", "keep": "one"}}', encoding="utf-8")
        self.assertEqual(wave.statement(self.tide, "both"), "Build both.\n\n# Part `app/`\n\nBuild two.")
        (projects / "two" / "grade.py").write_text(
            "import json, sys\nfrom pathlib import Path\n"
            "tests, out = (Path(sys.argv[sys.argv.index(x) + 1]) for x in ('--zip', '--out'))\n"
            "out.write_text(json.dumps({'score': float(tests.read_text())}))\n", encoding="utf-8")
        code, tests, out = self.tide / "code", self.tide / "tests", self.tide / "wave"
        (code / "app").mkdir(parents=True)
        (code / "app" / "go.mod").write_text("module app\n", encoding="utf-8")
        wave.git(code, "init", "-q", "-b", "main")
        wave.git(code, "add", ".")
        wave.git(code, "commit", "-q", "-m", "old work")
        tests.mkdir()
        (tests / "two.zip").write_text("0.25", encoding="utf-8")
        tool = [sys.executable, str(wave.HERE / "wave.py")]
        where = ["--out", str(out), "--tide", str(self.tide)]
        subprocess.run([*tool, "setup", *where, "--project", "both", "--start", str(code)], check=True, capture_output=True)
        self.assertEqual(wave.git(out / "repo", "ls-files").split(), ["REQUEST.md", "app/go.mod"])
        self.assertEqual(wave.git(out / "repo", "log", "--format=%s"), "the starting code and the request")
        (out / "run.json").write_text('{"started": 0}', encoding="utf-8")
        subprocess.run([*tool, "grade", *where, "--tests", str(tests)], check=True, capture_output=True)
        row = json.loads((out / "result-final.json").read_text(encoding="utf-8"))
        self.assertEqual((row["score"], row["kept"], row["grader_error"]), (0.25, 1.0, None))


@unittest.skipUnless(THRUST.exists() and FAKE.exists() and shutil.which("rustc"), "build thrust and the fake first")
class CapTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        statement = self.tmp / "tide" / "tools" / "project-bench" / "projects" / "demo"
        statement.mkdir(parents=True)
        (statement / "statement.md").write_text("Build a demo.", encoding="utf-8")
        self.out = self.tmp / "wave"
        self.wave("setup", "--tide", str(self.tmp / "tide"), "--project", "demo")

    def wave(self, command, *args, script="init\nresult\n"):
        path = self.tmp / "script.txt"
        path.write_text(script, encoding="utf-8")
        done = subprocess.run([sys.executable, str(wave.HERE / "wave.py"), command, "--out", str(self.out), *args],
                              env={**os.environ, "FAKE_CLAUDE_SCRIPT": str(path), "PYTHONDONTWRITEBYTECODE": "1",
                                   "FAKE_CLAUDE_ARGV_LOG": str(self.tmp / "argv.log")},
                              capture_output=True, text=True, encoding="utf-8", timeout=300)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done

    def session(self, cap, *argv, script="init\nresult\n", session_cap=COST):
        path = self.tmp / "script.txt"
        path.write_text(script, encoding="utf-8")
        env = {**wave.capped_env(self.out, FAKE, cap, session_cap, "sonnet"), "FAKE_CLAUDE_SCRIPT": str(path),
               "FAKE_CLAUDE_ARGV_LOG": str(self.tmp / "argv.log")}
        return subprocess.run([env["THRUST_CLAUDE_BIN"], *(argv or ("-p",))], env=env, input="hi",
                              capture_output=True, text=True, timeout=60)

    def run_wave(self, *args, cap, script="init\nresult\n"):
        caps = () if cap is None else ("--cap", str(cap), "--session-cap", str(COST))
        self.wave("run", "--claude", str(FAKE), "--thrust", str(THRUST), *caps,
                  "--minutes", "2", "--spend", *args, script=script)
        return json.loads((self.out / "run.json").read_text(encoding="utf-8"))

    def sessions(self):
        return len(list((self.out / "spend").glob("*.jsonl")))

    def test_sessions_stop_at_the_cap(self):
        self.assertEqual([self.session(2 * COST).returncode for _ in range(3)], [0, 0, 75])
        self.assertEqual((self.sessions(), wave.spent(self.out)), (2, 2 * COST))

    def test_a_session_without_a_result_stays_charged_in_full(self):
        self.session(1, script="init\n", session_cap=0.5)
        self.assertEqual(wave.spent(self.out), 0.5)

    def test_a_result_quoted_inside_a_message_is_not_a_cost(self):
        self.session(1, script='init\ntool Bash {"type":"result","total_cost_usd":0}\n', session_cap=0.5)
        self.assertEqual(wave.spent(self.out), 0.5)

    def test_an_unreadable_ledger_starts_nothing(self):
        (self.out / "spend" / "ledger.tsv").write_text("garbage\n", encoding="utf-8")
        self.assertEqual((self.session(1).returncode, self.sessions()), (75, 0))

    def test_without_spend_nothing_starts(self):
        self.wave("run", "--claude", str(FAKE), "--arm", "single", "--cap", "1", "--session-cap", "1")
        self.assertEqual((self.sessions(), (self.out / "run.json").exists()), (0, False))

    def test_a_board_uses_as_many_workers_as_memory_allows(self):
        done = self.wave("run", "--claude", str(FAKE), "--arm", "board", "--thrust", str(THRUST))
        self.assertEqual(json.loads(done.stdout)["would_run"]["workers"], "unlimited")
        self.assertEqual(json.loads(done.stdout)["would_run"]["reserve"], "1G")

    def test_a_long_error_keeps_its_first_line(self):
        args = argparse.Namespace(out=self.out, thrust=THRUST)
        env = wave.capped_env(self.out, FAKE, None, None, "sonnet")
        with self.assertRaisesRegex(RuntimeError, "thrust plan nonsense: .*nonsense"):
            wave.thrust(args, env, "plan", "nonsense")

    def scripted(self, planner, reviewer, workers=""):
        """A script that answers the planner and the reviewer in turn, and does `workers` in every other session."""
        said = {"planner": planner, "reviewer": reviewer}
        for who, replies in said.items():
            (self.tmp / who).mkdir()
            for i, reply in enumerate(replies):
                row = {"type": "result", "is_error": False, "total_cost_usd": COST, "structured_output": reply}
                (self.tmp / who / f"{i:03}.txt").write_text(f"raw {json.dumps(row)}\n", encoding="utf-8")
        (self.tmp / "prompts").mkdir()
        at = {name: (self.tmp / name).as_posix() for name in ("prompts", "planner", "reviewer")}
        return "init\n" + "".join(
            f"has {word} prompts {at['prompts']}\nhas {word} next {at[who]}\n"
            for word, who in (("room_for_new_tasks", "planner"), ("hard-coded", "reviewer"))) + workers + "result\n"

    def plan(self):
        """The planner's first answer for a request that asks for one file."""
        check = ["git", "ls-files", "--error-unmatch", "one.txt"]
        task = {"key": "one", "title": "Write one.txt", "acceptance": "WHEN the task is done THE SYSTEM SHALL contain one.txt",
                "criteria": [{"id": "C1", "text": "one.txt is there", "test": " ".join(check)}],
                "writeScope": ["./one.txt"], "dependsOnKeys": []}
        return {"goals": [{"quote": "Build a demo.", "title": "one.txt exists", "check": check}],
                "plan": {"verify": ["git", "--version"], "tasks": [task]}}

    MET = {"goals": [{"id": "g1", "verdict": "met"}]}
    ONE = "when one edit one.txt 1\nwhen one done\n"

    def boards(self):
        return [r[0] for r in wave.rows(self.out, "SELECT id FROM boards")]

    def test_one_board_goes_from_the_request_to_its_last_goal(self):
        ran = self.run_wave("--arm", "board", "--off", "routing", "--off", "scaffold", "--minutes", "5", cap=None,
                            script=self.scripted([self.plan()], [self.MET, self.MET], self.ONE))
        log = (self.out / "run.log").read_text(encoding="utf-8", errors="replace")
        self.assertEqual((ran["stopped"], ran["rounds"], ran["goals"], ran["held"], ran["unmerged"]),
                         ("every goal is met", 1, {"met": 1}, {}, []), log)
        self.assertEqual(self.boards(), [ran["board"]])
        self.assertIn("one.txt", wave.git(self.out / "repo", "ls-tree", "--name-only", "main"))
        # Planner, worker and both reviews are in the ledger.
        self.assertEqual((self.sessions(), ran["sessions_without_a_cost"]), (4, 0), log)
        first = min((self.tmp / "prompts").iterdir(), key=lambda p: p.stat().st_mtime_ns).read_text(encoding="utf-8")
        self.assertIn("Build a demo.", first)
        self.assertIn(wave.RULE.strip()[:60], first)
        for hint in ("End each part of the plan", "`cargo add`", "go vet", "already holds part of this", "`interfaces.spec` of the task"):
            self.assertNotIn(hint, first)

    def test_a_crashed_run_goes_on_with_the_same_board(self):
        real, calls = wave.bounded, []

        def dies(command, cwd, env, left, log, stdin=""):
            """The first run of thrust is stopped as soon as it has made its board, like a crash."""
            calls.append(command)
            end = left if len(calls) > 1 else lambda: 0 if (self.out / "board.sqlite").exists() and self.boards() else 60
            late = real(command, cwd, env, end, log, stdin)
            return late and len(calls) > 1

        script = self.tmp / "script.txt"
        script.write_text(self.scripted([self.plan()] * 2, [self.MET, self.MET], self.ONE), encoding="utf-8")
        args = argparse.Namespace(out=self.out, claude=FAKE, thrust=THRUST, cap=None, session_cap=None, minutes=5,
                                  at_least=0, arm="board", workers="1", reserve="1G", off=["routing", "scaffold"],
                                  memory_from=None, model="sonnet", resume=False, spend=True)
        with mock.patch.multiple(wave, bounded=dies, LOOK=1), mock.patch.dict(os.environ, FAKE_CLAUDE_SCRIPT=str(script)):
            wave.run(args)
        ran = json.loads((self.out / "run.json").read_text(encoding="utf-8"))
        self.assertEqual((ran["stopped"], ran["rounds"], len(ran["crashes"])), ("every goal is met", 2, 1),
                         (self.out / "run.log").read_text(encoding="utf-8", errors="replace"))
        self.assertEqual(self.boards(), [ran["board"]])
        self.assertEqual(calls[0][:5], calls[1][:5])

    def test_only_crashes_in_a_row_without_a_merge_end_a_run(self):
        """`landed` is how many changes main holds when each start of thrust fails."""
        for landed, starts in (([0] * 9, 4), ([1, 1, 2, 2, 2, 2, 2], 6)):
            shutil.rmtree(self.out / "spend", ignore_errors=True)
            args = argparse.Namespace(out=self.out, thrust=THRUST, off=[], memory_from=None, cap=None, session_cap=None,
                                      workers="1", reserve="1G")
            counts, what, notes = iter([0, *landed]), {}, []
            clock = mock.Mock(left=lambda: 600, least_left=lambda: 0)
            with mock.patch.multiple(wave, thrust=mock.Mock(return_value="[]"), bounded=lambda *a: False, LOOK=0,
                                     last_board=lambda out: None, merged=lambda out: next(counts),
                                     reported=lambda log, begun: (None, "it broke"), switch_on=mock.Mock()):
                wave.one_board(args, {}, "ask", clock, what, lambda *row: notes.append(row), None)
            self.assertEqual((len(what["crashes"]), notes[-1]), (starts, (starts, "thrust failed 4 times: it broke")))

    def test_a_board_that_was_done_before_the_crash_is_not_followed_by_another(self):
        args = ("--arm", "board", "--off", "routing", "--off", "scaffold", "--minutes", "5")
        ran = self.run_wave(*args, cap=None, script=self.scripted([self.plan()], [self.MET, self.MET], self.ONE))
        (self.out / "run.json").write_text(json.dumps({**ran, "stopped": None}), encoding="utf-8")
        again = self.run_wave(*args, "--resume", cap=None)
        self.assertEqual((again["stopped"], again["board"], self.sessions()), ("every goal is met", ran["board"], 4))

    def test_a_killed_session_does_not_keep_a_full_run_open(self):
        (self.out / "spend").mkdir(exist_ok=True)
        (self.out / "spend" / "ledger.tsv").write_text("a\treserve\t1\n", encoding="utf-8")
        for working, looks in ((True, [False] * 4), (False, [False, False, True, True])):
            full = wave.Full(self.out, 1, 0.5)
            with mock.patch.multiple(full, working=lambda w=working: w, merging=lambda: False):
                self.assertEqual([full.now() for _ in looks], looks)

    def test_a_board_stops_at_the_cap(self):
        ran = self.run_wave("--arm", "board", "--off", "routing", "--off", "scaffold", cap=2 * COST,
                            script=self.scripted([self.plan()], [self.MET, self.MET], self.ONE))
        log = (self.out / "run.log").read_text(encoding="utf-8", errors="replace")
        self.assertEqual((self.sessions(), ran["cost_usd"]), (2, 2 * COST), log)
        self.assertEqual(ran["stopped"], "the cap", log)
        self.assertIn("one.txt", wave.git(self.out / "repo", "ls-tree", "--name-only", "main"))

    def test_every_session_uses_the_run_model_and_its_own_arguments_once(self):
        self.session(1, "-p", "--model", "opus", "--tools", "Bash")
        asked = json.loads((self.tmp / "argv.log").read_text(encoding="utf-8").splitlines()[-1])
        self.assertEqual(asked, ["--model", "sonnet", "-p", "--tools", "Bash", "--max-budget-usd", f"{COST:.6f}"])

    def test_with_routing_a_session_keeps_the_model_its_task_asked_for(self):
        env = wave.capped_env(self.out, FAKE, None, None, "sonnet", route=True)
        env["FAKE_CLAUDE_ARGV_LOG"] = str(self.tmp / "argv.log")
        for argv in (("-p", "--model", "opus"), ("-p",)):
            subprocess.run([env["THRUST_CLAUDE_BIN"], *argv], env=env, input=b"hi", capture_output=True, timeout=60)
        asked = [json.loads(x) for x in (self.tmp / "argv.log").read_text(encoding="utf-8").splitlines()]
        self.assertEqual(asked, [["--model", "opus", "-p"], ["--model", "sonnet", "-p"]])

    def test_a_switch_that_is_off_is_left_out_and_recorded(self):
        run = ("run", "--claude", str(FAKE), "--arm", "board", "--thrust", str(THRUST))
        on = json.loads(self.wave(*run, "--off", "routing", "--off", "checkup").stdout)["would_run"]["on"]
        self.assertEqual(on, [s for s in wave.SWITCHES if s not in ("routing", "checkup")])
        wave.switch_on(self.out, ["routing", "scaffold", "fix-scope"])
        found = json.loads(wave.git(self.out / "repo", "show", "main:.thrust/settings.json"))
        self.assertEqual(found, {"merge": {"waitForFix": True, "groupConflicts": True,
                                           "joinRunning": True, "foldReady": True,
                                           "checkupEvery": wave.CHECKUP, "checkupReview": True}})
        wave.switch_on(self.out, ["checkup"])
        found = json.loads(wave.git(self.out / "repo", "show", "main:.thrust/settings.json"))
        self.assertNotIn("checkupEvery", found["merge"])
        self.assertTrue(found["scaffold"])

    def test_the_memory_an_earlier_wave_measured_is_the_first_estimate(self):
        last = self.tmp / "last"
        last.mkdir()
        for folder, rows in ((last, [("runner.sessionMem", "645177987")]), (self.out, [])):
            db = sqlite3.connect(folder / "board.sqlite")
            db.execute("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT)")
            db.executemany("INSERT INTO meta VALUES (?, ?)", rows)
            db.commit()
            db.close()
        self.assertEqual(wave.carry_memory(self.out, last), 645177987)
        db = sqlite3.connect(self.out / "board.sqlite")
        self.addCleanup(db.close)
        self.assertEqual(db.execute("SELECT value FROM meta").fetchall(), [("645177987",)])

    def test_a_single_agent_goes_on_until_the_money_is_spent(self):
        ran = self.run_wave("--arm", "single", cap=3 * COST, script="init\ncommit src\nresult\n")
        self.assertEqual((ran["rounds"], ran["cost_usd"], ran["stopped"]), (4, 0.0375, "no new commit"))

    def test_without_a_cap_the_cost_is_still_recorded_and_the_run_can_be_watched(self):
        ran = self.run_wave("--arm", "single", cap=None)
        self.assertEqual((ran["cap_usd"], ran["sessions_without_a_cost"]), (None, 0))
        self.assertGreater(ran["cost_usd"], 0)
        self.assertNotIn("--max-budget-usd", (self.tmp / "argv.log").read_text(encoding="utf-8"))
        seen = subprocess.run([sys.executable, str(wave.HERE / "watch.py"), "--out", str(self.out)], capture_output=True,
                              text=True, encoding="utf-8", timeout=60)
        self.assertIn("SESSION ENDED", seen.stdout, seen.stderr)
        self.assertIn("RUN ENDED", seen.stdout)

    def test_an_interrupted_run_goes_on_inside_its_first_time_limit(self):
        record = self.out / "run.json"
        record.write_text(json.dumps({"arm": "single", "started": time.time() - 3700, "stopped": None}), encoding="utf-8")
        command = ("run", "--arm", "single", "--claude", str(FAKE), "--minutes", "60", "--spend")
        with self.assertRaises(AssertionError):
            self.wave(*command)
        self.wave(*command, "--resume")
        ran = json.loads(record.read_text(encoding="utf-8"))
        self.assertEqual(ran["stopped"], "time")
        self.assertGreaterEqual(ran["resumed_after_sec"], 3700)
        with self.assertRaises(AssertionError):
            self.wave(*command, "--resume")

    def test_an_interrupted_run_keeps_the_time_it_waited_for_a_limit(self):
        record, start = self.out / "run.json", time.time() - 3700
        record.write_text(json.dumps({"arm": "single", "started": start, "stopped": None,
                                      "pauses": [[start + 60, start + 660]]}), encoding="utf-8")
        self.wave("run", "--arm", "single", "--claude", str(FAKE), "--minutes", "60", "--spend", "--resume")
        ran = json.loads(record.read_text(encoding="utf-8"))
        self.assertEqual((ran["stopped"], len(ran["pauses"])), ("no new commit", 1))

    def test_a_refused_session_is_followed_by_another_after_the_reset(self):
        reset = int(time.time()) + 15
        ran = self.run_wave("--arm", "single", "--minutes", "0.2", cap=None, script=f"init\nratelimit {reset}\nresult\n")
        self.assertEqual((ran["rounds"], ran["stopped"]), (2, "no new commit"))
        self.assertEqual([p[1] for p in ran["pauses"]], [reset])
        self.assertGreater(ran["wall_sec"], 12)

    def test_the_time_limit_stops_the_session_and_keeps_it_charged(self):
        self.wave("run", "--claude", str(FAKE), "--arm", "single", "--cap", "1", "--session-cap", "1",
                  "--minutes", "0.05", "--spend", script="init\nhang\n")
        ran = json.loads((self.out / "run.json").read_text(encoding="utf-8"))
        self.assertEqual((ran["stopped"], ran["cost_usd"]), ("time", 1))

    def test_a_run_with_a_least_time_goes_on_after_rounds_without_a_commit(self):
        ran = self.run_wave("--arm", "single", "--at-least", "0.2", "--minutes", "5", cap=None)
        self.assertGreaterEqual(ran["wall_sec"], 11)
        self.assertEqual((ran["at_least"], ran["stopped"]), (0.2, "no new commit"))
        self.assertGreater(ran["rounds"], 1)
        self.assertLess(ran["rounds"], 8)

    def test_a_least_time_needs_a_longer_limit_and_no_cap(self):
        run = ("run", "--claude", str(FAKE), "--arm", "single", "--at-least", "10")
        for more in (("--minutes", "5"), ("--minutes", "20", "--cap", "1", "--session-cap", "1")):
            with self.assertRaisesRegex(AssertionError, "--at-least needs"):
                self.wave(*run, *more)


if __name__ == "__main__":
    unittest.main()
