import pytest

from tabular.cli import main


@pytest.fixture
def run(tmp_path, capsys):
    def go(argv, text=None):
        if text is not None:
            p = tmp_path / "in.txt"
            p.write_text(text, encoding="utf-8")
            argv = argv[:3] + [str(p)] + argv[3:]
        code = main(argv)
        cap = capsys.readouterr()
        return code, cap.out, cap.err
    return go


@pytest.mark.parametrize("argv,text,code,err", [
    (["convert", "csv", "kv"], 'a\n"x\n', 3, "error: csv line 2: bad quoting\n"),
    (["convert", "csv", "kv", "--schema", "a:int"], "a\nx\n", 4, "error: schema: row 1: a: expected int, got 'x'\n"),
    (["convert", "csv", "kv", "--schema", "a:date"], "a\n1\n", 4, "error: schema: unknown type date\n"),
    (["convert", "csv", "kv", "--op", "limit:x"], "a\n1\n", 5, "error: limit: expected a count\n"),
    (["convert", "csv", "xml"], "a\n1\n", 6, "error: unknown format xml\n"),
    (["convert", "csv", "kv", "--op", "zip"], "a\n1\n", 6, "error: unknown op zip\n"),
    (["--plugin", "no_such_plugin_module_here", "formats"], None, 7, None),
])
def test_exit_codes(run, argv, text, code, err):
    got = run(argv, text)
    assert got[0] == code and got[1] == ""
    if err is not None:
        assert got[2] == err
    else:
        assert got[2].startswith("error: plugin no_such_plugin_module_here: ")
