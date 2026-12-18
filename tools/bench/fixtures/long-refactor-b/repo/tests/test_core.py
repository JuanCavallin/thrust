from tabular.core import apply_op, convert, read_csv


def test_csv_to_jsonl():
    out, err = convert("a,b\n1,x\n", "csv", "jsonl")
    assert err is None
    assert out == '{"a": "1", "b": "x"}\n'


def test_bad_csv_is_an_error():
    table, err = read_csv('a,b\n1,"x\n')
    assert table is None and err == "csv line 2: bad quoting"


def test_sort_numeric():
    table, _ = read_csv("n\n10\n9\n")
    table, err = apply_op(table, "sort:n")
    assert err is None and table.column("n") == ["9", "10"]
