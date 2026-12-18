from datetime import date

from todo.query import by_tag, open_tasks, overdue, sorted_tasks
from todo.store import board_from_dict


def test_queries(v1):
    b = board_from_dict(v1)
    assert [t.id for t in open_tasks(b)] == [1, 3]
    assert [t.id for t in by_tag(b, "money")] == [1]
    assert [t.id for t in by_tag(b, "home")] == [1, 4]
    assert [t.id for t in overdue(b, date(2024, 3, 2))] == [1]
    assert overdue(b, date(2024, 3, 1)) == []


def test_sorted(v1):
    b = board_from_dict(v1)
    assert [t.id for t in sorted_tasks(b.tasks.values())] == [1, 4, 2, 3]


def test_queries_on_a_v2_board():
    from todo.model import Board, Task

    b = Board({1: Task(1, "a", "archived", None, ["x"]), 2: Task(2, "b", "done", date(2024, 1, 1), ["x"]),
               3: Task(3, "c", "open", date(2024, 1, 1), ["x"], 1)}, 4)
    assert [t.id for t in open_tasks(b)] == [3]
    assert [t.id for t in by_tag(b, "x")] == [2, 3]
    assert [t.id for t in overdue(b, date(2024, 6, 1))] == [3]
