"""Reads any board file version and writes version 2."""

import json
from datetime import date
from pathlib import Path

from todo.errors import StoreError
from todo.migrate import dump_text, upgrade
from todo.model import STATUSES, Board, Task


def board_from_dict(data: dict) -> Board:
    data = upgrade(data)
    board = Board(next_id=data.get("next_id", 1))
    for key, t in data.get("tasks", {}).items():
        if t.get("status") not in STATUSES or t.get("priority") not in (1, 2, 3):
            raise StoreError(f"task {key}: bad status or priority")
        due = date.fromisoformat(t["due"]) if t.get("due") else None
        board.tasks[int(key)] = Task(int(key), t["title"], t["status"], due, list(t.get("tags", [])),
                                     t["priority"], list(t.get("notes", [])))
    return board


def board_to_dict(board: Board) -> dict:
    return {
        "version": 2,
        "next_id": board.next_id,
        "tasks": {
            str(t.id): {"title": t.title, "status": t.status, "due": t.due.isoformat() if t.due else None,
                        "tags": list(t.tags), "priority": t.priority, "notes": list(t.notes)}
            for t in sorted(board.tasks.values(), key=lambda t: t.id)
        },
    }


def load(path) -> Board:
    """The board in path (any version); an empty board when the file does not exist."""
    p = Path(path)
    if not p.exists():
        return Board()
    return board_from_dict(json.loads(p.read_text(encoding="utf-8")))


def save(path, board: Board) -> None:
    Path(path).write_text(dump_text(board_to_dict(board)), encoding="utf-8", newline="\n")
