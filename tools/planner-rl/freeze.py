"""Pin the inputs of planner training in <root>/freeze.json."""

import argparse
import hashlib
import json
import sys
from pathlib import Path

MANIFEST = "freeze.json"
FILES = ("thrust", "gepa-prompt.md")
DATASET = "dataset"
WAVES = "dataset-waves"


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while chunk := handle.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest()


def hash_inputs(root):
    paths = [root / name for name in FILES]
    for folder in (DATASET, WAVES):
        paths += (root / folder).rglob("*")
    return {p.relative_to(root).as_posix(): sha256(p) for p in paths if p.is_file()}


def write(root, commit, force):
    manifest = root / MANIFEST
    if manifest.exists() and not force:
        print(f"{manifest} exists; pass --force to replace it", file=sys.stderr)
        return 2
    files = hash_inputs(root)
    missing = [name for name in FILES if name not in files]
    if not any(name.startswith(DATASET + "/") for name in files):
        missing.append(DATASET + "/")
    if missing:
        for name in missing:
            print(f"missing: {name}", file=sys.stderr)
        return 2
    text = json.dumps({"commit": commit, "files": files}, indent=2, sort_keys=True)
    manifest.write_text(text + "\n", encoding="utf-8", newline="\n")
    print(f"froze {len(files)} files at {commit}")
    return 0


def check(root):
    try:
        frozen = json.loads((root / MANIFEST).read_text(encoding="utf-8"))
        commit, expected = frozen["commit"], dict(frozen["files"])
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"unreadable {root / MANIFEST}: {error}", file=sys.stderr)
        return 2
    actual = hash_inputs(root)
    problems = []
    for name in sorted(expected.keys() | actual.keys()):
        if name not in actual:
            problems.append(f"missing: {name}")
        elif name not in expected:
            problems.append(f"added: {name}")
        elif actual[name] != expected[name]:
            problems.append(f"changed: {name}")
    if problems:
        print("\n".join(problems), file=sys.stderr)
        return 2
    print(f"inputs match {commit}")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("write", "check"):
        command = commands.add_parser(name)
        command.add_argument("--root", type=Path, required=True)
        if name == "write":
            command.add_argument("--commit", required=True)
            command.add_argument("--force", action="store_true")
    args = parser.parse_args(argv)
    if args.command == "write":
        return write(args.root, args.commit, args.force)
    return check(args.root)


if __name__ == "__main__":
    sys.exit(main())
