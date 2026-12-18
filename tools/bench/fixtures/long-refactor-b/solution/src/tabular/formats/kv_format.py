"""kv: records of `key = value` lines separated by blank lines; `#` starts a comment."""

from tabular.errors import ParseError, WriteError
from tabular.registry import register_format
from tabular.table import Table


@register_format("kv")
class KvFormat:
    def read(self, text: str) -> Table:
        from tabular.formats import from_records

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
                raise ParseError("kv", n, "expected key = value")
            if cur is None:
                cur = {}
                records.append(cur)
            if key in cur:
                raise ParseError("kv", n, f"duplicate key {key}")
            cur[key] = value.strip()
            if key not in columns:
                columns.append(key)
        if not records:
            raise ParseError("kv", None, "empty input")
        return from_records(columns, records)

    def write(self, table: Table) -> str:
        blocks = []
        for rec in table.records():
            if any("\n" in v for v in rec.values()):
                raise WriteError("kv", "newline in value")
            blocks.append("".join(f"{k} = {v}\n" for k, v in rec.items()))
        return "\n".join(blocks)
