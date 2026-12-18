import pytest

from todo.errors import MigrationError
from todo.migrate import migrate_v1_to_v2


@pytest.mark.parametrize("data,task_id,text", [
    ({"tasks": [{"id": 1, "title": "x", "priority": "urgent"}]}, 1, "task 1: bad priority 'urgent'"),
    ({"tasks": [{"id": 2, "title": "x", "due": "31/12/2024"}]}, 2, "task 2: bad due date '31/12/2024'"),
    ({"tasks": [{"id": 3, "title": "x"}, {"id": 3, "title": "y"}]}, 3, "task 3: duplicate id"),
    ({"tasks": [{"id": 4, "title": "  "}]}, 4, "task 4: missing title"),
    ({"tasks": [{"id": "5", "title": "x"}]}, "5", "task 5: bad id"),
    ({"archived": [6], "tasks": [{"id": 6, "title": "x"}]}, 6, "task 6: archived but not done"),
    ({"archived": [9], "tasks": []}, 9, "task 9: archived but missing"),
])
def test_errors(data, task_id, text):
    with pytest.raises(MigrationError) as e:
        migrate_v1_to_v2(data)
    assert e.value.task_id == task_id and str(e.value) == text


def test_v2_is_not_migrated_again():
    with pytest.raises(MigrationError):
        migrate_v1_to_v2({"version": 2, "tasks": {}})
