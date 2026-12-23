import argparse
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import eval as evaluate
import study


def ran(code=0, out="", err=""):
    return mock.patch.object(
        subprocess, "run", return_value=subprocess.CompletedProcess([], code, out.encode(), err.encode())
    )


class StudyTest(unittest.TestCase):
    def setUp(self):
        env = mock.patch.dict(os.environ, {"THRUST_SSH_HOST": "hpg", "THRUST_RUN_KEY": "ab12"})
        env.start()
        self.addCleanup(env.stop)

    def pairs(self, rows):
        path = Path(tempfile.mkdtemp()) / "pairs.jsonl"
        path.write_text("\n".join(json.dumps(r) for r in rows), encoding="utf-8")
        return path

    def row(self, i, reward="v1", delta=None, speed=None):
        return {"id": f"t{i}", "reward": reward, "tier2_delta": i if delta is None else delta,
                "baseline": {"wall_sec": 100, "landed": True},
                "candidate": {"wall_sec": 100 / (1 + (i if speed is None else speed)), "landed": True}}

    def test_evidence_counts_one_reward_version_only(self):
        path = self.pairs([self.row(i) for i in range(6)] + [self.row(9, reward="old")])
        got = study.live_evidence(path, "v1")
        self.assertEqual((got["live_pairs"], got["live_landed_delta"]), (6, 0))
        self.assertAlmostEqual(got["live_spearman"], 1.0)
        self.assertEqual(study.live_evidence(path, "v2")["live_pairs"], 0)

    def live_run(self, version=None, status="landed"):
        root = Path(tempfile.mkdtemp())
        cells = [
            {"task": "t1", "run": 1, "arm": arm, "final": True, "status": status if arm == "candidate" else "landed",
             "wallSec": wall, "live": {"first_pass": 1.0, "collision": False}}
            for arm, wall in (("baseline", 100), ("candidate", 80))
        ]
        (root / "cells.jsonl").write_text("\n".join(map(json.dumps, cells)), encoding="utf-8")
        (root / "tier2-deltas.json").write_text('{"t1": 0.1}', encoding="utf-8")
        (root / "reward-version").write_text(version or study.reward_version(), encoding="utf-8")
        return argparse.Namespace(
            cells=root / "cells.jsonl", deltas=root / "tier2-deltas.json", series="s1", out=root / "pairs.jsonl")

    def test_a_live_run_becomes_study_evidence_once(self):
        args = self.live_run(status="failed")
        args.out.write_text(json.dumps(self.row(1, reward="old")), encoding="utf-8")
        got = evaluate.record_pairs(args)
        self.assertEqual((got["recorded"], got["live_pairs"], got["live_landed_delta"]), (1, 1, -1))
        before = args.out.read_text(encoding="utf-8")
        self.assertEqual(json.loads(before.splitlines()[1])["id"], "s1/t1/1")
        with self.assertRaisesRegex(ValueError, "already recorded"):
            evaluate.record_pairs(args)
        self.assertEqual(args.out.read_text(encoding="utf-8"), before)
        args.series = "s2"
        self.assertEqual(evaluate.record_pairs(args)["live_pairs"], 2)

    def test_a_run_scored_by_another_reward_is_refused(self):
        args = self.live_run(version="old")
        with self.assertRaisesRegex(ValueError, "another reward"):
            evaluate.record_pairs(args)
        self.assertFalse(args.out.exists())

    def test_no_evidence_leaves_the_cluster_alone(self):
        with mock.patch.object(study, "PAIRS", Path("absent.jsonl")), ran() as run:
            got = study.facts("")
        run.assert_not_called()
        self.assertEqual(got["metrics"]["frozen"], 0)

    def test_facts_hash_the_manifest_and_the_heldout_set(self):
        manifest = json.dumps({"commit": "c", "files": {"dataset/heldout.jsonl": "1", "thrust": "2"}})
        with mock.patch.object(study, "PAIRS", self.pairs([self.row(i, study.reward_version()) for i in range(6)])), \
                ran(out=f"Welcome\n===1 3\n{manifest}\n"):
            got = study.facts("")
        self.assertEqual((got["metrics"]["frozen"], got["series"]), (1, 3))
        self.assertNotEqual(got["manifest"], got["heldout"])

    def test_misses_keep_their_exit_codes(self):
        for code, err, want in ((75, "", 75), (255, "Permission denied (publickey)", 77),
                                (255, "Connection timed out", 1), (3, "a job named x exists", 1)):
            with ran(code, err=err), mock.patch("sys.stderr"):
                self.assertEqual(study.main(["launch"]), want, err)

    def test_launch_quotes_values_and_refuses_unknown_parameters(self):
        with mock.patch.dict(os.environ, {"THRUST_STUDY_PARAMS": '{"sft_steps": 900.0}'}), ran(out="===123\n") as run:
            self.assertEqual(study.launch("ab12"), {"job_id": "123"})
        self.assertIn(b"export THRUST_RL_STEPS_SFT=900\n", run.call_args.kwargs["input"])
        with mock.patch.dict(os.environ, {"THRUST_STUDY_PARAMS": '{"gate": 1}'}), self.assertRaises(study.Miss):
            study.launch("ab12")

    def test_an_attempt_has_a_job_name_of_its_own(self):
        with mock.patch.dict(os.environ, {"THRUST_STUDY_ATTEMPT": "2"}):
            with ran(out="===123\n") as run:
                study.launch("ab12")
            self.assertIn(b"export attempt=2\n", run.call_args.kwargs["input"])
            with ran(out="===\n===\n===t|FAILED\n") as run:
                self.assertEqual(study.status("ab12"), {"state": "failed"})
            self.assertIn(b"export attempt=2\n", run.call_args.kwargs["input"])
        for script in (study.LAUNCH, study.STATUS):
            self.assertIn('name="thrust-$key-$attempt"', script)

    def test_a_host_that_is_an_option_is_refused(self):
        with mock.patch.dict(os.environ, {"THRUST_SSH_HOST": "-oProxyCommand=x"}), ran() as run:
            with self.assertRaises(study.Miss):
                study.remote("")
        run.assert_not_called()

    def test_job_states(self):
        for args, want in ((("", "PENDING", ""), "queued"), (("", "RUNNING", "x|FAILED"), "running"),
                           (("", "", ""), "absent"), (("True", "", "t|COMPLETED"), "done"),
                           (("False", "", "t|FAILED"), "done"), (("", "", "t|FAILED"), "failed"),
                           (("True", "", "t|FAILED"), "failed"),
                           (("False", "", "t|NODE_FAIL"), "infra_failed"), (("", "", "t|CANCELLED by 5"), "failed")):
            self.assertEqual(study.job_state(*args), want, args)

    def test_collect_reads_the_last_gate_and_the_gpu_time(self):
        sft = {"valid_rate": 0.97, "truncations": 0, "pass": True}
        grpo = {"arms": {"candidate": {"valid_rate": 0.99, "truncations": 1}}, "pass": False,
                "comparisons": [{"mean_deltas": {"scalar": 0.1}}, {"mean_deltas": {"scalar": 0.3}}]}
        text = "===\n7200|cpu=4,gres/gpu=1\n3600|cpu=1\n===sft aa\n" + json.dumps(sft, indent=1)
        got = study.results(text + "\n===grpo bb\n" + json.dumps(grpo, indent=1) + "\n")
        self.assertEqual(got["gpu_hours"], 2)
        self.assertAlmostEqual(got["metrics"]["reward_delta"], 0.2)
        self.assertEqual((got["metrics"]["heldout_pass"], got["artifacts"]["grpo-gate"]), (0, "bb"))
        with self.assertRaises(study.Miss):
            study.results(text + "\n")
        no = "===\n===sft aa\n" + json.dumps({**sft, "pass": False}) + "\n"
        self.assertEqual(study.results(no)["metrics"]["reward_delta"], 0.0)
        with self.assertRaises(study.Miss):
            study.results("===\n")

    def test_a_later_try_needs_the_clusters_eval_to_know_it(self):
        def gate(nth):
            comparison = {"mean_deltas": {"scalar": 0.1}, **({"try": nth} if nth else {})}
            report = {"arms": {"candidate": {"valid_rate": 1, "truncations": 0}}, "pass": True, "comparisons": [comparison]}
            return "===\n===grpo bb\n" + json.dumps(report) + "\n"
        with mock.patch.dict(os.environ, {"THRUST_STUDY_TRY": "2"}):
            with self.assertRaises(study.Miss):
                study.results(gate(None))
            self.assertEqual(study.results(gate(2))["metrics"]["heldout_pass"], 1)

    def test_a_later_try_has_a_wider_interval(self):
        deltas = [0.01 * i for i in range(20)]
        low, high = evaluate.interval(deltas)
        low2, high2 = evaluate.interval(deltas, 2)
        self.assertLess(low2, low)
        self.assertGreater(high2, high)


if __name__ == "__main__":
    unittest.main()
