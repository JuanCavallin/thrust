from todo.migrate import migrate_v1_to_v2


def test_fields(v1):
    t = migrate_v1_to_v2(v1)["tasks"]
    assert t["1"] == {"title": "Pay rent", "status": "open", "due": "2024-03-01", "tags": ["home", "money"],
                      "priority": 3, "notes": ["call landlord", "ask about heating"]}
    assert t["3"] == {"title": "Read book", "status": "open", "due": None, "tags": [], "priority": 1, "notes": []}
    assert t["4"]["notes"] == ["chain"] and t["4"]["priority"] == 2


def test_defaults_and_tag_cleanup():
    t = migrate_v1_to_v2({"tasks": [{"id": 1, "title": "x", "tags": " B,a,,b "}]})["tasks"]["1"]
    assert t == {"title": "x", "status": "open", "due": None, "tags": ["a", "b"], "priority": 2, "notes": []}
