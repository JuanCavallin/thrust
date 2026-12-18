import copy
import json

import pytest

V1 = {
    "next_id": 5,
    "archived": [2],
    "tasks": [
        {"id": 1, "title": "Pay rent", "done": False, "due": "03/01/2024", "tags": "home,money",
         "priority": "high", "notes": "call landlord\n\nask about heating"},
        {"id": 2, "title": "File taxes", "done": True, "due": "2024-04-15", "tags": "money",
         "priority": "normal", "notes": ""},
        {"id": 3, "title": "Read book", "done": False, "due": None, "tags": "", "priority": "low", "notes": ""},
        {"id": 4, "title": "Fix bike", "done": True, "due": "2024-02-01", "tags": "home", "priority": "normal",
         "notes": "chain"},
    ],
}


@pytest.fixture
def v1():
    return copy.deepcopy(V1)


@pytest.fixture
def v1_file(tmp_path):
    p = tmp_path / "todo.json"
    p.write_text(json.dumps(V1, indent=2) + "\n", encoding="utf-8")
    return p
