import pytest

from tabular.errors import ParseError, WriteError
from tabular.registry import get_format
from tabular.table import Table

kv = get_format("kv")


def test_read_and_write():
    t = kv.read("# people\nname = Ann\nage = 31\n\n\nname = Bo\n")
    assert t.columns == ["name", "age"] and t.rows == [["Ann", "31"], ["Bo", ""]]
    assert kv.write(t) == "name = Ann\nage = 31\n\nname = Bo\nage = \n"


@pytest.mark.parametrize("text,line,msg", [("a = 1\nnope\n", 2, "expected key = value"), ("a = 1\na = 2\n", 2, "duplicate key a"),
                                           ("= 1\n", 1, "expected key = value"), ("# only\n", None, "empty input")])
def test_parse_errors(text, line, msg):
    with pytest.raises(ParseError) as e:
        kv.read(text)
    assert (e.value.format, e.value.line, e.value.message) == ("kv", line, msg)


def test_write_error():
    with pytest.raises(WriteError) as e:
        kv.write(Table(["a"], [["x\ny"]]))
    assert str(e.value) == "kv: newline in value"
