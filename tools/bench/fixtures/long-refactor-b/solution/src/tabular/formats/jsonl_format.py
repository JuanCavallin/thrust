"""jsonl: one JSON object per line; columns in first-seen order, a missing key is ""."""

import json

from tabular.errors import ParseError
from tabular.registry import register_format
from tabular.table import Table


def _scalar(v) -> str:
    if v is None:
        return ""
    if isinstance(v, bool):
        return "true" if v else "false"
    return v if isinstance(v, str) else json.dumps(v)


@register_format("jsonl")
class JsonlFormat:
    def read(self, text: str) -> Table:
        from tabular.formats import from_records, numbered

        columns, records = [], []
        for n, line in numbered(text):
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                raise ParseError("jsonl", n, "invalid JSON") from None
            if not isinstance(obj, dict):
                raise ParseError("jsonl", n, "expected an object")
            rec = {}
            for k, v in obj.items():
                if isinstance(v, (dict, list)):
                    raise ParseError("jsonl", n, f"nested value in {k}")
                rec[k] = _scalar(v)
                if k not in columns:
                    columns.append(k)
            records.append(rec)
        if not records:
            raise ParseError("jsonl", None, "empty input")
        return from_records(columns, records)

    def write(self, table: Table) -> str:
        return "".join(json.dumps(r, ensure_ascii=False) + "\n" for r in table.records())
