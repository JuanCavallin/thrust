"""Grade a JavaScript engine with a fixed sample of test262.

`pack` picks the sample from a test262 checkout and stores it in one zip file. `grade` runs an engine on
it. A test passes when its exit code is right, a negative test also names the right error, and a
positive one reaches a last script that prints a number made up for this run. A negative test counts
only when its helper scripts run cleanly, so an engine that fails everything scores nothing.
"""

import argparse
import collections
import concurrent.futures
import ctypes
import functools
import hashlib
import json
import os
import re
import secrets
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

SIZE = 2000
SECONDS = 10
MEMORY = 512 << 20
SKIP = re.compile(r"createRealm|IsHTMLDDA|\$262\.agent|\$262\.AbstractModuleSource|CanBlockIsFalse|CanBlockIsTrue")
FROM = re.compile(r"""['"](\./[^'"]+|\.\./[^'"]+)['"]""")


def meta(text):
    """The parts of a test's header that decide how it runs."""
    head = re.search(r"/\*---(.*?)---\*/", text, re.S)
    head = head.group(1).replace("\r\n", "\n").replace("\r", "\n") if head else ""

    def many(key):
        found = re.search(rf"^{key}:[ \t]*(?:\[(.*?)\]|((?:\n[ \t]*-[^\n]*)+))", head, re.S | re.M)
        return re.findall(r"[^\s,\[\]]+", re.sub(r"\n[ \t]*-", " ", found.group(1) or found.group(2) or "")) if found else []

    bad = re.search(r"^negative:\s*\n((?:[ \t]+[^\n]*\n?)+)", head, re.M)
    part = (lambda k: re.search(rf"{k}:\s*(\w+)", bad.group(1)).group(1)) if bad else (lambda k: None)
    return {"flags": many("flags"), "includes": many("includes"), "features": many("features"),
            "phase": part("phase"), "error": part("type")}


def proposals(text):
    """Features that are not in the standard yet: everything above the 'Standard' heading."""
    top = text.split("## Standard language features")[0]
    return {line.split("#")[0].strip() for line in top.splitlines()} - {""}


def pack(args):
    root, future = args.suite.resolve(), proposals((args.suite / "features.txt").read_text(encoding="utf-8"))
    names = [p.relative_to(root).as_posix() for a in args.areas
             for p in (root / "test" / a).rglob("*.js") if "_FIXTURE" not in p.name]
    names.sort(key=lambda n: hashlib.sha256(n.encode()).hexdigest())
    if args.only:
        known = json.loads(args.only.read_text(encoding="utf-8"))
        names = [n for n in names if n not in {f[0] for f in known["failed"]}]
    tests, files, skipped = [], set(), 0
    for name in names:
        if len(tests) == args.size:
            break
        text = (root / name).read_bytes().decode("utf-8", "replace")
        about = meta(text)
        helpers = "".join((root / "harness" / i).read_text(encoding="utf-8") for i in about["includes"])
        if SKIP.search(text + helpers) or future & set(about["features"]):
            skipped += 1
            continue
        flags = set(about["flags"])
        free = not flags & {"onlyStrict", "noStrict", "raw", "module"}
        strict = "onlyStrict" in flags or (free and int(hashlib.sha256(name.encode()).hexdigest()[-1], 16) % 2 == 1)
        first = [] if "raw" in flags else ["assert.js", "sta.js"]
        tests.append({"name": name, "module": "module" in flags, "strict": strict, "async": "async" in flags,
                      "includes": first + (["doneprintHandle.js"] if "async" in flags else []) + about["includes"],
                      "phase": about["phase"], "error": about["error"]})
        todo = [root / name]
        while todo:  # the test, and every file it can import
            path = todo.pop()
            rel = path.relative_to(root).as_posix()
            if rel in files:
                continue
            files.add(rel)
            if path.suffix == ".js":
                found = FROM.findall(path.read_bytes().decode("utf-8", "replace"))
                todo += [q for q in ((path.parent / f).resolve() for f in found) if q.is_file() and q.is_relative_to(root)]
    files |= {f"harness/{i}" for t in tests for i in t["includes"]}
    commit = subprocess.run(["git", "-C", str(root), "rev-parse", "HEAD"], capture_output=True, text=True, check=True)
    with zipfile.ZipFile(args.zip, "x", zipfile.ZIP_DEFLATED) as z:
        z.writestr("tests.json", json.dumps({"commit": commit.stdout.strip(), "tests": tests}))
        for rel in sorted(files):
            z.writestr(rel, (root / rel).read_bytes())
    print(json.dumps({"tests": len(tests), "files": len(files), "skipped": skipped}))


def limit_memory():
    """Cap this process and every one it starts at MEMORY each, so a runaway engine cannot fill the computer."""
    if os.name != "nt":
        import resource
        resource.setrlimit(resource.RLIMIT_DATA, (MEMORY, MEMORY))
        return
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateJobObjectW.restype = kernel.GetCurrentProcess.restype = ctypes.c_void_p
    kernel.SetInformationJobObject.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p, ctypes.c_uint32]
    kernel.AssignProcessToJobObject.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
    # JOBOBJECT_EXTENDED_LIMIT_INFORMATION on 64-bit Windows: flags at byte 16, ProcessMemoryLimit at 112.
    info = bytearray(144)
    info[16:20] = (0x100).to_bytes(4, "little")  # JOB_OBJECT_LIMIT_PROCESS_MEMORY
    info[112:120] = MEMORY.to_bytes(8, "little")
    job = kernel.CreateJobObjectW(None, None)
    if not (kernel.SetInformationJobObject(job, 9, bytes(info), len(info))
            and kernel.AssignProcessToJobObject(job, kernel.GetCurrentProcess())):
        raise ctypes.WinError(ctypes.get_last_error())


