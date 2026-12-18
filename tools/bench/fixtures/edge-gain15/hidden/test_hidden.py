"""Hidden acceptance tests for edge-gain15: copied in after a run, never shown to it."""

import math

import pytest

from stats.center import mean, median
from stats.hist import histogram
from stats.rank import percentile
from stats.spread import stdev, variance
from stats.summary import summarize


def test_mean_and_median():
    assert mean([1, 2, 3, 4]) == 2.5
    assert median([3, 1, 2]) == 2.0
    assert median([4, 1, 3, 2]) == 2.5
    assert isinstance(median([5]), float)


@pytest.mark.parametrize("fn", [mean, median])
def test_center_empty(fn):
    with pytest.raises(ValueError):
        fn([])


def test_variance_and_stdev_are_sample():
    xs = [2, 4, 4, 4, 5, 5, 7, 9]
    assert variance(xs) == pytest.approx(32 / 7)
    assert stdev(xs) == pytest.approx(math.sqrt(32 / 7))


@pytest.mark.parametrize("xs", [[], [1]])
def test_variance_needs_two(xs):
    with pytest.raises(ValueError):
        variance(xs)


@pytest.mark.parametrize("p,want", [(0, 10), (100, 40), (50, 25), (25, 17.5), (90, 37)])
def test_percentile_interpolates(p, want):
    assert percentile([40, 10, 30, 20], p) == pytest.approx(want)


@pytest.mark.parametrize("xs,p", [([], 50), ([1], -1), ([1], 100.5)])
def test_percentile_errors(xs, p):
    with pytest.raises(ValueError):
        percentile(xs, p)


def test_histogram_equal_width_max_in_last_bin():
    assert histogram([0, 1, 2, 3, 4, 5, 6, 7, 8], 4) == [2, 2, 2, 3]
    assert histogram([1, 1, 1], 3) == [3, 0, 0]
    assert histogram([], 2) == [0, 0]


def test_histogram_bins_error():
    with pytest.raises(ValueError):
        histogram([1], 0)


def test_summarize():
    s = summarize([2, 4, 4, 4, 5, 5, 7, 9])
    assert s == {
        "n": 8,
        "mean": 5.0,
        "median": 4.5,
        "stdev": pytest.approx(math.sqrt(32 / 7)),
        "p90": pytest.approx(7.6),
        "min": 2,
        "max": 9,
        "histogram": [1, 5, 1, 1],
    }


def test_summarize_bins_and_errors():
    assert summarize([0, 10], bins=2)["histogram"] == [1, 1]
    with pytest.raises(ValueError):
        summarize([1])
