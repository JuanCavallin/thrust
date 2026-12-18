"""Plain-text views of a board."""

from todo.model import Board, Task
from todo.query import status


def line(task: Task) -> str:
    parts = [f"#{task.id}", "[x]" if task.done else "[ ]", task.title]
    if task.due is not None:
        parts.append(f"due:{task.due_date().isoformat()}")
    parts += [f"+{t}" for t in task.tag_list()]
    if task.priority != "normal":
        parts.append(f"!{task.priority}")
    return " ".join(parts)


def summary(board: Board) -> str:
    counts = {"open": 0, "done": 0, "archived": 0}
    tags: dict[str, int] = {}
    for t in board.tasks:
        counts[status(board, t)] += 1
        for name in t.tag_list():
            tags[name] = tags.get(name, 0) + 1
    out = [f"{k}: {v}" for k, v in counts.items()]
    out += [f"tag {name}: {n}" for name, n in sorted(tags.items())]
    return "\n".join(out) + "\n"
