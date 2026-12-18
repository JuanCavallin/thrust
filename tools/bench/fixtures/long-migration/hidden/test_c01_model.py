from datetime import date

import pytest

from todo.model import PRIORITIES, STATUSES, Board, Task, normalize_tags, priority_name, priority_value


def test_task_fields():
    t = Task(1, "x")
    assert (t.status, t.due, t.tags, t.priority, t.notes) == ("open", None, [], 2, [])
    assert t.is_open and not Task(2, "y", status="done").is_open
    assert Task(3, "z", due=date(2024, 1, 2)).due == date(2024, 1, 2)


def test_priorities_and_statuses():
    assert PRIORITIES == {"low": 1, "normal": 2, "high": 3}
    assert STATUSES == ("open", "done", "archived")
    assert [priority_value(p) for p in ("low", "normal", "high", 1, 3)] == [1, 2, 3, 1, 3]
    assert priority_name(3) == "high"
    for bad in ("urgent", 0, 4, "3", True):
        with pytest.raises(ValueError):
            priority_value(bad)


def test_normalize_tags():
    assert normalize_tags(["Home", " money ", "", "home"]) == ["home", "money"]


def test_board_is_keyed_by_id():
    b = Board()
    assert b.tasks == {} and b.next_id == 1
    b.tasks[7] = Task(7, "x")
    assert b.get(7).title == "x"
    with pytest.raises(ValueError):
        b.get(8)
