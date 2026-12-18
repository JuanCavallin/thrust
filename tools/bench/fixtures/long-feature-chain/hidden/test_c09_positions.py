import pytest

from calc import CalcError, format_error, run


@pytest.mark.parametrize("src,line,col", [("let a = 1\nlet b = a / 0", 2, 11), ("let s = [1]\ns[5]", 2, 2),
                                          ("fn f(x) = x + nope\n\nf(1)", 1, 15), ("abs(1,\n2)", None, None),
                                          ("1 +\n2", 1, 4), ("fn g(x) = x\ng(1, 2)", 2, 2)])
def test_runtime_and_parse_positions(src, line, col):
    with pytest.raises(CalcError) as e:
        run(src)
    if line is not None:
        assert (e.value.line, e.value.col) == (line, col)


def test_format_error():
    src = "let a = 1\nlet b = a / 0\n"
    with pytest.raises(CalcError) as e:
        run(src)
    assert format_error(src, e.value) == "line 2, col 11: division by zero\nlet b = a / 0\n          ^"
