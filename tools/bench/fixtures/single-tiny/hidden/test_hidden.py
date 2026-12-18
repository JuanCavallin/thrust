"""Hidden acceptance tests for the single-tiny benchmark: copied in after a run, never shown to it."""

import pytest

from tinykit.chunk import chunk
from tinykit.clamp import clamp
from tinykit.initials import initials
from tinykit.palindrome import is_palindrome
from tinykit.vowels import count_vowels


def test_clamp():
    assert clamp(5, 0, 10) == 5
    assert clamp(-3, 0, 10) == 0
    assert clamp(42, 0, 10) == 10
    assert clamp(2.5, 2.5, 2.5) == 2.5


def test_clamp_error():
    with pytest.raises(ValueError):
        clamp(1, 5, 4)


@pytest.mark.parametrize("s,want", [("A man, a plan, a canal: Panama", True), ("", True), ("ab", False), ("No 'x' in Nixon", True), ("12a21", True)])
def test_is_palindrome(s, want):
    assert is_palindrome(s) is want


@pytest.mark.parametrize("s,want", [("Hello World", 3), ("", 0), ("rhythm", 0), ("AEIOUaeiou", 10)])
def test_count_vowels(s, want):
    assert count_vowels(s) == want


def test_chunk():
    assert chunk([1, 2, 3, 4, 5], 2) == [[1, 2], [3, 4], [5]]
    assert chunk([1, 2, 3], 3) == [[1, 2, 3]]
    assert chunk([], 4) == []
    with pytest.raises(ValueError):
        chunk([1], 0)


@pytest.mark.parametrize("name,want", [("ada lovelace", "AL"), ("  Grace   Brewster Hopper ", "GBH"), ("", "")])
def test_initials(name, want):
    assert initials(name) == want
