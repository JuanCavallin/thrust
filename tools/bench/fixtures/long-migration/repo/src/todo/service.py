"""Changes to a board. Every error is a ValueError."""

from todo.model import PRIORITIES, Board, Task, parse_due


def add(board: Board, title: str, due: str | None = None, tags: list[str] = (), priority: str = "normal") -> Task:
    if not title.strip():
        raise ValueError("a task needs a title")
    if priority not in PRIORITIES:
        raise ValueError(f"bad priority {priority}")
    if due is not None:
        due = parse_due(due).isoformat()
    task = Task(board.next_id, title.strip(), due=due, tags=",".join(tags), priority=priority)
    board.tasks.append(task)
    board.next_id += 1
    return task


def complete(board: Board, task_id: int) -> None:
    board.get(task_id).done = True


def reopen(board: Board, task_id: int) -> None:
    task = board.get(task_id)
    if board.is_archived(task):
        raise ValueError(f"task {task_id} is archived")
    task.done = False


def archive(board: Board, task_id: int) -> None:
    task = board.get(task_id)
    if not task.done:
        raise ValueError(f"task {task_id} is not done")
    if task_id not in board.archived:
        board.archived.append(task_id)


def tag(board: Board, task_id: int, name: str) -> None:
    task = board.get(task_id)
    if "," in name or not name.strip():
        raise ValueError(f"bad tag {name!r}")
    if name not in task.tag_list():
        task.tags = ",".join(task.tag_list() + [name])


def untag(board: Board, task_id: int, name: str) -> None:
    task = board.get(task_id)
    if name not in task.tag_list():
        raise ValueError(f"task {task_id} has no tag {name}")
    task.tags = ",".join(t for t in task.tag_list() if t != name)


def add_note(board: Board, task_id: int, text: str) -> None:
    task = board.get(task_id)
    task.notes = f"{task.notes}\n{text}" if task.notes else text


def set_priority(board: Board, task_id: int, priority: str) -> None:
    if priority not in PRIORITIES:
        raise ValueError(f"bad priority {priority}")
    board.get(task_id).priority = priority
