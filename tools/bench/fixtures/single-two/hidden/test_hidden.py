"""Hidden acceptance tests for the single-two benchmark: copied in after a run, never shown to it."""

import pytest

from inikit.dump import dump_ini
from inikit.parse import parse_ini

SAMPLE = """
; settings
[server]
host = example.org
port=8080
  # indented comment
[ paths ]
root =  /srv/www
empty =
eq = a=b
"""


def test_parse_sample():
    assert parse_ini(SAMPLE) == {
        "server": {"host": "example.org", "port": "8080"},
        "paths": {"root": "/srv/www", "empty": "", "eq": "a=b"},
    }


def test_parse_empty_and_comments_only():
    assert parse_ini("") == {}
    assert parse_ini("# a\n;b\n\n") == {}
    assert parse_ini("[only]\n") == {"only": {}}


def test_parse_crlf():
    assert parse_ini("[a]\r\nk = v\r\n") == {"a": {"k": "v"}}


@pytest.mark.parametrize(
    "text",
    ["k = v\n", "[a]\n[a]\n", "[]\n", "[a]\nk = 1\nk = 2\n", "[a]\n= v\n", "[a]\njust words\n", "[a\n"],
)
def test_parse_errors(text):
    with pytest.raises(ValueError):
        parse_ini(text)


def test_dump_format():
    data = {"server": {"host": "example.org", "port": "8080"}, "paths": {"root": "/srv/www", "empty": ""}}
    assert dump_ini(data) == "[server]\nhost = example.org\nport = 8080\n\n[paths]\nroot = /srv/www\nempty = \n"


def test_dump_edges():
    assert dump_ini({}) == ""
    assert dump_ini({"a": {}}) == "[a]\n"


def test_round_trip():
    data = {"one": {"x": "1", "eq": "a=b", "sp": "two words"}, "two words": {}, "three": {"k": ""}}
    assert parse_ini(dump_ini(data)) == data
    assert dump_ini(parse_ini(SAMPLE)) == dump_ini(parse_ini(dump_ini(parse_ini(SAMPLE))))


@pytest.mark.parametrize(
    "data",
    [{"": {}}, {"a]": {}}, {" a": {}}, {"a": {"": "v"}}, {"a": {"k=": "v"}}, {"a": {"k ": "v"}}, {"a": {"#k": "v"}},
     {"a": {"k": " v"}}, {"a": {"k": "v\nw"}}],
)
def test_dump_errors(data):
    with pytest.raises(ValueError):
        dump_ini(data)
