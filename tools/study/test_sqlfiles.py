"""The SQL grader: SQLite passes its own tests, and an engine that refuses everything scores nothing."""

import argparse
import json
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

PROJECT = Path(__file__).resolve().parent / "projects" / "sqlfiles"

STANDIN = '''
import json, sqlite3, sys
db = sqlite3.connect(":memory:", isolation_level=None)
def field(v):
    return "N" if v is None else f"I{v}" if isinstance(v, int) else f"R{v!r}" if isinstance(v, float) else "T" + json.dumps(v)
for line in sys.stdin.buffer:
    try:
        if REFUSE:
            raise sqlite3.Error("no")
        cursor = db.execute(json.loads(line))
        rows = cursor.fetchall() if cursor.description else []
        reply = f"ok {len(cursor.description or [])} {len(rows)}\\n" + "".join("\\t".join(map(field, r)) + "\\n" for r in rows)
    except sqlite3.Error:
        reply = "err refused\\n"
    sys.stdout.buffer.write(reply.encode())
    sys.stdout.buffer.flush()
'''


class GraderTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # Every project names its grader `grade`: load this one, then give the name back.
        others = {name: sys.modules.pop(name) for name in ("grade", "cases") if name in sys.modules}
        sys.path.insert(0, str(PROJECT))
        try:
            import cases
            import grade
        finally:
            sys.path.remove(str(PROJECT))
            sys.modules.pop("grade", None)
            sys.modules.pop("cases", None)
            sys.modules.update(others)
        cls.grade, cls.dir = grade, tempfile.TemporaryDirectory(ignore_cleanup_errors=True)
        cls.addClassCleanup(cls.dir.cleanup)
        before, cases.VARIANTS = cases.VARIANTS, 2
        cls.addClassCleanup(setattr, cases, "VARIANTS", before)
        zipped = Path(cls.dir.name) / "tests.zip"
        grade.pack(argparse.Namespace(zip=zipped, seed="test"))
        with zipfile.ZipFile(zipped) as z:
            cls.suite = json.loads(z.read("tests.json"))["sequences"]

    def play(self, refuse):
        engine = Path(self.dir.name) / f"engine-{refuse}.py"
        engine.write_text(f"REFUSE = {refuse}\n{STANDIN}", encoding="utf-8")
        home = tempfile.mkdtemp(dir=self.dir.name)
        return [(q["name"], sql, why) for q in self.suite for sql, why in self.grade.play([sys.executable, str(engine)], home, q)]

    def test_sqlite_passes_everything(self):
        self.assertEqual([r for r in self.play(False) if r[2]], [])

    def test_an_engine_that_refuses_everything_passes_only_checks_of_files_it_should_not_have_changed(self):
        passed = {name.split("-")[0] for name, _, why in self.play(True) if not why}
        self.assertLessEqual(passed, {"change", "commits"})


if __name__ == "__main__":
    unittest.main()
