"""Tasks and the board that holds them."""

from dataclasses import dataclass, field
from datetime import date, datetime

PRIORITIES = {"low": 1, "normal": 2, "high": 3}
STATUSES = ("open", "done", "archived")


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


def priority_value(p) -> int:
    """1, 2 or 3 from a name (`low`, `normal`, `high`) or the number itself."""
    if isinstance(p, str) and p in PRIORITIES:
        return PRIORITIES[p]
    if type(p) is int and p in PRIORITIES.values():
        return p
    raise ValueError(f"bad priority {p}")


def priority_name(n: int) -> str:
    for name, value in PRIORITIES.items():
        if value == n:
            return name
    raise ValueError(f"bad priority {n}")


def normalize_tags(tags) -> list[str]:
    """Lower-case, stripped, unique and sorted; empty tags are dropped."""
    return sorted({t.strip().lower() for t in tags if t.strip()})


@dataclass
class Task:
    id: int
    title: str
    status: str = "open"
    due: date | None = None
    tags: list[str] = field(default_factory=list)
    priority: int = 2
    notes: list[str] = field(default_factory=list)

    @property
    def is_open(self) -> bool:
        return self.status == "open"


@dataclass
class Board:
    tasks: dict[int, Task] = field(default_factory=dict)
    next_id: int = 1

    def get(self, task_id: int) -> Task:
        if task_id not in self.tasks:
            raise ValueError(f"no task {task_id}")
        return self.tasks[task_id]
