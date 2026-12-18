from todo.export import to_csv
from todo.report import line, summary
from todo.store import board_from_dict


def test_lines(v1):
    b = board_from_dict(v1)
    assert line(b.tasks[1]) == "#1 [ ] Pay rent due:2024-03-01 +home +money !high"
    assert line(b.tasks[2]) == "#2 [x] File taxes due:2024-04-15 +money"
    assert line(b.tasks[3]) == "#3 [ ] Read book !low"


def test_summary(v1):
    b = board_from_dict(v1)
    assert summary(b) == "open: 2\ndone: 1\narchived: 1\ntag home: 2\ntag money: 2\n"


def test_export(v1):
    assert to_csv(board_from_dict(v1)) == (
        "id,title,status,due,tags,priority,notes\n"
        "1,Pay rent,open,2024-03-01,home;money,high,2\n"
        "2,File taxes,archived,2024-04-15,money,normal,0\n"
        "3,Read book,open,,,low,0\n"
        "4,Fix bike,done,2024-02-01,home,normal,1\n"
    )
