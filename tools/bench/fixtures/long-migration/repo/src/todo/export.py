"""CSV export."""

import csv
import io

from todo.model import Board
from todo.query import status


def to_csv(board: Board) -> str:
    buf = io.StringIO()
    w = csv.writer(buf, lineterminator="\n")
    w.writerow(["id", "title", "status", "due", "tags", "priority", "notes"])
    for t in sorted(board.tasks, key=lambda t: t.id):
        due = t.due_date()
        w.writerow([t.id, t.title, status(board, t), due.isoformat() if due else "", ";".join(t.tag_list()),
                    t.priority, len([n for n in t.notes.split("\n") if n])])
    return buf.getvalue()
