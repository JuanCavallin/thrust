"""Runs the Python tests and the JavaScript tests; exits non-zero if either fails."""
import subprocess
import sys

py = subprocess.run([sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", "api"])
js = subprocess.run(["node", "--test", "web/*.test.mjs"])
sys.exit(1 if py.returncode or js.returncode else 0)
