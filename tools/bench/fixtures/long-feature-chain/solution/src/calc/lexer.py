"""Tokens with their positions."""

import re
from dataclasses import dataclass

from calc.errors import CalcError

KEYWORDS = {"let", "fn", "if", "then", "else", "and", "or", "not", "true", "false"}
OPERATORS = ["//", "==", "!=", "<=", ">=", "+", "-", "*", "/", "%", "^", "(", ")", "[", "]", ",", "=", "<", ">", ";"]
ESCAPES = {'"': '"', "\\": "\\", "n": "\n", "t": "\t"}
_NUMBER = re.compile(r"\d+(\.\d+)?")
_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")


@dataclass(frozen=True)
class Token:
    kind: str  # number, string, name, keyword, op, newline, eof
    value: object
    line: int
    col: int


def _string(source: str, i: int, line: int, col: int) -> tuple[str, int]:
    """The value of the string literal whose opening quote is at i, and the index after it."""
    out, j = [], i + 1
    while True:
        if j >= len(source) or source[j] == "\n":
            raise CalcError("unterminated string", line, col)
        ch = source[j]
        if ch == '"':
            return "".join(out), j + 1
        if ch == "\\":
            nxt = source[j + 1:j + 2]
            if nxt not in ESCAPES or not nxt:
                raise CalcError(f"bad escape \\{nxt}", line, col + j - i)
            out.append(ESCAPES[nxt])
            j += 2
        else:
            out.append(ch)
            j += 1


def tokenize(source: str) -> list[Token]:
    tokens, i, line, col = [], 0, 1, 1
    while i < len(source):
        c = source[i]
        if c == "\n":
            tokens.append(Token("newline", "\n", line, col))
            i, line, col = i + 1, line + 1, 1
            continue
        if c in " \t\r":
            i, col = i + 1, col + 1
            continue
        if c == "#":
            end = source.find("\n", i)
            end = len(source) if end < 0 else end
            col += end - i
            i = end
            continue
        if c.isascii() and c.isdigit():
            text = _NUMBER.match(source, i).group()
            tokens.append(Token("number", float(text) if "." in text else int(text), line, col))
        elif c.isascii() and (c.isalpha() or c == "_"):
            text = _NAME.match(source, i).group()
            tokens.append(Token("keyword" if text in KEYWORDS else "name", text, line, col))
        elif c == '"':
            value, end = _string(source, i, line, col)
            tokens.append(Token("string", value, line, col))
            text = source[i:end]
        else:
            text = next((op for op in OPERATORS if source.startswith(op, i)), None)
            if text is None:
                raise CalcError(f"unexpected character {c!r}", line, col)
            tokens.append(Token("op", text, line, col))
        i += len(text)
        col += len(text)
    tokens.append(Token("eof", None, line, col))
    return tokens
