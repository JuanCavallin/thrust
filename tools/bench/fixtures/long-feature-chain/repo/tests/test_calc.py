import pytest

from calc import evaluate


def test_precedence():
    assert evaluate("1 + 2 * 3") == 7
    assert evaluate("(1 + 2) * 3") == 9


def test_division_by_zero():
    with pytest.raises(ValueError):
        evaluate("1 / 0")
