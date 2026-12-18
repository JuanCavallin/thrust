"""tabular: read, check, transform and write small tables in csv, tsv, jsonl and kv.

Everything lives here. Functions return (result, error) pairs: error is None on success,
else a message, and result is None.
"""

import json
import re
from dataclasses import dataclass, field

FORMATS = ["csv", "jsonl", "kv", "tsv"]


@dataclass
class Table:
    columns: list[str]
    rows: list[list[str]] = field(default_factory=list)

    def column(self, name: str) -> list[str]:
        i = self.columns.index(name)
        return [row[i] for row in self.rows]

    def records(self) -> list[dict[str, str]]:
        return [dict(zip(self.columns, row)) for row in self.rows]


def _numbered(text):
    return [(n, line) for n, line in enumerate(text.splitlines(), 1) if line.strip()]


def _header(fmt, n, columns):
    if len(set(columns)) != len(columns):
        return f"{fmt} line {n}: duplicate column"
    return None


# csv: a header line, then one row per line; "..." quotes a field, "" is a quote inside it.

def _csv_fields(line):
    """The fields of one line, or None when its quoting is bad."""
    fields, i = [], 0
    while True:
        if i < len(line) and line[i] == '"':
            cur, i = [], i + 1
            while True:
                if i >= len(line):
                    return None
                if line[i] == '"':
                    if line[i + 1:i + 2] == '"':
                        cur.append('"')
                        i += 2
                        continue
                    i += 1
                    break
                cur.append(line[i])
                i += 1
            if i < len(line) and line[i] != ",":
                return None
            fields.append("".join(cur))
        else:
            j = line.find(",", i)
            j = len(line) if j < 0 else j
            if '"' in line[i:j]:
                return None
            fields.append(line[i:j])
            i = j
        if i >= len(line):
            return fields
        i += 1


def read_csv(text):
    lines = _numbered(text)
    if not lines:
        return None, "csv: empty input"
    n, head = lines[0]
    columns = _csv_fields(head)
    if columns is None:
        return None, f"csv line {n}: bad quoting"
    err = _header("csv", n, columns)
    if err:
        return None, err
    rows = []
    for n, line in lines[1:]:
        fields = _csv_fields(line)
        if fields is None:
            return None, f"csv line {n}: bad quoting"
        if len(fields) != len(columns):
            return None, f"csv line {n}: expected {len(columns)} fields, got {len(fields)}"
        rows.append(fields)
    return Table(columns, rows), None


def _csv_quote(v):
    return '"' + v.replace('"', '""') + '"' if any(c in v for c in ',"') else v


def write_csv(table):
    out = []
    for row in [table.columns] + table.rows:
        if any("\n" in v for v in row):
            return None, "csv: newline in value"
        out.append(",".join(_csv_quote(v) for v in row))
    return "\n".join(out) + "\n", None


# tsv: tab-separated, no quoting; \\, \t and \n are escaped.

_TSV_ESC = {"\\": "\\\\", "\t": "\\t", "\n": "\\n"}
_TSV_UNESC = {"\\": "\\", "t": "\t", "n": "\n"}


def _tsv_unescape(v, n):
    out, i = [], 0
    while i < len(v):
        if v[i] == "\\":
            c = v[i + 1:i + 2]
            if c not in _TSV_UNESC or not c:
                return None, f"tsv line {n}: bad escape"
            out.append(_TSV_UNESC[c])
            i += 2
        else:
            out.append(v[i])
            i += 1
    return "".join(out), None


def _tsv_line(line, n):
    fields = []
    for raw in line.split("\t"):
        v, err = _tsv_unescape(raw, n)
        if err:
            return None, err
        fields.append(v)
    return fields, None


def read_tsv(text):
    lines = _numbered(text)
    if not lines:
        return None, "tsv: empty input"
    n, head = lines[0]
    columns, err = _tsv_line(head, n)
    if err:
        return None, err
    err = _header("tsv", n, columns)
    if err:
        return None, err
    rows = []
    for n, line in lines[1:]:
        fields, err = _tsv_line(line, n)
        if err:
            return None, err
        if len(fields) != len(columns):
            return None, f"tsv line {n}: expected {len(columns)} fields, got {len(fields)}"
        rows.append(fields)
    return Table(columns, rows), None


def write_tsv(table):
    esc = lambda v: "".join(_TSV_ESC.get(c, c) for c in v)  # noqa: E731
    return "".join("\t".join(esc(v) for v in row) + "\n" for row in [table.columns] + table.rows), None


# jsonl: one JSON object per line; columns in first-seen order, a missing key is "".

def _scalar(v):
    if v is None:
        return ""
    if isinstance(v, bool):
        return "true" if v else "false"
    return v if isinstance(v, str) else json.dumps(v)


def read_jsonl(text):
    columns, records = [], []
    for n, line in _numbered(text):
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            return None, f"jsonl line {n}: invalid JSON"
        if not isinstance(obj, dict):
            return None, f"jsonl line {n}: expected an object"
        rec = {}
        for k, v in obj.items():
            if isinstance(v, (dict, list)):
                return None, f"jsonl line {n}: nested value in {k}"
            rec[k] = _scalar(v)
            if k not in columns:
                columns.append(k)
        records.append(rec)
    if not records:
        return None, "jsonl: empty input"
    return Table(columns, [[r.get(c, "") for c in columns] for r in records]), None


def write_jsonl(table):
    return "".join(json.dumps(r, ensure_ascii=False) + "\n" for r in table.records()), None


