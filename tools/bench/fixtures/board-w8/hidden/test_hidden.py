"""Hidden acceptance tests for the board-w8 benchmark: copied in after a run, never shown to it."""

import pytest

from parsekit.anagrams import group_anagrams
from parsekit.brackets import first_unbalanced, is_balanced
from parsekit.color import parse_hex, to_hex
from parsekit.intervals import merge_intervals
from parsekit.query import parse_query
from parsekit.sizeparse import parse_size
from parsekit.versions import compare_versions
from parsekit.vigenere import vigenere


@pytest.mark.parametrize("s,want", [("#fff", (255, 255, 255)), ("#0A0", (0, 170, 0)), ("#1e90FF", (30, 144, 255)), ("#000000", (0, 0, 0))])
def test_parse_hex(s, want):
    assert parse_hex(s) == want


@pytest.mark.parametrize("s", ["fff", "#ffff", "#ggg", "#12345", " #fff", "#fff ", ""])
def test_parse_hex_errors(s):
    with pytest.raises(ValueError):
        parse_hex(s)


def test_to_hex():
    assert to_hex(30, 144, 255) == "#1e90ff"
    assert to_hex(0, 0, 0) == "#000000"
    for bad in [(256, 0, 0), (0, -1, 0)]:
        with pytest.raises(ValueError):
            to_hex(*bad)


@pytest.mark.parametrize(
    "s,want",
    [
        ("?a=1&b=2&a=3", {"a": ["1", "3"], "b": ["2"]}),
        ("q=hello+world&x=%2F%26", {"q": ["hello world"], "x": ["/&"]}),
        ("flag&k=", {"flag": [""], "k": [""]}),
        ("a=b=c", {"a": ["b=c"]}),
        ("&&a=1&", {"a": ["1"]}),
        ("", {}),
        ("?", {}),
    ],
)
def test_parse_query(s, want):
    assert parse_query(s) == want


@pytest.mark.parametrize(
    "a,b,want",
    [("1.2.3", "1.2.3", 0), ("1.0", "1", 0), ("1.10", "1.9", 1), ("1.2", "1.2.1", -1), ("2", "10", -1), ("0.0.0", "0", 0), ("01.2", "1.2", 0)],
)
def test_compare_versions(a, b, want):
    assert compare_versions(a, b) == want


@pytest.mark.parametrize("a,b", [("", "1"), ("1..2", "1"), ("1.a", "1"), ("1", "1.-2"), ("1. 2", "1")])
def test_compare_versions_errors(a, b):
    with pytest.raises(ValueError):
        compare_versions(a, b)


@pytest.mark.parametrize(
    "given,want",
    [
        ([(1, 3), (2, 6), (8, 10), (15, 18)], [(1, 6), (8, 10), (15, 18)]),
        ([(5, 7), (1, 5)], [(1, 7)]),
        ([(1, 10), (2, 3)], [(1, 10)]),
        ([(4, 4), (6, 6)], [(4, 4), (6, 6)]),
        ([], []),
    ],
)
def test_merge_intervals(given, want):
    assert merge_intervals(given) == want


def test_merge_intervals_error():
    with pytest.raises(ValueError):
        merge_intervals([(1, 2), (5, 3)])


@pytest.mark.parametrize("s,want", [("0", 0), ("512", 512), ("10B", 10), ("1k", 1024), ("2KB", 2048), ("3mb", 3 * 1024**2), ("1G", 1024**3)])
def test_parse_size(s, want):
    assert parse_size(s) == want


@pytest.mark.parametrize("s", ["", "KB", "1 KB", "1.5K", "1TB", "-1", "1KiB", "1BB"])
def test_parse_size_errors(s):
    with pytest.raises(ValueError):
        parse_size(s)


def test_group_anagrams():
    words = ["listen", "Silent", "enlist", "google", "gooegl", "cat", "act", "tac!", "dog"]
    assert group_anagrams(words) == [["listen", "Silent", "enlist"], ["google", "gooegl"], ["cat", "act", "tac!"], ["dog"]]


def test_group_anagrams_edges():
    assert group_anagrams([]) == []
    assert group_anagrams(["", "!!", "a"]) == [["", "!!"], ["a"]]


@pytest.mark.parametrize(
    "s,want",
    [("", -1), ("a(b[c]{d})e", -1), ("(]", 1), ("(()", 0), ("())", 2), ("x{[}]", 3), ("((", 0), ("ab)", 2)],
)
def test_first_unbalanced(s, want):
    assert first_unbalanced(s) == want


def test_is_balanced():
    assert is_balanced("{[()()]}") is True
    assert is_balanced("no brackets") is True
    assert is_balanced("([)]") is False


@pytest.mark.parametrize(
    "text,key,want",
    [("attack at dawn", "LEMON", "lxfopv ef rnhr"), ("Hello, World!", "key", "Rijvs, Uyvjn!"), ("zzz", "b", "aaa"), ("", "abc", "")],
)
def test_vigenere(text, key, want):
    assert vigenere(text, key) == want
    assert vigenere(want, key, decrypt=True) == text


@pytest.mark.parametrize("key", ["", "ab1", "a b", "ké"])
def test_vigenere_bad_key(key):
    with pytest.raises(ValueError):
        vigenere("text", key)
