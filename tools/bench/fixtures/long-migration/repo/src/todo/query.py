"""Questions about a board."""

from datetime import date

from todo.model import PRIORITIES, Board, Task


def open_tasks(board: Board) -> list[Task]:
    return [t for t in board.tasks if not t.done]


def by_tag(board: Board, name: str) -> list[Task]:
    return [t for t in board.tasks if name in t.tag_list() and not board.is_archived(t)]


def overdue(board: Board, today: date) -> list[Task]:
    return [t for t in open_tasks(board) if t.due_date() is not None and t.due_date() < today]


def sorted_tasks(tasks: list[Task]) -> list[Task]:
    """Highest priority first, then earliest due (no due date last), then id."""
    def key(t: Task):
        due = t.due_date()
        return (-PRIORITIES.index(t.priority), due is None, due or date.min, t.id)
    return sorted(tasks, key=key)


def status(board: Board, task: Task) -> str:
    if board.is_archived(task):
        return "archived"
    return "done" if task.done else "open"