# kv: records of `key = value` lines separated by blank lines; `#` starts a comment.

def read_kv(text):
    columns, records, cur = [], [], None
    for n, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if line.startswith("#"):
            continue
        if not line:
            cur = None
            continue
        key, sep, value = line.partition("=")
        key = key.strip()
        if not sep or not key:
            return None, f"kv line {n}: expected key = value"
        if cur is None:
            cur = {}
            records.append(cur)
        if key in cur:
            return None, f"kv line {n}: duplicate key {key}"
        cur[key] = value.strip()
        if key not in columns:
            columns.append(key)
    if not records:
        return None, "kv: empty input"
    return Table(columns, [[r.get(c, "") for c in columns] for r in records]), None


def write_kv(table):
    blocks = []
    for rec in table.records():
        if any("\n" in v for v in rec.values()):
            return None, "kv: newline in value"
        blocks.append("".join(f"{k} = {v}\n" for k, v in rec.items()))
    return "\n".join(blocks), None


def read(text, fmt):
    if fmt == "csv":
        return read_csv(text)
    elif fmt == "tsv":
        return read_tsv(text)
    elif fmt == "jsonl":
        return read_jsonl(text)
    elif fmt == "kv":
        return read_kv(text)
    return None, f"unknown format {fmt}"


def write(table, fmt):
    if fmt == "csv":
        return write_csv(table)
    elif fmt == "tsv":
        return write_tsv(table)
    elif fmt == "jsonl":
        return write_jsonl(table)
    elif fmt == "kv":
        return write_kv(table)
    return None, f"unknown format {fmt}"


# ops: "select:a,b", "rename:old=new", "filter:col=value" or "filter:col!=value",
# "sort:col" or "sort:-col" (numeric when every value is a number), "limit:n".

def _number(v):
    try:
        return float(v)
    except ValueError:
        return None


def apply_op(table, spec):
    name, _, arg = spec.partition(":")
    if name == "select":
        cols = [c.strip() for c in arg.split(",") if c.strip()]
        if not cols:
            return None, "select: no columns"
        for c in cols:
            if c not in table.columns:
                return None, f"select: no column {c}"
        idx = [table.columns.index(c) for c in cols]
        return Table(cols, [[row[i] for i in idx] for row in table.rows]), None
    if name == "rename":
        old, sep, new = arg.partition("=")
        if not sep or not old or not new:
            return None, "rename: expected old=new"
        if old not in table.columns:
            return None, f"rename: no column {old}"
        if new in table.columns:
            return None, f"rename: column {new} exists"
        return Table([new if c == old else c for c in table.columns], [list(r) for r in table.rows]), None
    if name == "filter":
        neg = "!=" in arg
        col, sep, value = arg.partition("!=" if neg else "=")
        if not sep or not col:
            return None, "filter: expected col=value or col!=value"
        if col not in table.columns:
            return None, f"filter: no column {col}"
        i = table.columns.index(col)
        return Table(list(table.columns), [list(r) for r in table.rows if (r[i] == value) != neg]), None
    if name == "sort":
        col = arg[1:] if arg.startswith("-") else arg
        if col not in table.columns:
            return None, f"sort: no column {col}"
        i = table.columns.index(col)
        values = [_number(r[i]) for r in table.rows]
        numeric = all(v is not None for v in values)
        key = (lambda r: _number(r[i])) if numeric else (lambda r: r[i])
        return Table(list(table.columns), sorted(table.rows, key=key, reverse=arg.startswith("-"))), None
    if name == "limit":
        if not arg.isdigit():
            return None, "limit: expected a count"
        return Table(list(table.columns), [list(r) for r in table.rows[:int(arg)]]), None
    return None, f"unknown op {name}"


# schema: "a:int,b:str?" maps a column to str, int, float or bool; "?" allows an empty value.

TYPES = ("str", "int", "float", "bool")


def parse_schema(spec):
    schema = {}
    for entry in spec.split(","):
        col, sep, typ = entry.strip().partition(":")
        required = not typ.endswith("?")
        typ = typ.rstrip("?")
        if not sep or not col:
            return None, f"schema: bad entry {entry.strip()!r}"
        if typ not in TYPES:
            return None, f"schema: unknown type {typ}"
        schema[col] = (typ, required)
    return schema, None


def _is(typ, v):
    if typ == "int":
        return re.fullmatch(r"-?\d+", v) is not None
    if typ == "float":
        return re.fullmatch(r"-?\d+(\.\d+)?", v) is not None
    if typ == "bool":
        return v in ("true", "false")
    return True


def check_schema(table, schema):
    problems = [f"missing column {c}" for c in schema if c not in table.columns]
    for i, row in enumerate(table.rows, 1):
        for col, (typ, required) in schema.items():
            if col not in table.columns:
                continue
            v = row[table.columns.index(col)]
            if v == "":
                if required:
                    problems.append(f"row {i}: {col}: required")
            elif not _is(typ, v):
                problems.append(f"row {i}: {col}: expected {typ}, got {v!r}")
    return problems


def convert(text, src, dst, ops=(), schema=None):
    """Reads text as src, checks schema, applies ops in order, writes dst."""
    table, err = read(text, src)
    if err:
        return None, err
    if schema is not None:
        problems = check_schema(table, schema)
        if problems:
            return None, "schema: " + "; ".join(problems)
    for op in ops:
        table, err = apply_op(table, op)
        if err:
            return None, err
    return write(table, dst)
