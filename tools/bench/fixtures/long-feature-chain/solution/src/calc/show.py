"""Printing values and errors."""

import json

from calc.errors import CalcError
from calc.values import Builtin, Function


def show(v, top: bool = True) -> str:
    if v is None:
        return ""
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, (int, float)):
        return repr(v)
    if isinstance(v, str):
        return v if top else json.dumps(v, ensure_ascii=False)
    if isinstance(v, list):
        return "[" + ", ".join(show(x, False) for x in v) + "]"
    if isinstance(v, Function):
        return f"<fn {v.name}>"
    if isinstance(v, Builtin):
        return f"<builtin {v.name}>"
    raise TypeError(f"not a calc value: {v!r}")


def format_error(source: str, err: CalcError) -> str:
    """The message, the source line and a caret under the column."""
    lines = source.split("\n")
    text = lines[err.line - 1] if 0 < err.line <= len(lines) else ""
    return f"{err}\n{text}\n{' ' * (err.col - 1)}^"
