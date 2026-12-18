import pytest

from tabular.errors import ParseError
from tabular.registry import get_format
from tabular.table import Table

tsv = get_format("tsv")


def test_escapes_round_trip():
    t = Table(["a", "b"], [["x\ty", "back\\slash\nnew"]])
    text = tsv.write(t)
    assert text == "a\tb\nx\\ty\tback\\\\slash\\nnew\n"
    assert tsv.read(text) == t


@pytest.mark.parametrize("text,line,msg", [("a\tb\n1\n", 2, "expected 2 fields, got 1"), ("a\nx\\q\n", 2, "bad escape"),
                                           ("a\nx\\\n", 2, "bad escape"), ("a\ta\n", 1, "duplicate column"),
                                           ("\n\n", None, "empty input")])
def test_parse_errors(text, line, msg):
    with pytest.raises(ParseError) as e:
        tsv.read(text)
    assert (e.value.format, e.value.line, e.value.message) == ("tsv", line, msg)
