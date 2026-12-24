"""Grade a C compiler that writes object files and whole programs itself, with GCC's execution tests.

Every program of gcc.c-torture/execute runs in up to two ways. `object`: the compiler writes a COFF object,
which gcc links. `program`: the compiler writes the finished .exe, with msvcrt.dll and kernel32.dll as its
only libraries. `pack` keeps what this computer's gcc passes in the same way, so every kept test can be
passed. A test passes when the program exits with 0 and prints a number made up for this run at its end: a
program that exits early without running the test scores nothing.
"""

import argparse
import collections
import concurrent.futures
import contextlib
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
import zipfile
from pathlib import Path

SECONDS = 10
MODES = ("object", "program")
STARTS = 5
STACK = "-Wl,--stack,8388608"
# exit() is part of many tests, so the number is printed by a function that runs at exit.
END = '''extern int printf(const char *, ...);
extern int fflush(void *);
typedef int (*zb_end)(void);
extern zb_end _onexit(zb_end);
static int end(void) { printf("\\n%s\\n", "ZB_TOKEN"); fflush(0); return 0; }
__attribute__((constructor)) static void start_end(void) { _onexit(end); }
'''


def run(command, cwd, seconds=60):
    for left in reversed(range(STARTS)):
        try:
            done = subprocess.run(command, cwd=cwd, capture_output=True, timeout=seconds, stdin=subprocess.DEVNULL)
            break
        except subprocess.TimeoutExpired:
            return None, "", "timeout"
        except PermissionError:  # Windows still holds the program that was just written
            if not left:
                raise
            time.sleep(1)
    return done.returncode, *(x.decode("utf-8", "replace") for x in (done.stdout, done.stderr))


# The start of a program without the C runtime's own startup files, for gcc's side of `program`.
START = '''extern void exit(int);
extern int main(int, char **, char **);
extern void (*__CTOR_LIST__[])(void);
void __main(void) {}
void start(void) {
  char *none[] = {0};
  for (int i = 1; __CTOR_LIST__[i]; i++) __CTOR_LIST__[i]();
  exit(main(0, none, none));
}
'''


def check(test, build, work, token):
    """Why this test fails with this compiler, or None."""
    mode, name = test
    exe = work / f"{name}-{mode}.exe"
    why, detail = build(mode, work / "c" / f"{name}.c", exe)
    if why:
        return why, detail
    try:
        code, out, _ = run([str(exe)], work, SECONDS)
    except OSError as error:
        return "does not start", str(error)
    with contextlib.suppress(OSError):  # Windows can still hold it; the folder is deleted later
        exe.unlink()
    if code is None:
        return "timeout", ""
    if code:
        return "wrong result", f"exit {code}"
    return (None, "") if token in out else ("ended early", "")


def link(source, exe, runtime, work):
    code, _, err = run(["gcc", "-o", str(exe), str(source), *runtime, STACK], work)
    return ("does not link", err[:300]) if code else (None, "")


def prepare(work, startup, token):
    """The objects every program links with: Tide's setjmp and the number at the end."""
    (work / "end.c").write_text(END.replace("ZB_TOKEN", token), encoding="utf-8")
    subprocess.run(["gcc", "-c", "-o", "end.o", "end.c"], cwd=work, check=True)
    subprocess.run(["gcc", "-c", "-o", "rt.o", str(startup)], cwd=work, check=True)
    return ["end.o", "rt.o", "-lm"]


def grade_all(tests, build, work, token, jobs):
    with concurrent.futures.ThreadPoolExecutor(jobs) as pool:
        return dict(zip(tests, pool.map(lambda t: check(t, build, work, token), tests)))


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

        (work / "start.c").write_text(START, encoding="utf-8")
        subprocess.run(["gcc", "-c", "-w", "-o", "start.o", "start.c"], cwd=work, check=True)

        def gcc(mode, source, exe):
            made = exe.with_suffix(".o")
            code, _, err = run(["gcc", "-c", "-O0", "-w", "-std=gnu11", "-nostdinc", "-I", "include", "-o", str(made), str(source)], work)
            if code:
                return "does not compile", err[:200]
            if mode == "object":
                return link(made, exe, runtime, work)
            return link(made, exe, ["end.o", "start.o", "-nostdlib", "-nostartfiles", "-Wl,-e,start", "-lmsvcrt-os", "-lkernel32", "-lgcc"], work)

        rows = grade_all([(m, n) for m in MODES for n in own], gcc, work, token, args.jobs)
        kept = [t for t in rows if rows[t][0] is None]
        with zipfile.ZipFile(args.zip, "w", zipfile.ZIP_DEFLATED) as z:
            z.writestr("tests.json", json.dumps(kept))
            for n in sorted({n for _, n in kept}):
                z.write(work / "c" / f"{n}.c", f"c/{n}.c")
            for p in (work / "include").glob("*.h"):
                z.write(p, f"include/{p.name}")
            z.write(args.c_suite / "rt.s", "rt.s")
    print(json.dumps({"tests": collections.Counter(m for m, _ in kept),
                      "dropped": [[m, why, n] for (m, why), n in collections.Counter((t[0], r[0]) for t, r in rows.items() if r[0]).items()]}))


def grade(args):
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
        work, token = Path(tmp), secrets.token_hex(8)
        with zipfile.ZipFile(args.zip) as z:
            z.extractall(work)
        tests = [tuple(t) for t in json.loads((work / "tests.json").read_text(encoding="utf-8"))]
        code, _, build = run(["go", "build", "-o", str(work / "ccomp.exe"), "./cmd/ccomp"], args.tree.resolve(), 600)
        rows = {t: ("no compiler", "") for t in tests}
        if code == 0:
            runtime = prepare(work, work / "rt.s", token)
            # No PATH: a compiler that hands the work to gcc fails here.
            env = {k: v for k, v in os.environ.items() if k.upper() in ("SYSTEMROOT", "TEMP", "TMP")}

            def compiler(mode, source, exe):
                made = exe if mode == "program" else exe.with_suffix(".o")
                more = ["end.c"] if mode == "program" else ["-c"]
                try:
                    done = subprocess.run([str(work / "ccomp.exe"), "-Iinclude", *more, str(source), "-o", str(made)], cwd=work, env=env,
                                          capture_output=True, timeout=60)
                except subprocess.TimeoutExpired:
                    return "compiler timeout", ""
                err = done.stderr.decode("utf-8", "replace")
                if done.returncode:
                    return ("compiler crash" if "panic: " in err or "runtime error" in err else "does not compile"), err[:200]
                if not made.is_file():
                    return "wrote no file", ""
                return link(made, exe, runtime, work) if mode == "object" else (None, "")

            rows = grade_all(tests, compiler, work, token, args.jobs)
    areas = {m: [sum(r[0] is None for t, r in rows.items() if t[0] == m), sum(t[0] == m for t in rows)] for m in MODES}
    # The two ways weigh the same.
    result = {"score": round(sum(a / b for a, b in areas.values()) / len(areas), 4), "areas": areas,
              "totals": {"passed": sum(a for a, _ in areas.values()), "total": len(tests)},
              "graderError": None if code == 0 else f"the build failed: {build[-500:]}",
              "why": [[m, why, n] for (m, why), n in collections.Counter((t[0], r[0]) for t, r in rows.items() if r[0]).most_common()],
              "failed": [[*t, *r] for t, r in rows.items() if r[0]]}
    args.out.write_text(json.dumps(result, indent=1), encoding="utf-8")
    print(json.dumps({k: result[k] for k in ("score", "totals", "areas", "graderError", "why")}))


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
