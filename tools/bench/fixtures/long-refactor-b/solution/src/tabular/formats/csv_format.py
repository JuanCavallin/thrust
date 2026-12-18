"""csv: a header line, then one row per line; "..." quotes a field, "" is a quote inside it."""

from tabular.errors import ParseError, WriteError
from tabular.registry import register_format
from tabular.table import Table


def _fields(line: str, n: int) -> list[str]:
    fields, i = [], 0
    while True:
        if i < len(line) and line[i] == '"':
            cur, i = [], i + 1
            while True:
                if i >= len(line):
                    raise ParseError("csv", n, "bad quoting")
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
                raise ParseError("csv", n, "bad quoting")
            fields.append("".join(cur))
        else:
            j = line.find(",", i)
            j = len(line) if j < 0 else j
            if '"' in line[i:j]:
                raise ParseError("csv", n, "bad quoting")
            fields.append(line[i:j])
            i = j
        if i >= len(line):
            return fields
        i += 1


def _quote(v: str) -> str:
    return '"' + v.replace('"', '""') + '"' if any(c in v for c in ',"') else v


@register_format("csv")
class CsvFormat:
    def read(self, text: str) -> Table:
        from tabular.formats import numbered

        lines = numbered(text)
        if not lines:
            raise ParseError("csv", None, "empty input")
        n, head = lines[0]
        columns = _fields(head, n)
        if len(set(columns)) != len(columns):
            raise ParseError("csv", n, "duplicate column")
        rows = []
        for n, line in lines[1:]:
            fields = _fields(line, n)
            if len(fields) != len(columns):
                raise ParseError("csv", n, f"expected {len(columns)} fields, got {len(fields)}")
            rows.append(fields)
        return Table(columns, rows)

    def write(self, table: Table) -> str:
        out = []
        for row in [table.columns] + table.rows:
            if any("\n" in v for v in row):
                raise WriteError("csv", "newline in value")
            out.append(",".join(_quote(v) for v in row))
        return "\n".join(out) + "\n"
