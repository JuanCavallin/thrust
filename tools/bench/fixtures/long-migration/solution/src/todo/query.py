"""Questions about a board."""

from datetime import date

from todo.model import Board, Task


def open_tasks(board: Board) -> list[Task]:
    return [t for t in board.tasks.values() if t.is_open]


def by_tag(board: Board, name: str) -> list[Task]:
    return [t for t in board.tasks.values() if name in t.tags and t.status != "archived"]


def overdue(board: Board, today: date) -> list[Task]:
    return [t for t in open_tasks(board) if t.due is not None and t.due < today]


def sorted_tasks(tasks) -> list[Task]:
    """Highest priority first, then earliest due (no due date last), then id."""
    return sorted(tasks, key=lambda t: (-t.priority, t.due is None, t.due or date.min, t.id))
