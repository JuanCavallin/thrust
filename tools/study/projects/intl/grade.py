"""Grade the Intl object with the JavaScript engine's grader, on a zip packed with `--areas intl402`."""

import runpy
from pathlib import Path

runpy.run_path(str(Path(__file__).resolve().parents[1] / "jsengine" / "grade.py"), run_name="__main__")
