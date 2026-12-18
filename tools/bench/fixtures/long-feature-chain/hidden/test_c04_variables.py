import pytest

from calc import CalcError, Interpreter, run


def test_let_assign_and_last_value():
    assert run("let x = 2\nlet y = x * 3; y = y + 1\n\ny") == 7
    assert run("let x = 5") == 5
    assert run("") is None and run("# only a comment\n\n") is None


def test_redefine_and_shadow_builtin():
    assert run("let x = 1; let x = x + 1; x") == 2
    assert run("let abs = 3; abs + 1") == 4


def test_interpreter_keeps_globals():
    it = Interpreter()
    it.run("let total = 10")
    it.run("total = total + 5")
    assert it.run("total") == 15


@pytest.mark.parametrize("src,line,col,msg", [("y + 1", 1, 1, "undefined variable y"),
                                              ("let a = 1\nb = 2", 2, 1, "undefined variable b"),
                                              ("len = 2", 1, 1, "cannot assign to builtin len")])
def test_errors(src, line, col, msg):
    with pytest.raises(CalcError) as e:
        run(src)
    assert (e.value.line, e.value.col, e.value.message) == (line, col, msg)
