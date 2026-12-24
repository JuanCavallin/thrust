"""The JavaScript grader, checked with small engines written in Python."""

import argparse
import contextlib
import io
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "projects" / "jsengine"))
import grade  # noqa: E402

TESTS = {
    "built-ins/runs.js": "/*---\nincludes: [extra.js]\n---*/\nok",
    "built-ins/throws.js": "/*---\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\nTypeError",
    "language/early.js": "/*---\nnegative:\n  phase: parse\n  type: SyntaxError\nflags: [raw]\n---*/\nSyntaxError",
    "language/later.js": "/*---\nflags:\n  - async\n  - noStrict\n---*/\nasync",
    "language/worker.js": "/*---\n---*/\n$262.agent.start()",
    "language/planned.js": "/*---\nfeatures: [decorators]\n---*/\n",
    "language/a_FIXTURE.js": "",
}
# Files run in order; a file's last line says what it does.
ENGINE = """
import sys
for name in sys.argv[1:]:
    text = open(name, encoding="utf-8").read().strip()
    last = text.splitlines()[-1] if text else ""
    if text.startswith("print("):
        print(text.split('"')[1])
    elif last.endswith("Error"):
        print("Uncaught " + last + ": x", file=sys.stderr)
        sys.exit(2 if last == "SyntaxError" else 1)
    elif last == "async":
        print("Test262:AsyncTestComplete")
"""


class GraderTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        suite = self.tmp / "suite"
        for name, text in {**{f"test/{k}": v for k, v in TESTS.items()},
                           **{f"harness/{h}.js": "//" for h in ("assert", "sta", "doneprintHandle", "extra")},
                           "features.txt": "# Planned\ndecorators\n## Standard language features\nlet\n"}.items():
            (suite / name).parent.mkdir(parents=True, exist_ok=True)
            (suite / name).write_text(text, encoding="utf-8")
        for args in (("init", "-q"), ("-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false",
                                      "commit", "-q", "--allow-empty", "-m", "x")):
            subprocess.run(["git", *args], cwd=suite, check=True)
        with contextlib.redirect_stdout(io.StringIO()):
            grade.pack(argparse.Namespace(suite=suite, zip=self.tmp / "tests.zip", size=100, areas=["annexB", "built-ins", "language"], only=None))

    def score(self, source):
        (self.tmp / "engine.py").write_text(source, encoding="utf-8")
        out = self.tmp / "out.json"
        subprocess.run([sys.executable, grade.__file__, "grade", "--zip", str(self.tmp / "tests.zip"), "--out", str(out),
                        "--engine", sys.executable, str(self.tmp / "engine.py")], check=True, capture_output=True)
        return json.loads(out.read_text(encoding="utf-8"))

    def test_a_right_engine_passes_every_picked_test(self):
        found = self.score(ENGINE)
        self.assertEqual((found["score"], found["totals"]), (1.0, {"passed": 4, "total": 4}))

    def test_an_engine_that_does_nothing_scores_nothing(self):
        self.assertEqual(self.score("")["score"], 0)

    def test_an_engine_that_fails_everything_scores_nothing(self):
        fail = "import sys; print('Uncaught SyntaxError: x', file=sys.stderr); sys.exit(2)"
        self.assertEqual(self.score(fail)["score"], 0)

    def test_the_wrong_error_or_phase_fails(self):
        found = self.score(ENGINE.replace('2 if last == "SyntaxError" else 1', "1"))
        self.assertEqual([f[:2] for f in found["failed"]], [["test/language/early.js", "exit 1"]])
        found = self.score(ENGINE.replace('"Uncaught " + last', '"Uncaught Error"'))
        self.assertEqual({f[1] for f in found["failed"]}, {"wrong error"})


if __name__ == "__main__":
    unittest.main()
