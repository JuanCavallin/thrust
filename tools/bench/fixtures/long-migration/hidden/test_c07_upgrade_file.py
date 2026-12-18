import json

import pytest

from todo.errors import MigrationError, StoreError
from todo.migrate import upgrade_file


def test_upgrade_with_backup(v1_file):
    original = v1_file.read_bytes()
    assert upgrade_file(v1_file) is True
    assert json.loads(v1_file.read_text(encoding="utf-8"))["version"] == 2
    assert (v1_file.parent / "todo.json.v1.bak").read_bytes() == original
    assert upgrade_file(v1_file) is False
    assert sorted(p.name for p in v1_file.parent.iterdir()) == ["todo.json", "todo.json.v1.bak"]


def test_upgrade_without_backup(v1_file):
    assert upgrade_file(v1_file, backup=False)
    assert [p.name for p in v1_file.parent.iterdir()] == ["todo.json"]


def test_failed_migration_leaves_the_file(tmp_path):
    p = tmp_path / "todo.json"
    text = '{"tasks": [{"id": 1, "title": "x", "priority": "urgent"}]}'
    p.write_text(text, encoding="utf-8")
    with pytest.raises(MigrationError):
        upgrade_file(p)
    assert p.read_text(encoding="utf-8") == text
    assert [q.name for q in tmp_path.iterdir()] == ["todo.json"]


def test_missing_and_bad_files(tmp_path):
    with pytest.raises(StoreError):
        upgrade_file(tmp_path / "none.json")
    (tmp_path / "bad.json").write_text("{nope", encoding="utf-8")
    with pytest.raises(StoreError):
        upgrade_file(tmp_path / "bad.json")
