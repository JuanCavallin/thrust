"""Hidden acceptance tests for edge-cp70: copied in after a run, never shown to it."""

import pytest

from cfg.coerce import to_bool, to_list
from cfg.dump import dumps
from cfg.interp import load, resolve
from cfg.lines import split_lines
from cfg.parse import parse

TEXT = """
# comment
[server]
host = example.org
port=8080
url = http://${host}:${port}/

; another comment
[client]
target = ${server.url}api
"""


def test_split_lines_numbers_and_skips():
    assert split_lines("a\n\n  # c\n ; d\n  b = 1  \n") == [(1, "a"), (5, "b = 1")]


def test_parse_sections_and_keys():
    data = parse(TEXT)
    assert data == {
        "server": {"host": "example.org", "port": "8080", "url": "http://${host}:${port}/"},
        "client": {"target": "${server.url}api"},
    }
    assert list(data) == ["server", "client"]


def test_parse_value_keeps_later_equals():
    assert parse("[a]\nk = x=y\n") == {"a": {"k": "x=y"}}


@pytest.mark.parametrize(
    "text,line",
    [
        ("k = 1\n", 1),
        ("[a]\nk = 1\nk = 2\n", 3),
        ("[a]\n\njunk\n", 3),
        ("[a]\n[a]\n", 2),
        ("[ ]\n", 1),
        ("[a]\n= 1\n", 2),
    ],
)
def test_parse_errors_name_the_line(text, line):
    with pytest.raises(ValueError, match=rf"^line {line}:"):
        parse(text)


def test_resolve_local_and_cross_section():
    data = load(TEXT)
    assert data["server"]["url"] == "http://example.org:8080/"
    assert data["client"]["target"] == "http://example.org:8080/api"


def test_resolve_does_not_mutate():
    data = {"a": {"x": "1", "y": "${x}${x}"}}
    assert resolve(data) == {"a": {"x": "1", "y": "11"}}
    assert data["a"]["y"] == "${x}${x}"


@pytest.mark.parametrize(
    "data",
    [
        {"a": {"x": "${nope}"}},
        {"a": {"x": "${b.y}"}},
        {"a": {"x": "${y}", "y": "${x}"}},
        {"a": {"x": "${x}"}},
    ],
)
def test_resolve_errors(data):
    with pytest.raises(ValueError):
        resolve(data)


@pytest.mark.parametrize("s,want", [("true", True), (" Yes ", True), ("ON", True), ("1", True),
                                    ("false", False), ("no", False), ("Off", False), ("0", False)])
def test_to_bool(s, want):
    assert to_bool(s) is want


@pytest.mark.parametrize("s", ["", "maybe", "2"])
def test_to_bool_errors(s):
    with pytest.raises(ValueError):
        to_bool(s)


def test_to_list():
    assert to_list(" a, b ,,c ") == ["a", "b", "c"]
    assert to_list("") == []


def test_dumps():
    assert dumps({"a": {"x": "1", "y": "two"}, "b": {}}) == "[a]\nx = 1\ny = two\n\n[b]\n"
    assert dumps({}) == ""


def test_dumps_round_trip():
    data = {"s": {"k": "v w", "n": "3"}, "t": {"u": "x=y"}}
    assert parse(dumps(data)) == data
