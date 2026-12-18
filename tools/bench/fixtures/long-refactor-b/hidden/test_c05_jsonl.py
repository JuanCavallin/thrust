import pytest

from tabular.errors import ParseError
from tabular.registry import get_format

jsonl = get_format("jsonl")


def test_read_scalars_and_missing_keys():
    t = jsonl.read('{"a": 1, "b": true}\n\n{"c": null, "a": "x"}\n')
    assert t.columns == ["a", "b", "c"]
    assert t.rows == [["1", "true", ""], ["x", "", ""]]
    assert jsonl.write(t) == '{"a": "1", "b": "true", "c": ""}\n{"a": "x", "b": "", "c": ""}\n'


@pytest.mark.parametrize("text,line,msg", [("{bad\n", 1, "invalid JSON"), ('{"a":1}\n[1]\n', 2, "expected an object"),
                                           ('{"a": {"b": 1}}\n', 1, "nested value in a"), ("  \n", None, "empty input")])
def test_parse_errors(text, line, msg):
    with pytest.raises(ParseError) as e:
        jsonl.read(text)
    assert (e.value.format, e.value.line, e.value.message) == ("jsonl", line, msg)
