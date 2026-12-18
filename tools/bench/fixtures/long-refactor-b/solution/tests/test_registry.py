import pytest

from tabular.convert import convert
from tabular.errors import ParseError, UnknownFormatError
from tabular.registry import format_names


def test_builtins_registered():
    assert format_names() == ["csv", "jsonl", "kv", "tsv"]


def test_typed_errors():
    with pytest.raises(ParseError) as e:
        convert("a\n\"x\n", "csv", "kv")
    assert e.value.line == 2
    with pytest.raises(UnknownFormatError):
        convert("a\n", "csv", "xml")
