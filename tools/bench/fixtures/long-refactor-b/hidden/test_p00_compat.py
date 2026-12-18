"""tabular.core keeps its (result, error) API: these pass before and after the refactor."""

import pytest

from tabular import core
from tabular.cli import main

CSV = "name,age\nAnn,31\nBo,9\n"


def test_convert_ok():
    assert core.convert(CSV, "csv", "jsonl", ["sort:age"]) == ('{"name": "Bo", "age": "9"}\n{"name": "Ann", "age": "31"}\n', None)


@pytest.mark.parametrize("args,err", [(("a\n\"x\n", "csv", "kv"), "csv line 2: bad quoting"),
                                      ((CSV, "xml", "kv"), "unknown format xml"),
                                      ((CSV, "csv", "kv", ["sort:q"]), "sort: no column q"),
                                      ((CSV, "csv", "kv", ["zip"]), "unknown op zip"),
                                      ((CSV, "csv", "kv", (), {"age": ("bool", True)}),
                                       "schema: row 1: age: expected bool, got '31'; row 2: age: expected bool, got '9'")])
def test_convert_errors(args, err):
    assert core.convert(*args) == (None, err)


def test_readers_and_writers():
    t, err = core.read_kv("a = 1\n")
    assert err is None and core.write_tsv(t) == ("a\n1\n", None)
    assert core.read_jsonl("[1]\n") == (None, "jsonl line 1: expected an object")
    assert core.write_csv(core.Table(["a"], [["x\ny"]])) == (None, "csv: newline in value")


def test_schema_helpers():
    assert core.parse_schema("a:int?") == ({"a": ("int", False)}, None)
    assert core.parse_schema("a:date") == (None, "schema: unknown type date")
    assert core.check_schema(core.Table(["a"], [[""]]), {"a": ("int", True)}) == ["row 1: a: required"]
    assert core.FORMATS == ["csv", "jsonl", "kv", "tsv"]


def test_cli_convert(tmp_path, capsys):
    p = tmp_path / "in.csv"
    p.write_text(CSV, encoding="utf-8")
    assert main(["convert", "csv", "kv", str(p), "--op", "filter:name=Bo"]) == 0
    assert capsys.readouterr().out == "name = Bo\nage = 9\n"


def test_cli_formats(capsys):
    assert main(["formats"]) == 0
    assert capsys.readouterr().out == "csv\njsonl\nkv\ntsv\n"
