"""Compatibility layer: the old (result, error) API over the tabular package.

New code uses tabular.convert, tabular.registry and the typed errors in tabular.errors.
"""

from tabular import convert as _convert
from tabular import schema as _schema
from tabular import transforms as _transforms
from tabular.errors import SchemaError, TabularError
from tabular.registry import get_format
from tabular.table import Table  # noqa: F401

FORMATS = ["csv", "jsonl", "kv", "tsv"]
TYPES = _schema.TYPES


def _pair(fn, *args):
    try:
        return fn(*args), None
    except TabularError as e:
        return None, str(e)


def read_csv(text):
    return _pair(get_format("csv").read, text)


def write_csv(table):
    return _pair(get_format("csv").write, table)


def read_tsv(text):
    return _pair(get_format("tsv").read, text)


def write_tsv(table):
    return _pair(get_format("tsv").write, table)


def read_jsonl(text):
    return _pair(get_format("jsonl").read, text)


def write_jsonl(table):
    return _pair(get_format("jsonl").write, table)


def read_kv(text):
    return _pair(get_format("kv").read, text)


def write_kv(table):
    return _pair(get_format("kv").write, table)


def read(text, fmt):
    return _pair(_convert.read, text, fmt)


def write(table, fmt):
    return _pair(_convert.write, table, fmt)


def apply_op(table, spec):
    return _pair(_transforms.apply_op, table, spec)


def parse_schema(spec):
    return _pair(_schema.parse_schema, spec)


def check_schema(table, schema):
    try:
        _schema.check_schema(table, schema)
    except SchemaError as e:
        return e.problems
    return []


def convert(text, src, dst, ops=(), schema=None):
    return _pair(_convert.convert, text, src, dst, ops, schema)
