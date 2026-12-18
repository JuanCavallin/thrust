"""CSV export."""

import csv
import io

from todo.model import Board, priority_name


def to_csv(board: Board) -> str:
    buf = io.StringIO()
    w = csv.writer(buf, lineterminator="\n")
    w.writerow(["id", "title", "status", "due", "tags", "priority", "notes"])
    for t in sorted(board.tasks.values(), key=lambda t: t.id):
        w.writerow([t.id, t.title, t.status, t.due.isoformat() if t.due else "", ";".join(t.tags),
                    priority_name(t.priority), len(t.notes)])
    return buf.getvalue()
