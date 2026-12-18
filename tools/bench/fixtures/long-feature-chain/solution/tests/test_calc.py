import pytest

from calc import CalcError, evaluate, run


def test_precedence():
    assert evaluate("1 + 2 * 3") == 7
    assert evaluate("(1 + 2) * 3") == 9


def test_division_by_zero():
    with pytest.raises(ValueError):
        evaluate("1 / 0")


def test_program():
    assert run("fn fact(n) = if n <= 1 then 1 else n * fact(n - 1)\nfact(5)") == 120
    with pytest.raises(CalcError):
        run("let x = 1; y")
