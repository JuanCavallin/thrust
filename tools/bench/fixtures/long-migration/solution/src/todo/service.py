"""Changes to a board. Every error is a ValueError."""

from todo.model import Board, Task, normalize_tags, parse_due, priority_value


def add(board: Board, title: str, due: str | None = None, tags=(), priority="normal") -> Task:
    if not title.strip():
        raise ValueError("a task needs a title")
    task = Task(board.next_id, title.strip(), due=parse_due(due), tags=normalize_tags(tags),
                priority=priority_value(priority))
    board.tasks[task.id] = task
    board.next_id += 1
    return task


def complete(board: Board, task_id: int) -> None:
    task = board.get(task_id)
    if task.status == "open":
        task.status = "done"


def reopen(board: Board, task_id: int) -> None:
    task = board.get(task_id)
    if task.status == "archived":
        raise ValueError(f"task {task_id} is archived")
    task.status = "open"


def archive(board: Board, task_id: int) -> None:
    task = board.get(task_id)
    if task.status == "open":
        raise ValueError(f"task {task_id} is not done")
    task.status = "archived"


def tag(board: Board, task_id: int, name: str) -> None:
    task = board.get(task_id)
    if "," in name or not name.strip():
        raise ValueError(f"bad tag {name!r}")
    task.tags = normalize_tags(task.tags + [name])


def untag(board: Board, task_id: int, name: str) -> None:
    task = board.get(task_id)
    name = name.strip().lower()
    if name not in task.tags:
        raise ValueError(f"task {task_id} has no tag {name}")
    task.tags = [t for t in task.tags if t != name]


def add_note(board: Board, task_id: int, text: str) -> None:
    board.get(task_id).notes.append(text)


def set_priority(board: Board, task_id: int, priority) -> None:
    board.get(task_id).priority = priority_value(priority)
