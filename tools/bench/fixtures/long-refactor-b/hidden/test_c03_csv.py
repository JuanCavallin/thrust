import pytest

from tabular.errors import ParseError, WriteError
from tabular.registry import get_format
from tabular.table import Table

csv = get_format("csv")


def test_read_and_write():
    t = csv.read('a,b\n1,"x,""y"""\n\n2,\n')
    assert t.columns == ["a", "b"] and t.rows == [["1", 'x,"y"'], ["2", ""]]
    assert csv.write(t) == 'a,b\n1,"x,""y"""\n2,\n'


@pytest.mark.parametrize("text,line,msg", [('a,b\n1,"x\n', 2, "bad quoting"), ("a,b\n1\n", 2, "expected 2 fields, got 1"),
                                           ("a,a\n", 1, "duplicate column"), ('a\n\n"x"y\n', 3, "bad quoting"),
                                           ("", None, "empty input")])
def test_parse_errors(text, line, msg):
    with pytest.raises(ParseError) as e:
        csv.read(text)
    assert (e.value.format, e.value.line, e.value.message) == ("csv", line, msg)


def test_write_error():
    with pytest.raises(WriteError):
        csv.write(Table(["a"], [["x\ny"]]))
