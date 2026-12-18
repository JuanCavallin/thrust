import pytest

from calc import CalcError, run


@pytest.mark.parametrize("src,want", [("8 / 2", 4.0), ("7 // 2", 3), ("-7 // 2", -4), ("7.5 // 2", 3.0), ("7 % 3", 1),
                                      ("-7 % 3", 2), ("2 ^ 10", 1024), ("4 ^ 0.5", 2.0), ("1.5 * 2", 3.0), ("0.1 + 0.2 > 0.3", True)])
def test_values(src, want):
    got = run(src)
    assert got == want and type(got) is type(want)


@pytest.mark.parametrize("src", ["1 / 0", "1 // 0", "1 % 0", "0 ^ -1", "1.0 / 0.0"])
def test_division_by_zero(src):
    with pytest.raises(CalcError) as e:
        run(src)
    assert e.value.message == "division by zero"


@pytest.mark.parametrize("src,msg", [("true - 1", "cannot apply - to bool and int"), ('"a" / 2', "cannot apply / to str and int"),
                                     ("-true", "cannot negate bool"), ("true + 1", "cannot add bool and int")])
def test_type_errors(src, msg):
    with pytest.raises(CalcError) as e:
        run(src)
    assert e.value.message == msg
