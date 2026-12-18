"""read, write and convert through the format and op registries."""

from tabular.registry import get_format
from tabular.schema import check_schema
from tabular.table import Table
from tabular.transforms import apply_op


def read(text: str, fmt: str) -> Table:
    return get_format(fmt).read(text)


def write(table: Table, fmt: str) -> str:
    return get_format(fmt).write(table)


def convert(text: str, src: str, dst: str, ops=(), schema=None) -> str:
    """Reads text as src, checks schema, applies ops in order, writes dst."""
    writer = get_format(dst)
    table = read(text, src)
    if schema is not None:
        check_schema(table, schema)
    for op in ops:
        table = apply_op(table, op)
    return writer.write(table)
