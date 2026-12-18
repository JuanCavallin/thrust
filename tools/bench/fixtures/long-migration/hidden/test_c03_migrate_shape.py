import copy

from todo.migrate import migrate_v1_to_v2


def test_shape(v1):
    v2 = migrate_v1_to_v2(v1)
    assert set(v2) == {"version", "next_id", "tasks"}
    assert v2["version"] == 2 and v2["next_id"] == 5
    assert list(v2["tasks"]) == ["1", "2", "3", "4"]
    assert set(v2["tasks"]["1"]) == {"title", "status", "due", "tags", "priority", "notes"}


def test_status(v1):
    tasks = migrate_v1_to_v2(v1)["tasks"]
    assert [tasks[k]["status"] for k in "1234"] == ["open", "archived", "open", "done"]


def test_input_is_not_mutated(v1):
    before = copy.deepcopy(v1)
    migrate_v1_to_v2(v1)
    assert v1 == before


def test_next_id_repaired():
    data = {"tasks": [{"id": 7, "title": "x"}]}
    assert migrate_v1_to_v2(data)["next_id"] == 8
    data = {"next_id": 2, "tasks": [{"id": 7, "title": "x"}]}
    assert migrate_v1_to_v2(data)["next_id"] == 8
    assert migrate_v1_to_v2({}) == {"version": 2, "next_id": 1, "tasks": {}}
