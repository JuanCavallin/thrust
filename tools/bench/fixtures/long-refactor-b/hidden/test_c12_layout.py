import importlib
from pathlib import Path

import pytest

import tabular.core


@pytest.mark.parametrize("module", ["tabular.errors", "tabular.table", "tabular.registry", "tabular.formats.csv_format",
                                    "tabular.formats.tsv_format", "tabular.formats.jsonl_format",
                                    "tabular.formats.kv_format", "tabular.transforms", "tabular.schema", "tabular.convert"])
def test_module_exists(module):
    importlib.import_module(module)


def test_core_is_a_thin_shim():
    from tabular.table import Table

    assert tabular.core.Table is Table
    lines = Path(tabular.core.__file__).read_text(encoding="utf-8").splitlines()
    assert len(lines) <= 120
    text = "\n".join(lines)
    assert "import json" not in text and "elif" not in text
