"""The built-in formats; importing this package registers them."""

from tabular.formats import csv_format, jsonl_format, kv_format, tsv_format  # noqa: F401
from tabular.table import Table


def numbered(text: str) -> list[tuple[int, str]]:
    """The non-blank lines of text with their 1-based line numbers."""
    return [(n, line) for n, line in enumerate(text.splitlines(), 1) if line.strip()]


def from_records(columns: list[str], records: list[dict[str, str]]) -> Table:
    return Table(columns, [[r.get(c, "") for c in columns] for r in records])
