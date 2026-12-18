"""Read-only commands on a v1 file print the same before and after the migration work."""

from todo.cli import main


def run(argv, capsys):
    code = main(argv)
    cap = capsys.readouterr()
    return code, cap.out, cap.err


def test_list(v1_file, capsys):
    assert run(["--file", str(v1_file), "list"], capsys) == (
        0, "#1 [ ] Pay rent due:2024-03-01 +home +money !high\n#3 [ ] Read book !low\n", "")


def test_list_all(v1_file, capsys):
    out = run(["--file", str(v1_file), "list", "--all"], capsys)[1]
    assert out.splitlines()[1:] == ["#4 [x] Fix bike due:2024-02-01 +home", "#2 [x] File taxes due:2024-04-15 +money",
                                    "#3 [ ] Read book !low"]


def test_report(v1_file, capsys):
    assert run(["--file", str(v1_file), "report"], capsys)[1] == (
        "open: 2\ndone: 1\narchived: 1\ntag home: 2\ntag money: 2\n")


def test_export(v1_file, capsys):
    assert run(["--file", str(v1_file), "export"], capsys)[1].splitlines()[1] == "1,Pay rent,open,2024-03-01,home;money,high,2"


def test_read_only_commands_do_not_write(v1_file, capsys):
    before = v1_file.read_bytes()
    for cmd in (["list"], ["report"], ["export"]):
        run(["--file", str(v1_file)] + cmd, capsys)
    assert v1_file.read_bytes() == before


def test_errors(v1_file, capsys):
    assert run(["--file", str(v1_file), "archive", "1"], capsys) == (1, "", "error: task 1 is not done\n")
    assert run(["--file", str(v1_file), "done", "99"], capsys) == (1, "", "error: no task 99\n")


def test_add_then_list(tmp_path, capsys):
    f = str(tmp_path / "new.json")
    assert run(["--file", f, "add", "Walk", "--due", "2024-05-01", "--tag", "dog"], capsys) == (0, "added #1\n", "")
    assert run(["--file", f, "list"], capsys)[1] == "#1 [ ] Walk due:2024-05-01 +dog\n"
