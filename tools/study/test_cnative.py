"""python -m unittest discover -s tools/study -p test_cnative.py"""
import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SPEC = importlib.util.spec_from_file_location("cnative_grade", Path(__file__).parent / "projects" / "cnative" / "grade.py")
grade = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(grade)


class Start(unittest.TestCase):
    """Windows can refuse to start a program that was written a moment ago."""

    def check(self, *answers):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(grade.time, "sleep"), \
                mock.patch.object(grade.subprocess, "run", side_effect=answers):
            return grade.check(("object", "a"), lambda *_: (None, ""), Path(tmp), "TOKEN")

    def test_a_refused_start_is_tried_again(self):
        done = subprocess.CompletedProcess([], 0, b"TOKEN", b"")
        self.assertEqual(self.check(PermissionError(13, "denied"), done), (None, ""))

    def test_a_program_that_never_starts_fails_alone(self):
        why, detail = self.check(*[PermissionError(13, "denied")] * grade.STARTS)
        self.assertEqual(why, "does not start")
        self.assertIn("denied", detail)

    def test_a_program_that_cannot_be_deleted_keeps_its_result(self):
        done = subprocess.CompletedProcess([], 0, b"TOKEN", b"")
        with mock.patch.object(grade.Path, "unlink", side_effect=PermissionError(13, "denied")):
            self.assertEqual(self.check(done), (None, ""))


if __name__ == "__main__":
    unittest.main()
