import pytest

from calc import CalcError, run


@pytest.mark.parametrize("src,want", [("2 ^ 3 ^ 2", 512), ("-2 ^ 2", -4), ("2 ^ -1", 0.5), ("7 - 2 - 1", 4),
                                      ("2 * 3 + 4 * 5", 26), ("-(1 + 2) * 3", -9), ("1 + 2 < 4", True),
                                      ("not 1 > 2 and true", True), ("false or true and false", False),
                                      ("1 + if true then 2 else 3 + 10", 3), ("[1, 2, 3][1] * 10", 20)])
def test_precedence(src, want):
    assert run(src) == want


@pytest.mark.parametrize("src,line,col,msg", [("1 +", 1, 4, "unexpected end of input"), ("1 < 2 < 3", 1, 7, "chained comparison"),
                                              ("(1 + 2", 1, 7, "unexpected end of input"), ("1 2", 1, 3, "unexpected '2'"),
                                              ("let = 3", 1, 5, "unexpected '='"), ("x = (1\n+ 2)", 1, 7, "unexpected end of line"),
                                              ("fn f(a, a) = a", 1, 9, "duplicate parameter a"),
                                              ("if true then 1", 1, 15, "unexpected end of input")])
def test_parse_errors(src, line, col, msg):
    with pytest.raises(CalcError) as e:
        run(src)
    assert (e.value.line, e.value.col, e.value.message) == (line, col, msg)
