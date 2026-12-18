from datetime import date

from todo import service
from todo.model import Board
from todo.query import overdue, sorted_tasks
from todo.store import load, save


def test_add_and_save_round_trip(tmp_path):
    board = Board()
    service.add(board, "Pay rent", due="03/01/2024", tags=["home"], priority="high")
    service.add(board, "Read")
    path = tmp_path / "todo.json"
    save(path, board)
    assert load(path) == board


def test_overdue_and_sort():
    board = Board()
    a = service.add(board, "a", due="2024-01-05")
    b = service.add(board, "b", priority="high")
    assert overdue(board, date(2024, 2, 1)) == [a]
    assert sorted_tasks(board.tasks) == [b, a]
