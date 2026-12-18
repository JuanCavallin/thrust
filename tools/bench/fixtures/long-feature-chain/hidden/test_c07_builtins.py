import pytest

from calc import CalcError, run


@pytest.mark.parametrize("src,want", [("abs(-3)", 3), ("min(3, 1, 2)", 1), ("max([4, 9, 2])", 9), ('max("a", "c")', "c"),
                                      ("round(2.5)", 2), ("round(3.14159, 2)", 3.14), ('len("abc")', 3), ("len([1, [2, 3]])", 2),
                                      ("str(1.5)", "1.5"), ('str([1, "a", true])', '[1, "a", true]'), ('num("42")', 42),
                                      ('num("-2.5")', -2.5), ("sum([1, 2, 3.5])", 6.5), ("sum([])", 0), ("range(3)", [0, 1, 2]),
                                      ("range(2, 5)", [2, 3, 4]), ("map(abs, [-1, 2])", [1, 2])])
def test_values(src, want):
    got = run(src)
    assert got == want and type(got) is type(want)


@pytest.mark.parametrize("src,col,msg", [("abs(1, 2)", 4, "wrong number of arguments to abs: expected 1, got 2"),
                                         ("min()", 4, "wrong number of arguments to min: expected 1 or more, got 0"),
                                         ("round(1, 2, 3)", 6, "wrong number of arguments to round: expected 1 to 2, got 3"),
                                         ('num("x1")', 4, 'cannot convert "x1" to a number'),
                                         ("len(5)", 4, "len expects str or list, got int"),
                                         ("min([])", 4, "min of empty list"), ('abs("a")', 4, "abs expects numbers, got str"),
                                         ("sum(3)", 4, "sum expects a list, got int")])
def test_errors(src, col, msg):
    with pytest.raises(CalcError) as e:
        run(src)
    assert (e.value.line, e.value.col, e.value.message) == (1, col, msg)