def verdict(test, code, out, err, token):
    """None when the test passed, else why not."""
    if test["error"]:
        if code != (1 if test["phase"] == "runtime" else 2):
            return "should have failed" if code == 0 else f"exit {code}"
        return None if re.search(rf"^Uncaught {test['error']}\b", err, re.M) else "wrong error"
    if code:
        return "crash" if re.search(r"^(panic|fatal error|runtime): ", err, re.M) else f"exit {code}"
    if token not in out.splitlines():
        return "did not finish"
    return "async test did not complete" if test["async"] and "Test262:AsyncTestComplete" not in out else None


def grade(args):
    rows = []
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
        root = Path(tmp)
        with zipfile.ZipFile(args.zip) as z:
            z.extractall(root)
        suite = json.loads((root / "tests.json").read_text(encoding="utf-8"))
        suite["tests"] = suite["tests"][:args.first]
        engine, build = args.engine, ""
        if not engine:
            exe = root / ("engine.exe" if os.name == "nt" else "engine")
            done = subprocess.run(["go", "build", "-o", str(exe), "."], cwd=args.tree, capture_output=True, text=True,
                                  env={**os.environ, "GOFLAGS": "-mod=mod", "GOPROXY": "off", "CGO_ENABLED": "0"})
            engine, build = [str(exe)], done.stderr[-2000:] if done.returncode else ""
        token = secrets.token_hex(12)
        (root / "last.js").write_text(f'print("{token}");\n', encoding="utf-8")
        # No PATH: an engine that hands the work to Node or another program fails here.
        env = {k: v for k, v in os.environ.items() if k.upper() in ("SYSTEMROOT", "TEMP", "TMP")}
        limit_memory()

        def start(files):
            return subprocess.run([*engine, *files, str(root / "last.js")], cwd=root, env=env, capture_output=True,
                                  stdin=subprocess.DEVNULL, timeout=SECONDS)

        @functools.cache
        def helpers_run(names):
            try:
                done = start([str(root / "harness" / i) for i in names])
            except subprocess.TimeoutExpired:
                return False
            return done.returncode == 0 and token in done.stdout.decode("utf-8", "replace").splitlines()

        def one(test):
            path = root / test["name"]
            if test["error"] and not helpers_run(tuple(test["includes"])):
                return test, "helpers do not run", ""
            if test["strict"]:
                path.write_bytes(b'"use strict";\n' + path.read_bytes())
            try:
                done = start([*(str(root / "harness" / i) for i in test["includes"]),
                              *(["--module"] if test["module"] else []), str(path)])
            except subprocess.TimeoutExpired:
                return test, "timeout", ""
            out, err = (x.decode("utf-8", "replace") for x in (done.stdout, done.stderr))
            return test, verdict(test, done.returncode, out, err, token), err[:200]

        if not build:
            with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
                rows = list(pool.map(one, suite["tests"]))
        total = len(suite["tests"])
    areas = collections.defaultdict(lambda: [0, 0])
    for test, why, _ in rows:
        parts = test["name"].split("/")
        for area in ("must fail" if test["error"] else "must run", "/".join(parts[1:3])):
            areas[area][0] += why is None
            areas[area][1] += 1
    passed = sum(why is None for _, why, _ in rows)
    result = {"score": round(passed / total, 4), "totals": {"passed": passed, "total": total},
              "graderError": f"the build failed: {build}" if build else None, "suite": suite["commit"],
              "why": collections.Counter(w for _, w, _ in rows if w).most_common(12),
              "areas": {k: v for k, v in sorted(areas.items(), key=lambda x: -x[1][1])},
              "failed": [[t["name"], w, e] for t, w, e in rows if w]}
    args.out.write_text(json.dumps(result, indent=1), encoding="utf-8")
    print(json.dumps({k: result[k] for k in ("score", "totals", "graderError", "why")}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(required=True)
    p = sub.add_parser("pack")
    p.set_defaults(act=pack)
    p.add_argument("--suite", type=Path, required=True)
    p.add_argument("--zip", type=Path, required=True)
    p.add_argument("--size", type=int, default=SIZE)
    p.add_argument("--areas", nargs="+", default=["annexB", "built-ins", "language"])
    p.add_argument("--only", type=Path, help="a grade of a finished engine: keep only the tests it passed")
    p = sub.add_parser("grade")
    p.set_defaults(act=grade)
    p.add_argument("--zip", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--first", type=int, help="only this many tests, for a quick look")
    p.add_argument("--jobs", type=int, default=max(2, (os.cpu_count() or 4) * 5 // 8))
    which = p.add_mutually_exclusive_group(required=True)
    which.add_argument("--tree", type=Path, help="a Go checkout to build")
    which.add_argument("--engine", nargs=argparse.REMAINDER, help="an engine command to grade as it is (last option)")
    args = parser.parse_args()
    args.act(args)


if __name__ == "__main__":
    sys.exit(main())
