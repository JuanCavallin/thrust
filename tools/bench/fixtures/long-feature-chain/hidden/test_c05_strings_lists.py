import pytest

from calc import CalcError, run


@pytest.mark.parametrize("src,want", [('"ab" + "cd"', "abcd"), ('"ab" * 3', "ababab"), ('2 * "x"', "xx"), ('"hello"[1]', "e"),
                                      ('"hello"[-1]', "o"), ('"abc" < "abd"', True), ("[1, 2] + [3]", [1, 2, 3]),
                                      ("[0] * 3", [0, 0, 0]), ("[[1, 2], [3]][0][1]", 2), ("[]", []), ("[1, 2] == [1, 2.0]", True),
                                      ('[1, "a"] != [1, "b"]', True), ("1 == 1.0", True), ("true == 1", False), ('"1" == 1', False)])
def test_values(src, want):
    assert run(src) == want


@pytest.mark.parametrize("src,msg", [("[1, 2][2]", "index out of range"), ("[1][-2]", "index out of range"),
                                     ('[1]["0"]', "index must be int, got str"), ("5[0]", "cannot index int"),
                                     ('"a" + 1', "cannot add str and int"), ('"a" * "b"', "cannot multiply str and str"),
                                     ('"a" < 1', "cannot compare str and int"), ("[1] < [2]", "cannot compare list and list")])
def test_errors(src, msg):
    with pytest.raises(CalcError) as e:
        run(src)
    assert e.value.message == msg
