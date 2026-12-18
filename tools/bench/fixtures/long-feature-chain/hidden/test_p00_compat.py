"""The old single-expression API keeps working."""

import pytest

from calc import evaluate


@pytest.mark.parametrize("src,want", [("1 + 2 * 3", 7), ("(1 + 2) * 3", 9), ("7 - 2 - 1", 4), ("-3 + 5", 2), ("8 / 2", 4.0),
                                      ("1.5 * 2", 3.0), ("--4", 4)])
def test_values(src, want):
    got = evaluate(src)
    assert got == want and type(got) is type(want)


@pytest.mark.parametrize("src", ["1 +", "2 / 0", "1 $ 2", "(1", ")"])
def test_errors_are_value_errors(src):
    with pytest.raises(ValueError):
        evaluate(src)
