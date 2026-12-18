"""Schemas: "a:int,b:str?" maps a column to str, int, float or bool; "?" allows an empty value."""

import re

from tabular.errors import SchemaError
from tabular.table import Table

TYPES = ("str", "int", "float", "bool")


def parse_schema(spec: str) -> dict[str, tuple[str, bool]]:
    schema = {}
    for entry in spec.split(","):
        col, sep, typ = entry.strip().partition(":")
        required = not typ.endswith("?")
        typ = typ.rstrip("?")
        if not sep or not col:
            raise SchemaError([f"bad entry {entry.strip()!r}"])
        if typ not in TYPES:
            raise SchemaError([f"unknown type {typ}"])
        schema[col] = (typ, required)
    return schema


def _is(typ: str, v: str) -> bool:
    if typ == "int":
        return re.fullmatch(r"-?\d+", v) is not None
    if typ == "float":
        return re.fullmatch(r"-?\d+(\.\d+)?", v) is not None
    if typ == "bool":
        return v in ("true", "false")
    return True


def problems(table: Table, schema: dict) -> list[str]:
    out = [f"missing column {c}" for c in schema if c not in table.columns]
    for i, row in enumerate(table.rows, 1):
        for col, (typ, required) in schema.items():
            if col not in table.columns:
                continue
            v = row[table.columns.index(col)]
            if v == "":
                if required:
                    out.append(f"row {i}: {col}: required")
            elif not _is(typ, v):
                out.append(f"row {i}: {col}: expected {typ}, got {v!r}")
    return out


def check_schema(table: Table, schema: dict) -> None:
    found = problems(table, schema)
    if found:
        raise SchemaError(found)
