import pytest

from calc import CalcError, run


@pytest.mark.parametrize("src,want", [("true and false", False), ("false or true", True), ("not false", True),
                                      ("if 1 < 2 then \"yes\" else \"no\"", "yes"),
                                      ("if false then 1 else if true then 2 else 3", 2),
                                      ("false and 1 / 0 == 1", False), ("true or undefined_name", True),
                                      ("if true then 1 else 1 / 0", 1)])
def test_values(src, want):
    assert run(src) == want


@pytest.mark.parametrize("src,col,msg", [("1 and true", 3, "expected bool, got int"), ("true and 1", 6, "expected bool, got int"),
                                         ("not 0", 1, "expected bool, got int"),
                                         ('if "x" then 1 else 2', 1, "expected bool, got str")])
def test_errors(src, col, msg):
    with pytest.raises(CalcError) as e:
        run(src)
    assert (e.value.col, e.value.message) == (col, msg)
