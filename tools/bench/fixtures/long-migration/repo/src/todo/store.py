"""Reads and writes the board file."""

import json
from pathlib import Path

from todo.model import Board, Task


def board_from_dict(data: dict) -> Board:
    tasks = [Task(**t) for t in data.get("tasks", [])]
    return Board(tasks, data.get("next_id", 1), list(data.get("archived", [])))


def board_to_dict(board: Board) -> dict:
    return {
        "next_id": board.next_id,
        "archived": list(board.archived),
        "tasks": [vars(t).copy() for t in board.tasks],
    }


def load(path) -> Board:
    """The board in path; an empty board when the file does not exist."""
    p = Path(path)
    if not p.exists():
        return Board()
    return board_from_dict(json.loads(p.read_text(encoding="utf-8")))


def save(path, board: Board) -> None:
    text = json.dumps(board_to_dict(board), indent=2, sort_keys=True) + "\n"
    Path(path).write_text(text, encoding="utf-8")
