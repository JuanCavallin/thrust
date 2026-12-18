"""Splits an expression into numbers and operator characters."""

import re

_NUMBER = re.compile(r"\d+(\.\d+)?")


def tokenize(text: str) -> list:
    tokens, i = [], 0
    while i < len(text):
        c = text[i]
        if c.isspace():
            i += 1
        elif c.isdigit():
            m = _NUMBER.match(text, i)
            tokens.append(float(m.group()) if m.group(1) else int(m.group()))
            i = m.end()
        elif c in "+-*/()":
            tokens.append(c)
            i += 1
        else:
            raise ValueError(f"unexpected character {c!r}")
    return tokens
