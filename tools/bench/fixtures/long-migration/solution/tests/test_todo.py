import json
from datetime import date

from todo import service
from todo.migrate import upgrade_file
from todo.model import Board
from todo.query import overdue, sorted_tasks
from todo.store import load, save


def test_add_and_save_round_trip(tmp_path):
    board = Board()
    service.add(board, "Pay rent", due="03/01/2024", tags=["Home"], priority="high")
    service.add(board, "Read")
    path = tmp_path / "todo.json"
    save(path, board)
    assert load(path) == board
    assert json.loads(path.read_text())["version"] == 2


def test_overdue_and_sort():
    board = Board()
    a = service.add(board, "a", due="2024-01-05")
    b = service.add(board, "b", priority="high")
    assert overdue(board, date(2024, 2, 1)) == [a]
    assert sorted_tasks(board.tasks.values()) == [b, a]


def test_upgrade_file(tmp_path):
    path = tmp_path / "todo.json"
    path.write_text(json.dumps({"next_id": 2, "tasks": [{"id": 1, "title": "x", "tags": "B,a"}]}))
    assert upgrade_file(path)
    assert json.loads(path.read_text())["tasks"]["1"]["tags"] == ["a", "b"]
    assert not upgrade_file(path)
