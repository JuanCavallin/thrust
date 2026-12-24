"""Grade a C compiler with GCC's own execution tests (gcc.c-torture/execute).

`pack` keeps the tests that this computer's gcc compiles from the same headers and runs cleanly, so
every kept test can be passed. A test passes when the compiler's assembly links, and the program exits
with 0: each one checks itself and calls abort() when it is wrong. Each program also ends with a number
made up for this run, so a compiler whose programs exit early without running the test scores nothing.
"""

import argparse
import collections
import concurrent.futures
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

SECONDS = 10
STACK = "-Wl,--stack,8388608"
# exit() is part of many tests, so the number is printed by a function that runs at exit.
END = '''#include <stdio.h>
#include <stdlib.h>
static void end(void) { printf("\\n%s\\n", ZB_TOKEN); fflush(stdout); }
__attribute__((constructor)) static void start(void) { atexit(end); }
'''


def run(command, cwd, seconds=60):
    try:
        done = subprocess.run(command, cwd=cwd, capture_output=True, timeout=seconds, stdin=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        return None, "", "timeout"
    return done.returncode, *(x.decode("utf-8", "replace") for x in (done.stdout, done.stderr))


def check(name, compile_to, work, runtime, token):
    """Why this test fails with this compiler, or None."""
    asm, exe = work / f"{name}.s", work / f"{name}.exe"
    code, _, err = compile_to(work / "c" / f"{name}.c", asm)
    if code:
        return ("compiler crash" if "panic: " in err or "runtime error" in err else "does not compile"), err[:200]
    if code is None:
        return "compiler timeout", ""
    code, _, err = run(["gcc", "-o", str(exe), str(asm), *runtime, STACK], work)
    if code != 0:
        return "does not link", err[:300]
    code, out, _ = run([str(exe)], work, SECONDS)
    exe.unlink(missing_ok=True)
    if code is None:
        return "timeout", ""
    if code:
        return "wrong result", f"exit {code}"
    return (None, "") if token in out else ("ended early", "")


def prepare(work, startup, token):
    """The objects every program links with: Tide's setjmp and the number at the end."""
    (work / "end.c").write_text(END, encoding="utf-8")
    subprocess.run(["gcc", "-c", "-o", "end.o", f'-DZB_TOKEN="{token}"', "end.c"], cwd=work, check=True)
    subprocess.run(["gcc", "-c", "-o", "rt.o", str(startup)], cwd=work, check=True)
    return ["end.o", "rt.o", "-lm"]


def grade_all(names, compile_to, work, runtime, token, jobs):
    with concurrent.futures.ThreadPoolExecutor(jobs) as pool:
        return dict(zip(names, pool.map(lambda n: check(n, compile_to, work, runtime, token), names)))


def pack(args):
    found = sorted((args.suite / "gcc" / "testsuite" / "gcc.c-torture" / "execute").glob("*.c"))
    # Tests with options of their own test GCC's flags. The rest is plain C and GNU C.
    found = [p for p in found if not re.search(rb"dg-(options|additional-sources|additional-options)", p.read_bytes())]
    own = [p.stem for p in found if re.search(rb"\bmain\b", p.read_bytes())]
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
        work, token = Path(tmp), secrets.token_hex(8)
        (work / "c").mkdir()
        for p in found:
            shutil.copy(p, work / "c")
        shutil.copytree(args.c_suite / "include", work / "include")
        runtime = prepare(work, args.c_suite / "rt.s", token)

        def gcc(source, asm):
            return run(["gcc", "-S", "-O0", "-w", "-std=gnu11", "-nostdinc", "-I", "include", "-o", str(asm), str(source)], work)

        rows = grade_all(own, gcc, work, runtime, token, args.jobs)
        kept = [n for n in own if rows[n][0] is None]
        with zipfile.ZipFile(args.zip, "w", zipfile.ZIP_DEFLATED) as z:
            z.writestr("tests.json", json.dumps(kept))
            for n in kept:
                z.write(work / "c" / f"{n}.c", f"c/{n}.c")
            for p in (work / "include").glob("*.h"):
                z.write(p, f"include/{p.name}")
            z.write(args.c_suite / "rt.s", "rt.s")
    print(json.dumps({"tests": len(kept), "dropped": collections.Counter(r[0] for r in rows.values() if r[0])}))


def grade(args):
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
        work, token = Path(tmp), secrets.token_hex(8)
        with zipfile.ZipFile(args.zip) as z:
            z.extractall(work)
        names = json.loads((work / "tests.json").read_text(encoding="utf-8"))
        code, _, build = run(["go", "build", "-o", str(work / "ccomp.exe"), "./cmd/ccomp"], args.tree.resolve(), 600)
        rows = {n: ("no compiler", "") for n in names}
        if code == 0:
            runtime = prepare(work, work / "rt.s", token)
            # No PATH: a compiler that hands the work to gcc fails here.
            env = {k: v for k, v in os.environ.items() if k.upper() in ("SYSTEMROOT", "TEMP", "TMP")}

            def compiler(source, asm):
                try:
                    done = subprocess.run([str(work / "ccomp.exe"), "-Iinclude", str(source),
                                           "-o", str(asm)], cwd=work, env=env, capture_output=True, timeout=60)
                except subprocess.TimeoutExpired:
                    return None, "", "timeout"
                return done.returncode, "", done.stderr.decode("utf-8", "replace")

            rows = grade_all(names, compiler, work, runtime, token, args.jobs)
    passed = sum(r[0] is None for r in rows.values())
    result = {"score": round(passed / len(names), 4), "totals": {"passed": passed, "total": len(names)},
              "graderError": None if code == 0 else f"the build failed: {build[-500:]}",
              "why": collections.Counter(r[0] for r in rows.values() if r[0]).most_common(),
              "failed": [[n, *r] for n, r in rows.items() if r[0]]}
    args.out.write_text(json.dumps(result, indent=1), encoding="utf-8")
    print(json.dumps({k: result[k] for k in ("score", "totals", "graderError", "why")}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(required=True)
    jobs = max(2, (os.cpu_count() or 4) * 5 // 8)
    p = sub.add_parser("pack")
    p.set_defaults(act=pack)
    p.add_argument("--suite", type=Path, required=True, help="a GCC checkout")
    p.add_argument("--c-suite", type=Path, required=True, help="Tide's ccompiler/suite, for its headers")
    p.add_argument("--zip", type=Path, required=True)
    p.add_argument("--jobs", type=int, default=jobs)
    p = sub.add_parser("grade")
    p.set_defaults(act=grade)
    p.add_argument("--zip", type=Path, required=True)
    p.add_argument("--tree", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--jobs", type=int, default=jobs)
    args = parser.parse_args()
    args.act(args)


if __name__ == "__main__":
    sys.exit(main())
