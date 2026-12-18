import pytest

from calc import Interpreter, run, show
from calc.cli import main


@pytest.mark.parametrize("src,text", [("1 + 1", "2"), ("1 / 4", "0.25"), ("4 / 2", "2.0"), ("true", "true"),
                                      ('"hi"', "hi"), ('[1, "a\\"b", [false]]', '[1, "a\\"b", [false]]'),
                                      ("fn f(x) = x", "<fn f>"), ("len", "<builtin len>")])
def test_show(src, text):
    assert show(run(src)) == text


def test_show_none():
    assert show(Interpreter().run("")) == ""


def test_cli_file(tmp_path, capsys):
    p = tmp_path / "prog.calc"
    p.write_text("fn sq(x) = x * x\nmap(sq, range(4))\n", encoding="utf-8")
    assert main([str(p)]) == 0
    assert capsys.readouterr().out == "[0, 1, 4, 9]\n"


def test_cli_inline_and_error(capsys):
    assert main(["-e", '"a" * 2']) == 0
    assert capsys.readouterr().out == "aa\n"
    assert main(["-e", "let x = 1; x / 0"]) == 1
    cap = capsys.readouterr()
    assert cap.out == "" and cap.err == "line 1, col 14: division by zero\nlet x = 1; x / 0\n             ^\n"


def test_cli_needs_one_source():
    with pytest.raises(SystemExit) as e:
        main([])
    assert e.value.code == 2
