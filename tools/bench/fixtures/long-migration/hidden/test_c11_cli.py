import json

from todo.cli import main


def test_migrate_command(v1_file, capsys):
    assert main(["--file", str(v1_file), "migrate"]) == 0
    assert capsys.readouterr().out == "migrated to v2\n"
    assert (v1_file.parent / "todo.json.v1.bak").exists()
    assert main(["--file", str(v1_file), "migrate", "--no-backup"]) == 0
    assert capsys.readouterr().out == "already v2\n"


def test_writes_upgrade_the_file(v1_file, capsys):
    assert main(["--file", str(v1_file), "tag", "3", "Books"]) == 0
    data = json.loads(v1_file.read_text(encoding="utf-8"))
    assert data["version"] == 2 and data["tasks"]["3"]["tags"] == ["books"]
    assert main(["--file", str(v1_file), "list", "--tag", "books"]) == 0
    assert capsys.readouterr().out == "#3 [ ] Read book +books !low\n"


def test_unsupported_version(tmp_path, capsys):
    p = tmp_path / "todo.json"
    p.write_text('{"version": 9}', encoding="utf-8")
    assert main(["--file", str(p), "list"]) == 1
    assert capsys.readouterr().err == "error: unsupported version 9\n"
