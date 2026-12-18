"""Plain-text views of a board."""

from todo.model import Board, Task, priority_name


def line(task: Task) -> str:
    parts = [f"#{task.id}", "[ ]" if task.is_open else "[x]", task.title]
    if task.due is not None:
        parts.append(f"due:{task.due.isoformat()}")
    parts += [f"+{t}" for t in task.tags]
    if task.priority != 2:
        parts.append(f"!{priority_name(task.priority)}")
    return " ".join(parts)


def summary(board: Board) -> str:
    counts = {"open": 0, "done": 0, "archived": 0}
    tags: dict[str, int] = {}
    for t in board.tasks.values():
        counts[t.status] += 1
        for name in t.tags:
            tags[name] = tags.get(name, 0) + 1
    out = [f"{k}: {v}" for k, v in counts.items()]
    out += [f"tag {name}: {n}" for name, n in sorted(tags.items())]
    return "\n".join(out) + "\n"
