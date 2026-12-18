"""The built-in ops. A spec is "name:arg"; each op raises TransformError on a bad arg."""

from tabular.errors import TransformError
from tabular.registry import get_op, register_op
from tabular.table import Table


def _col(op: str, table: Table, col: str) -> int:
    if col not in table.columns:
        raise TransformError(op, f"no column {col}")
    return table.columns.index(col)


def _number(v: str):
    try:
        return float(v)
    except ValueError:
        return None


@register_op("select")
def select(table: Table, arg: str) -> Table:
    cols = [c.strip() for c in arg.split(",") if c.strip()]
    if not cols:
        raise TransformError("select", "no columns")
    idx = [_col("select", table, c) for c in cols]
    return Table(cols, [[row[i] for i in idx] for row in table.rows])


@register_op("rename")
def rename(table: Table, arg: str) -> Table:
    old, sep, new = arg.partition("=")
    if not sep or not old or not new:
        raise TransformError("rename", "expected old=new")
    _col("rename", table, old)
    if new in table.columns:
        raise TransformError("rename", f"column {new} exists")
    return Table([new if c == old else c for c in table.columns], [list(r) for r in table.rows])


@register_op("filter")
def filter_rows(table: Table, arg: str) -> Table:
    neg = "!=" in arg
    col, sep, value = arg.partition("!=" if neg else "=")
    if not sep or not col:
        raise TransformError("filter", "expected col=value or col!=value")
    i = _col("filter", table, col)
    return Table(list(table.columns), [list(r) for r in table.rows if (r[i] == value) != neg])


@register_op("sort")
def sort(table: Table, arg: str) -> Table:
    desc = arg.startswith("-")
    i = _col("sort", table, arg[1:] if desc else arg)
    numeric = all(_number(r[i]) is not None for r in table.rows)
    key = (lambda r: _number(r[i])) if numeric else (lambda r: r[i])
    return Table(list(table.columns), sorted(table.rows, key=key, reverse=desc))


@register_op("limit")
def limit(table: Table, arg: str) -> Table:
    if not arg.isdigit():
        raise TransformError("limit", "expected a count")
    return Table(list(table.columns), [list(r) for r in table.rows[:int(arg)]])


def apply_op(table: Table, spec: str) -> Table:
    name, _, arg = spec.partition(":")
    return get_op(name)(table, arg)
