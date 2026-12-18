"""Tasks and the board that holds them."""

from dataclasses import dataclass, field
from datetime import date, datetime

PRIORITIES = ("low", "normal", "high")


def parse_due(text: str | None) -> date | None:
    """A due date from `YYYY-MM-DD` or the legacy `MM/DD/YYYY`; None stays None."""
    if text is None:
        return None
    for fmt in ("%Y-%m-%d", "%m/%d/%Y"):
        try:
            return datetime.strptime(text, fmt).date()
        except ValueError:
            pass
    raise ValueError(f"bad due date {text!r}")


@dataclass
class Task:
    id: int
    title: str
    done: bool = False
    due: str | None = None
    tags: str = ""
    priority: str = "normal"
    notes: str = ""

    def tag_list(self) -> list[str]:
        return [t for t in self.tags.split(",") if t]

    def due_date(self) -> date | None:
        return parse_due(self.due)


@dataclass
class Board:
    tasks: list[Task] = field(default_factory=list)
    next_id: int = 1
    archived: list[int] = field(default_factory=list)

    def get(self, task_id: int) -> Task:
        for t in self.tasks:
            if t.id == task_id:
                return t
        raise ValueError(f"no task {task_id}")

    def is_archived(self, task: Task) -> bool:
        return task.id in self.archived
