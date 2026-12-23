import contextlib
import io
import tempfile
import unittest
from pathlib import Path

import freeze


class FreezeTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.put("thrust", b"binary")
        self.put("gepa-prompt.md", b"prompt")
        self.put("dataset/train/a.jsonl", b"row")

    def put(self, name, data):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)

    def run_cli(self, *args):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = freeze.main([*args, "--root", str(self.root)])
        return code, out.getvalue() + err.getvalue()

    def write(self, *extra, commit="abc123"):
        return self.run_cli("write", "--commit", commit, *extra)

    def assert_mismatch(self, line):
        code, output = self.run_cli("check")
        self.assertEqual(code, 2)
        self.assertIn(line, output)

    def test_write_then_check_passes(self):
        self.assertEqual(self.write()[0], 0)
        manifest = (self.root / "freeze.json").read_text(encoding="utf-8")
        self.assertIn("abc123", manifest)
        self.assertIn("dataset/train/a.jsonl", manifest)
        self.assertEqual(self.run_cli("check")[0], 0)

    def test_changed_binary(self):
        self.write()
        self.put("thrust", b"other")
        self.assert_mismatch("changed: thrust\n")

    def test_added_dataset_file(self):
        self.write()
        self.put("dataset/heldout/b.jsonl", b"row")
        self.assert_mismatch("added: dataset/heldout/b.jsonl")

    def test_added_dataset_waves(self):
        self.write()
        self.put("dataset-waves/w.jsonl", b"row")
        self.assert_mismatch("added: dataset-waves/w.jsonl")

    def test_missing_prompt(self):
        self.write()
        (self.root / "gepa-prompt.md").unlink()
        self.assert_mismatch("missing: gepa-prompt.md")

    def test_missing_manifest(self):
        self.assert_mismatch("freeze.json")

    def test_write_needs_every_required_input(self):
        (self.root / "thrust").unlink()
        code, output = self.write()
        self.assertEqual(code, 2)
        self.assertIn("missing: thrust", output)
        self.assertFalse((self.root / "freeze.json").exists())

    def test_second_write_needs_force(self):
        self.write()
        code, output = self.write(commit="def456")
        self.assertEqual(code, 2)
        self.assertIn("--force", output)
        manifest = self.root / "freeze.json"
        self.assertIn("abc123", manifest.read_text(encoding="utf-8"))
        self.assertEqual(self.write("--force", commit="def456")[0], 0)
        self.assertIn("def456", manifest.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
