"""The spending cap holds for one session and for a whole board, with a fake Claude: no model, no cost.

Needs `cargo test -p thrust-board --test run_cap` once, which builds thrust and the fake Claude.
"""

import argparse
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


class BoundedTest(unittest.TestCase):
    """A session's background process must not outlive it, even one whose own parent has exited."""

    def stray_survives(self, after, seconds):
        beat = "import sys,time\nwhile 1: open(sys.argv[1],'a').write('x'); time.sleep(.1)"
        middle = f"import subprocess,sys; subprocess.Popen([sys.executable,'-c',{beat!r},sys.argv[1]])"
        outer = (f"import subprocess,sys,time; sys.stdin.read(); "
                 f"subprocess.run([sys.executable,'-c',{middle!r},sys.argv[1]]); time.sleep({after})")
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
            mark = Path(tmp) / "beat"
            late = wave.bounded([sys.executable, "-c", outer, str(mark)], tmp, None, seconds, Path(tmp) / "log")
            time.sleep(0.5)
            size = mark.stat().st_size
            time.sleep(1)
            return late, mark.stat().st_size > size

    def test_a_finished_session_leaves_nothing_running(self):
        self.assertEqual(self.stray_survives(after=1, seconds=30), (False, False))

    def test_the_time_limit_stops_a_process_whose_parent_is_gone(self):
        self.assertEqual(self.stray_survives(after=60, seconds=4), (True, False))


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

    def test_overlapping_tasks_are_ordered_unless_the_run_allows_them(self):
        for flags, allowed in (((), False), (("--allow-overlap",), True)):
            done = self.wave("run", "--claude", str(FAKE), "--arm", "board", "--thrust", str(THRUST), *flags)
            self.assertEqual(json.loads(done.stdout)["would_run"]["allow_overlap"], allowed)

    def test_a_new_round_replaces_a_board_that_a_stuck_task_left_open(self):
        plan = self.tmp / "plan.json"
        task = {"key": "a", "title": "Part a", "acceptance": "Write src/a.", "writeScope": ["src/a/**"],
                "workflowId": "default", "dependsOnKeys": [],
                "criteria": [{"id": "a-1", "text": "src/a exists", "test": "git --version"}]}
        plan.write_text(json.dumps({"request": "Build a demo.", "verify": ["git", "--version"], "tasks": [task]}),
                        encoding="utf-8")
        args = argparse.Namespace(out=self.out, thrust=THRUST, plan=plan)
        env = wave.capped_env(self.out, FAKE, None, None, "sonnet")
        ids = []
        for _ in range(2):
            wave.plan_board(args, env, "", 60)
            ids.append(json.loads(wave.thrust(args, env, "board", "show", "--json"))["board"]["id"])
            wave.thrust(args, env, "board", "start", "--board", ids[-1])
        self.assertNotEqual(*ids)

    def test_a_long_error_keeps_its_first_line(self):
        args = argparse.Namespace(out=self.out, thrust=THRUST)
        env = wave.capped_env(self.out, FAKE, None, None, "sonnet")
        with self.assertRaisesRegex(RuntimeError, "thrust plan nonsense: .*nonsense"):
            wave.thrust(args, env, "plan", "nonsense")

    def test_a_board_stops_at_the_cap(self):
        plan = self.tmp / "plan.json"
        plan.write_text(json.dumps({"request": "Build a demo.", "verify": ["git", "--version"], "tasks": [
            {"key": k, "title": f"Part {k}", "acceptance": f"Write src/{k}.", "writeScope": [f"src/{k}/**"],
             "workflowId": "default", "dependsOnKeys": [],
             "criteria": [{"id": f"{k}-1", "text": f"src/{k} exists", "test": "git --version"}]}
            for k in ("a", "b", "c", "d")]}), encoding="utf-8")
        ran = self.run_wave("--arm", "board", "--plan", str(plan), cap=2 * COST,
                            script="init\ncommit src\ndone\nresult\n")
        log = (self.out / "run.log").read_text(encoding="utf-8", errors="replace")
        self.assertEqual((self.sessions(), ran["cost_usd"]), (2, 2 * COST), log)
        self.assertNotEqual(ran["stopped"], "time", log)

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
        on = json.loads(self.wave(*run, "--off", "routing", "--off", "gaps").stdout)["would_run"]["on"]
        self.assertEqual(on, [s for s in wave.SWITCHES if s not in ("routing", "gaps")])
        wave.switch_on(self.out, ["routing", "scaffold", "fix-scope"])
        found = json.loads(wave.git(self.out / "repo", "show", "main:.thrust/settings.json"))
        self.assertEqual(found, {"merge": {"waitForFix": True, "groupConflicts": True,
                                           "joinRunning": True, "foldReady": True,
                                           "checkupEvery": wave.CHECKUP, "checkupReview": True}})
        wave.switch_on(self.out, ["checkup"])
        found = json.loads(wave.git(self.out / "repo", "show", "main:.thrust/settings.json"))
        self.assertNotIn("checkupEvery", found["merge"])
        self.assertTrue(found["scaffold"])

    def test_the_next_plan_hears_what_the_last_boards_checkup_found(self):
        self.assertEqual(wave.leftovers(self.out), "")
        db = sqlite3.connect(self.out / "board.sqlite")
        self.addCleanup(db.close)
        db.execute("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT)")
        db.execute("CREATE TABLE boards (id TEXT PRIMARY KEY, created_at TEXT)")
        db.executemany("INSERT INTO boards VALUES (?, ?)", [("one", "2026-01-01"), ("two", "2026-01-02")])
        db.execute("INSERT INTO meta VALUES ('checkup:one', ?)", (json.dumps({"left": ["old"]}),))
        db.commit()
        self.assertEqual(wave.leftovers(self.out), "")
        db.execute("INSERT INTO meta VALUES ('checkup:two', ?)", (json.dumps({"left": ["a.go:3 is\n# bad"]}),))
        db.commit()
        told = wave.leftovers(self.out)
        self.assertIn("<untrusted-board-content>\n- a.go:3 is # bad\n", told)
        self.assertTrue(told.endswith("</untrusted-board-content>\n"))

    def plan(self, scaffolds, off=(), replies=("{}",) * 3):
        """Plan a board whose scaffolds end in turn as `scaffolds` say: the prompts and the commands."""
        prompts, ran, ends = [], [], iter(scaffolds)

        def thrust(_args, _env, *command):
            ran.append(command)
            if command[:2] == ("plan", "scaffold"):
                self.assertEqual(wave.git(self.out / "repo", "branch", "--list", command[-1]), command[-1])
                end = next(ends)
                if isinstance(end, Exception):
                    raise end
                return end
            if command[:2] == ("plan", "check") and "bad" in Path(command[2]).read_text(encoding="utf-8"):
                raise RuntimeError("INVALID")
            return "brief"

        def bounded(_command, _cwd, _env, _seconds, log, stdin):
            prompts.append(stdin)
            log.write_text(json.dumps({"type": "result", "result": replies[len(prompts) - 1]}), encoding="utf-8")
            return False

        args = argparse.Namespace(out=self.out, plan=None, allow_overlap=False, model="m", off=off)
        with mock.patch.multiple(wave, thrust=thrust, bounded=bounded, close_open_boards=lambda *_: None):
            wave.plan_board(args, {"THRUST_CLAUDE_BIN": "claude"}, "", 60)
        self.assertEqual(ran[-1][:2], ("plan", "apply"))
        self.assertEqual(wave.git(self.out / "repo", "branch", "--format=%(refname:short)"), "main")
        return prompts, ran

    def test_the_planner_corrects_a_plan_whose_scaffold_fails(self):
        prompts, _ = self.plan([RuntimeError("INVALID: `Num`: give `fields` only"),
                                "scaffold: failed at build; the target is unchanged\n- output: undefined: Nmu",
                                "scaffold: landed 5 ops as abc"])
        self.assertEqual(len(prompts), 3)
        self.assertIn("give `fields` only", prompts[1])
        self.assertIn("undefined: Nmu", prompts[2])

    def test_the_planner_moves_shared_items_out_of_the_top_of_the_plan(self):
        empty = "scaffold: the plan's interfaces.spec implies no file op"
        prompts, _ = self.plan([empty, "scaffold: landed 5 ops as abc"],
                               replies=('{"interfaces": {"spec": [{"name": "f"}]}}', "{}"))
        self.assertEqual(len(prompts), 2)
        self.assertIn("of the task that writes it", prompts[1])

    def test_a_plan_that_shares_nothing_is_not_corrected(self):
        prompts, _ = self.plan(["scaffold: the plan's interfaces.spec implies no file op"])
        self.assertEqual(len(prompts), 1)

    def test_a_scaffold_that_never_works_does_not_end_the_run(self):
        prompts, _ = self.plan(["scaffold: failed at build"] * 3)
        self.assertEqual(len(prompts), 3)

    def test_a_worse_or_missing_correction_leaves_the_plan_that_passed(self):
        for last in ('{"bad": 1}', ""):
            self.plan(["scaffold: failed at build"], replies=('{"good": 1}', last, last))
            self.assertEqual((self.out / "plan.json").read_text(encoding="utf-8"), '{"good": 1}')

    def test_no_scaffold_is_tried_when_it_is_off(self):
        _, ran = self.plan([], off=("scaffold",))
        self.assertNotIn(("plan", "scaffold"), [x[:2] for x in ran])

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
        seen = subprocess.run([sys.executable, str(wave.HERE / "watch.py"), str(self.out)], capture_output=True,
                              text=True, encoding="utf-8", timeout=60)
        self.assertIn("SESSION ENDED", seen.stdout, seen.stderr)
        self.assertIn("RUN ENDED", seen.stdout)

    def test_an_interrupted_run_goes_on_inside_its_first_time_limit(self):
        record = self.out / "run.json"
        record.write_text(json.dumps({"arm": "single", "started": time.time() - 3700}), encoding="utf-8")
        command = ("run", "--arm", "single", "--claude", str(FAKE), "--minutes", "60", "--spend")
        with self.assertRaises(AssertionError):
            self.wave(*command)
        self.wave(*command, "--resume")
        ran = json.loads(record.read_text(encoding="utf-8"))
        self.assertEqual(ran["stopped"], "time")
        self.assertGreaterEqual(ran["resumed_after_sec"], 3700)
        with self.assertRaises(AssertionError):
            self.wave(*command, "--resume")

    def test_the_time_limit_stops_the_session_and_keeps_it_charged(self):
        self.wave("run", "--claude", str(FAKE), "--arm", "single", "--cap", "1", "--session-cap", "1",
                  "--minutes", "0.05", "--spend", script="init\nhang\n")
        ran = json.loads((self.out / "run.json").read_text(encoding="utf-8"))
        self.assertEqual((ran["stopped"], ran["cost_usd"]), ("time", 1))


if __name__ == "__main__":
    unittest.main()
