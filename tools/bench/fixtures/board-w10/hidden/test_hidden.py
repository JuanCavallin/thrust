"""Hidden acceptance tests for the board-w10 benchmark: copied in after a run, never shown to it."""

import pytest

from algokit.divisors import gcd_all, lcm_all
from algokit.editdist import closest, distance
from algokit.flatten import flatten, unflatten
from algokit.numwords import to_words
from algokit.primes import is_prime, primes_upto
from algokit.ratio import simplify
from algokit.rotsearch import search_rotated
from algokit.runs import longest_run
from algokit.spiral import spiral
from algokit.toposort import toposort


@pytest.mark.parametrize("n,want", [(-5, []), (1, []), (2, [2]), (10, [2, 3, 5, 7]), (30, [2, 3, 5, 7, 11, 13, 17, 19, 23, 29])])
def test_primes_upto(n, want):
    assert primes_upto(n) == want


def test_is_prime():
    assert [n for n in range(-3, 40) if is_prime(n)] == primes_upto(40)
    assert is_prime(7919) is True
    assert is_prime(7917) is False


@pytest.mark.parametrize("nums,g,l", [([12, 18], 6, 36), ([4, 6, 8], 2, 24), ([7], 7, 7), ([-4, 6], 2, 12), ([0, 5], 5, 0), ([0, 0], 0, 0)])
def test_gcd_lcm(nums, g, l):
    assert gcd_all(nums) == g
    assert lcm_all(nums) == l


def test_gcd_lcm_empty():
    with pytest.raises(ValueError):
        gcd_all([])
    with pytest.raises(ValueError):
        lcm_all([])


@pytest.mark.parametrize("num,den,want", [(6, 8, "3/4"), (4, 2, "2"), (-1, 2, "-1/2"), (3, -6, "-1/2"), (-3, -6, "1/2"), (0, 7, "0"), (0, -7, "0"), (5, 1, "5")])
def test_simplify(num, den, want):
    assert simplify(num, den) == want


def test_simplify_zero_denominator():
    with pytest.raises(ValueError):
        simplify(1, 0)


@pytest.mark.parametrize(
    "a,x,want",
    [([4, 5, 6, 7, 0, 1, 2], 0, 4), ([4, 5, 6, 7, 0, 1, 2], 3, -1), ([4, 5, 6, 7, 0, 1, 2], 4, 0), ([4, 5, 6, 7, 0, 1, 2], 2, 6),
     ([1, 2, 3], 3, 2), ([], 1, -1), ([5], 5, 0), ([3, 1], 1, 1)],
)
def test_search_rotated(a, x, want):
    assert search_rotated(a, x) == want


@pytest.mark.parametrize("a,b,want", [("kitten", "sitting", 3), ("", "abc", 3), ("abc", "", 3), ("flaw", "lawn", 2), ("same", "same", 0)])
def test_distance(a, b, want):
    assert distance(a, b) == want


def test_closest():
    assert closest("appel", ["apple", "apply", "ape"]) == "apple"
    assert closest("cat", ["bat", "rat"]) == "bat"
    assert closest("x", []) is None


def test_flatten():
    assert flatten({"a": {"b": 1, "c": {"d": [2]}}, "e": 3}) == {"a.b": 1, "a.c.d": [2], "e": 3}
    assert flatten({"a": {}, "b": None}) == {"a": {}, "b": None}
    assert flatten({}) == {}


def test_unflatten():
    assert unflatten({"a.b": 1, "a.c.d": [2], "e": 3}) == {"a": {"b": 1, "c": {"d": [2]}}, "e": 3}
    nested = {"x": {"y": {"z": 1}, "w": {}}, "v": "s"}
    assert unflatten(flatten(nested)) == nested


@pytest.mark.parametrize("call", [lambda: flatten({"a.b": 1}), lambda: flatten({"a": {"": 1}}), lambda: unflatten({"a": 1, "a.b": 2}), lambda: unflatten({"a.b": 2, "a": 1})])
def test_flatten_errors(call):
    with pytest.raises(ValueError):
        call()


@pytest.mark.parametrize("nums,want", [([], (0, 0)), ([5], (0, 1)), ([1, 2, 3, 1, 2], (0, 3)), ([3, 2, 1], (0, 1)), ([5, 1, 2, 2, 3, 4, 5], (3, 4)), ([1, 2, 1, 2], (0, 2))])
def test_longest_run(nums, want):
    assert longest_run(nums) == want


@pytest.mark.parametrize(
    "m,want",
    [([[1, 2, 3], [4, 5, 6], [7, 8, 9]], [1, 2, 3, 6, 9, 8, 7, 4, 5]), ([[1, 2, 3, 4], [5, 6, 7, 8]], [1, 2, 3, 4, 8, 7, 6, 5]),
     ([[1], [2], [3]], [1, 2, 3]), ([[1, 2, 3]], [1, 2, 3]), ([], [])],
)
def test_spiral(m, want):
    assert spiral(m) == want


def test_spiral_ragged():
    with pytest.raises(ValueError):
        spiral([[1, 2], [3]])


def test_toposort():
    assert toposort({"b": ["a"], "c": ["a"], "d": ["c", "b"]}) == ["a", "b", "c", "d"]
    assert toposort({"x": [], "a": ["z"]}) == ["x", "z", "a"]
    assert toposort({}) == []


def test_toposort_cycle():
    with pytest.raises(ValueError):
        toposort({"a": ["b"], "b": ["a"]})
    with pytest.raises(ValueError):
        toposort({"a": ["a"]})


@pytest.mark.parametrize(
    "n,want",
    [(0, "zero"), (7, "seven"), (13, "thirteen"), (40, "forty"), (21, "twenty-one"), (100, "one hundred"), (305, "three hundred five"),
     (1000, "one thousand"), (12345, "twelve thousand three hundred forty-five"), (999999, "nine hundred ninety-nine thousand nine hundred ninety-nine")],
)
def test_to_words(n, want):
    assert to_words(n) == want


def test_to_words_range():
    for bad in (-1, 1_000_000):
        with pytest.raises(ValueError):
            to_words(bad)
