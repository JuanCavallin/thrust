"""Board file versions: detection, the v1 to v2 migration, and upgrading a file in place."""

import copy
import json
import os
from pathlib import Path

from todo.errors import MigrationError, StoreError, UnsupportedVersionError
from todo.model import PRIORITIES, normalize_tags, parse_due

CURRENT = 2


def dump_text(data: dict) -> str:
    return json.dumps(data, indent=2, sort_keys=True) + "\n"


def detect_version(data) -> int:
    if not isinstance(data, dict):
        raise StoreError("not a todo file")
    version = data.get("version", 1)
    if type(version) is not int or version not in (1, CURRENT):
        raise UnsupportedVersionError(version)
    return version


def _task(raw: dict, archived: set) -> tuple[int, dict]:
    tid = raw.get("id")
    if type(tid) is not int or tid < 1:
        raise MigrationError(tid, "bad id")
    title = raw.get("title")
    if not isinstance(title, str) or not title.strip():
        raise MigrationError(tid, "missing title")
    done = bool(raw.get("done", False))
    if tid in archived and not done:
        raise MigrationError(tid, "archived but not done")
    priority = raw.get("priority", "normal")
    if priority not in PRIORITIES:
        raise MigrationError(tid, f"bad priority {priority!r}")
    try:
        due = parse_due(raw.get("due"))
    except ValueError:
        raise MigrationError(tid, f"bad due date {raw.get('due')!r}") from None
    status = "archived" if tid in archived else "done" if done else "open"
    return tid, {
        "title": title,
        "status": status,
        "due": due.isoformat() if due else None,
        "tags": normalize_tags((raw.get("tags") or "").split(",")),
        "priority": PRIORITIES[priority],
        "notes": [n for n in (raw.get("notes") or "").splitlines() if n.strip()],
    }


def migrate_v1_to_v2(data: dict) -> dict:
    """The v2 form of a v1 board; data itself is left unchanged."""
    if detect_version(data) != 1:
        raise MigrationError(None, "not a version 1 file")
    data = copy.deepcopy(data)
    archived = set(data.get("archived", []))
    tasks: dict[str, dict] = {}
    for raw in data.get("tasks", []):
        tid, task = _task(raw, archived)
        if str(tid) in tasks:
            raise MigrationError(tid, "duplicate id")
        tasks[str(tid)] = task
    for tid in sorted(archived):
        if str(tid) not in tasks:
            raise MigrationError(tid, "archived but missing")
    first_free = max((int(k) for k in tasks), default=0) + 1
    next_id = data.get("next_id", first_free)
    return {"version": 2, "next_id": max(next_id, first_free), "tasks": tasks}


def upgrade(data: dict) -> dict:
    """data at the current version."""
    return migrate_v1_to_v2(data) if detect_version(data) == 1 else data


def upgrade_file(path, backup: bool = True) -> bool:
    """Migrates the file at path to v2; True when it changed. The original bytes go to
    `<name>.v1.bak` when backup is set, and the new file replaces the old one atomically."""
    p = Path(path)
    if not p.exists():
        raise StoreError(f"no file {p}")
    raw = p.read_bytes()
    try:
        data = json.loads(raw)
    except json.JSONDecodeError:
        raise StoreError(f"{p} is not JSON") from None
    if detect_version(data) == CURRENT:
        return False
    text = dump_text(migrate_v1_to_v2(data))
    if backup:
        p.with_name(p.name + ".v1.bak").write_bytes(raw)
    tmp = p.with_name(p.name + ".tmp")
    tmp.write_text(text, encoding="utf-8", newline="\n")
    os.replace(tmp, p)
    return True
