from datetime import date

import pytest

from todo import service
from todo.model import Board


def test_add():
    b = Board()
    t = service.add(b, " Pay rent ", due="03/01/2024", tags=["Home", "money", "home"], priority="high")
    assert (t.id, t.title, t.due, t.tags, t.priority, t.status) == (1, "Pay rent", date(2024, 3, 1), ["home", "money"], 3, "open")
    assert b.tasks == {1: t} and b.next_id == 2
    assert service.add(b, "x", priority=1).priority == 1
    with pytest.raises(ValueError):
        service.add(b, "x", priority="urgent")


def test_lifecycle():
    b = Board()
    service.add(b, "x")
    with pytest.raises(ValueError):
        service.archive(b, 1)
    service.complete(b, 1)
    assert b.tasks[1].status == "done"
    service.archive(b, 1)
    assert b.tasks[1].status == "archived"
    service.complete(b, 1)
    assert b.tasks[1].status == "archived"
    with pytest.raises(ValueError):
        service.reopen(b, 1)


def test_tags_notes_priority():
    b = Board()
    service.add(b, "x", tags=["b"])
    service.tag(b, 1, "A")
    assert b.tasks[1].tags == ["a", "b"]
    service.untag(b, 1, "B")
    assert b.tasks[1].tags == ["a"]
    with pytest.raises(ValueError):
        service.untag(b, 1, "zzz")
    service.add_note(b, 1, "one")
    service.add_note(b, 1, "two")
    assert b.tasks[1].notes == ["one", "two"]
    service.set_priority(b, 1, "low")
    assert b.tasks[1].priority == 1
