import pytest

from tabular.errors import RegistryError, UnknownFormatError, UnknownOpError
from tabular.registry import (format_names, get_format, get_op, op_names, register_format, register_op,
                              unregister_format, unregister_op)
from tabular.table import Table


def test_builtins():
    assert format_names() == ["csv", "jsonl", "kv", "tsv"]
    assert op_names() == ["filter", "limit", "rename", "select", "sort"]


def test_register_and_unregister_format():
    @register_format("pipe")
    class Pipe:
        def read(self, text):
            rows = [line.split("|") for line in text.splitlines()]
            return Table(rows[0], rows[1:])

        def write(self, table):
            return "".join("|".join(r) + "\n" for r in [table.columns] + table.rows)

    try:
        assert "pipe" in format_names()
        assert get_format("pipe").read("a|b\n1|2\n").rows == [["1", "2"]]
        with pytest.raises(RegistryError):
            register_format("pipe")(Pipe)
        with pytest.raises(RegistryError):
            register_format("csv")(Pipe)
    finally:
        unregister_format("pipe")
    assert "pipe" not in format_names()
    with pytest.raises(RegistryError):
        unregister_format("pipe")


def test_register_op():
    register_op("noop")(lambda table, arg: table)
    try:
        t = Table(["a"], [["1"]])
        assert get_op("noop")(t, "") is t
        with pytest.raises(RegistryError):
            register_op("sort")(lambda table, arg: table)
    finally:
        unregister_op("noop")


def test_unknown_names():
    with pytest.raises(UnknownFormatError) as e:
        get_format("xml")
    assert e.value.name == "xml"
    with pytest.raises(UnknownOpError):
        get_op("zip")
