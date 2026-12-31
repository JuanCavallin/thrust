"""The watch raises each alert once, on a board that thrust itself made: no model, no cost.

Needs `cargo build -p thrust-board` once.
"""

import json
import os
import shutil
import sqlite3
import subprocess
import tempfile
import time
import unittest
from datetime import datetime, timezone
from pathlib import Path

import watch
import wave

TARGET = Path(os.environ.get("CARGO_TARGET_DIR", wave.HERE.parents[1] / "target"))
THRUST = TARGET / "debug" / f"thrust{wave.EXE}"
NOW = time.time()


def ago(minutes):
    return datetime.fromtimestamp(NOW - minutes * 60, timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")


@unittest.skipUnless(THRUST.exists(), "build thrust first")
class WatchTest(unittest.TestCase):
    def setUp(self):
        self.out = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.out, ignore_errors=True)
        wave.git(self.out, "init", "-q")
        env = {k: v for k, v in os.environ.items() if not k.startswith("THRUST_")}
        subprocess.run([THRUST, "board", "list"], cwd=self.out, check=True, capture_output=True,
                       env={**env, "THRUST_BOARD_DB": str(self.out / "board.sqlite")})
        self.add("boards", id="b", repo_root="r", title="t", status="running", created_at=ago(200), updated_at=ago(200))
        # A board that has nothing wrong: two workers and a recent merge.
        self.add("runs", id="r", board_id="b", pid=1, started_at=ago(200), workers=2)
        self.session("s1", 100)
        self.session("s2", 100)
        self.task("done", "done")
        self.merge("done", "landed", ago(5))
        self.run = {"arm": "board", "started": NOW - 200 * 60, "pauses": [], "at_least": 480}

    def add(self, table, **row):
        with sqlite3.connect(self.out / "board.sqlite") as db:
            db.execute(f"INSERT INTO {table} ({', '.join(row)}) VALUES ({', '.join('?' * len(row))})", [*row.values()])
        db.close()

    def change(self, statement, *values):
        with sqlite3.connect(self.out / "board.sqlite") as db:
            db.execute(statement, values)
        db.close()

    def session(self, name, start, end=None):
        self.add("run_sessions", id=name, run_id="r", task_id="done", worktree="w", started_at=ago(start), ended_at=end and ago(end))

    def task(self, name, status):
        self.add("tasks", id=name, board_id="b", key=name, title=name, acceptance="", write_scope_json="[]",
                 depends_on_json="[]", status=status, created_at=ago(200), updated_at=ago(5))

    def merge(self, task, state, at, kind=None):
        self.add("merge_items", id=f"m-{task}", board_id="b", task_id=task, claim_token=1, branch=f"thrust/{task}",
                 head_sha="0", state=state, updated_at=at, hold_kind=kind)

    def once(self, *words, run=None):
        """Exactly one alert with these words, and none on the next look or after a restart."""
        run = run or self.run
        alerts = watch.Alerts(self.out)
        found = alerts.look(run, NOW)
        self.assertEqual(len(found), 1, found)
        for word in words:
            self.assertIn(word, found[0])
        self.assertEqual((alerts.look(run, NOW + 60), watch.Alerts(self.out).look(run, NOW + 60)), ([], []))
        kept = [json.loads(x)["text"] for x in (self.out / "alerts.jsonl").read_text(encoding="utf-8").splitlines()]
        self.assertEqual(kept, found)

    def test_a_board_that_goes_well_raises_nothing(self):
        self.assertEqual(watch.Alerts(self.out).look(self.run, NOW), [])

    def test_a_run_that_ends_early(self):
        self.once("60 minutes", "nothing more", run={**self.run, "wall_sec": 3600, "stopped": "nothing more could be done"})

    def test_a_run_that_ends_as_planned_raises_nothing(self):
        for stopped, minutes in (("time", 1440), ("every goal is met", 500)):
            run = {**self.run, "wall_sec": minutes * 60, "stopped": stopped}
            self.assertEqual(watch.Alerts(self.out).look(run, NOW), [])

    def test_a_crash_and_a_controller_that_is_gone(self):
        self.once("started again", "no space", run={**self.run, "crashes": ["no space"]})
        gone = subprocess.Popen(["git", "--version"], stdout=subprocess.DEVNULL)
        gone.wait()
        found = dict(watch.run_alerts({**self.run, "pid": gone.pid}, NOW))
        self.assertIn("--resume", found[f"gone:{gone.pid}"])
        self.assertEqual(dict(watch.run_alerts({**self.run, "pid": os.getpid()}, NOW)), {})

    def test_a_folder_clash(self):
        self.add("events", board_id="b", seq=900, at=ago(1), type="task.start_failed", data_json='{"error": "folder exists"}')
        self.once("could not be started", "folder exists")

    def test_a_failed_scaffold(self):
        self.add("events", board_id="b", seq=900, at=ago(1), type="scaffold.failed", data_json='{"stage": "build"}')
        self.once("scaffold failed", "build")

    def test_a_hold_without_a_reviewer(self):
        self.task("big", "review")
        self.merge("big", "held", ago(10), "size")
        self.assertEqual(watch.Alerts(self.out).look(self.run, NOW), [])
        self.change("UPDATE merge_items SET updated_at = ? WHERE id = 'm-big'", ago(20))
        self.once("thrust/big", "size", "nobody reviewed")

    def test_a_hold_that_was_reviewed_or_waits_for_main_raises_nothing(self):
        for name, kind in (("seen", "size"), ("waits", "base_red")):
            self.task(name, "review")
            self.merge(name, "held", ago(20), kind)
        self.add("hold_reviews", board_id="b", task_id="seen", kind="size", identity="x", verdict="fix", reason="r", at=ago(5))
        self.assertEqual(watch.Alerts(self.out).look(self.run, NOW), [])

    def test_a_proposal_nobody_decides(self):
        self.add("task_proposals", id="p", board_id="b", op="add", title="Split it", reason="r", proposed_by="w",
                 status="proposed", created_at=ago(16))
        self.once("undecided for 16", "Split it")

    def test_a_finding_nobody_decides(self):
        for state in ("planner", "taken", "leaf"):
            self.add("findings", board_id="b", problem=f"{state} bug", paths_json="[]", evidence="e", blocking=0,
                     reporters_json="[]", state=state, created_at=ago(30), updated_at=ago(30))
        self.once("planner bug")

    def test_no_merge_for_long(self):
        self.change("UPDATE merge_items SET updated_at = ?", ago(46))
        self.once("nothing was merged for 46")

    def test_too_few_workers_comes_again_only_after_it_cleared(self):
        self.change("UPDATE run_sessions SET ended_at = ?", ago(20))
        self.once("0.7 workers")
        alerts = watch.Alerts(self.out)
        self.session("s3", 60)
        self.assertEqual(alerts.look(self.run, NOW), [])
        self.change("DELETE FROM run_sessions WHERE id = 's3'")
        self.assertEqual(len(alerts.look(self.run, NOW)), 1)

    def test_time_a_usage_limit_allowed_no_work_is_not_counted(self):
        self.change("UPDATE merge_items SET updated_at = ?", ago(60))
        self.change("UPDATE run_sessions SET ended_at = ?", ago(40))
        run = {**self.run, "pauses": [[NOW - 40 * 60, NOW - 10 * 60]]}
        self.assertEqual(watch.Alerts(self.out).look(run, NOW), [])


if __name__ == "__main__":
    unittest.main()
