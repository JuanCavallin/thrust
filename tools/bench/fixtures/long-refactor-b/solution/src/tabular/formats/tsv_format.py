"""tsv: tab-separated, no quoting; \\, \t and \n are escaped."""

from tabular.errors import ParseError
from tabular.registry import register_format
from tabular.table import Table

_ESC = {"\\": "\\\\", "\t": "\\t", "\n": "\\n"}
_UNESC = {"\\": "\\", "t": "\t", "n": "\n"}


def _unescape(v: str, n: int) -> str:
    out, i = [], 0
    while i < len(v):
        if v[i] == "\\":
            c = v[i + 1:i + 2]
            if not c or c not in _UNESC:
                raise ParseError("tsv", n, "bad escape")
            out.append(_UNESC[c])
            i += 2
        else:
            out.append(v[i])
            i += 1
    return "".join(out)


def _escape(v: str) -> str:
    return "".join(_ESC.get(c, c) for c in v)


@register_format("tsv")
class TsvFormat:
    def read(self, text: str) -> Table:
        from tabular.formats import numbered

        lines = numbered(text)
        if not lines:
            raise ParseError("tsv", None, "empty input")
        n, head = lines[0]
        columns = [_unescape(v, n) for v in head.split("\t")]
        if len(set(columns)) != len(columns):
            raise ParseError("tsv", n, "duplicate column")
        rows = []
        for n, line in lines[1:]:
            fields = [_unescape(v, n) for v in line.split("\t")]
            if len(fields) != len(columns):
                raise ParseError("tsv", n, f"expected {len(columns)} fields, got {len(fields)}")
            rows.append(fields)
        return Table(columns, rows)

    def write(self, table: Table) -> str:
        return "".join("\t".join(_escape(v) for v in row) + "\n" for row in [table.columns] + table.rows)
