import json
from datetime import date

import pytest

from todo.errors import UnsupportedVersionError
from todo.migrate import migrate_v1_to_v2
from todo.model import Board, Task
from todo.store import board_from_dict, board_to_dict, load, save


def test_load_reads_v1(v1_file):
    board = load(v1_file)
    assert board.next_id == 5 and sorted(board.tasks) == [1, 2, 3, 4]
    assert board.tasks[1] == Task(1, "Pay rent", "open", date(2024, 3, 1), ["home", "money"], 3,
                                  ["call landlord", "ask about heating"])
    assert board.tasks[2].status == "archived"


def test_v1_and_v2_load_alike(v1):
    assert board_from_dict(v1) == board_from_dict(migrate_v1_to_v2(v1))


def test_save_writes_v2(v1_file):
    save(v1_file, load(v1_file))
    data = json.loads(v1_file.read_text(encoding="utf-8"))
    assert data["version"] == 2 and data["tasks"]["1"]["due"] == "2024-03-01"
    assert v1_file.read_text(encoding="utf-8") == json.dumps(data, indent=2, sort_keys=True) + "\n"
    assert board_to_dict(load(v1_file)) == data


def test_missing_file_is_empty(tmp_path):
    assert load(tmp_path / "none.json") == Board()


def test_future_version_refused(tmp_path):
    p = tmp_path / "todo.json"
    p.write_text('{"version": 3, "tasks": {}}', encoding="utf-8")
    with pytest.raises(UnsupportedVersionError):
        load(p)
