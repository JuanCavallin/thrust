import pytest

from calc import CalcError
from calc.lexer import Token, tokenize


def kinds(src):
    return [(t.kind, t.value) for t in tokenize(src)]


def test_tokens_and_positions():
    toks = tokenize('let x = 1.5 // 2\n  "a\\"b" # note\nfoo_1>=true')
    assert [(t.kind, t.value, t.line, t.col) for t in toks] == [
        ("keyword", "let", 1, 1), ("name", "x", 1, 5), ("op", "=", 1, 7), ("number", 1.5, 1, 9),
        ("op", "//", 1, 13), ("number", 2, 1, 16), ("newline", "\n", 1, 17), ("string", 'a"b', 2, 3),
        ("newline", "\n", 2, 16), ("name", "foo_1", 3, 1), ("op", ">=", 3, 6), ("keyword", "true", 3, 8),
        ("eof", None, 3, 12),
    ]
    assert isinstance(toks[0], Token)


def test_number_types_and_escapes():
    assert kinds('7 7.25 "\\n\\t\\\\"')[:3] == [("number", 7), ("number", 7.25), ("string", "\n\t\\")]
    assert isinstance(tokenize("7")[0].value, int)


@pytest.mark.parametrize("src,line,col,msg", [("1 $ 2", 1, 3, "unexpected character '$'"),
                                              ('x\n  "abc', 2, 3, "unterminated string"),
                                              ('"a\\qb"', 1, 3, "bad escape \\q")])
def test_errors(src, line, col, msg):
    with pytest.raises(CalcError) as e:
        tokenize(src)
    assert (e.value.line, e.value.col, e.value.message) == (line, col, msg)
    assert str(e.value) == f"line {line}, col {col}: {msg}"
