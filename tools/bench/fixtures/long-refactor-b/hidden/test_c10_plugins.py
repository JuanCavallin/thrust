import sys
import uuid

import pytest

from tabular.convert import convert
from tabular.errors import PluginError
from tabular.registry import format_names, load_plugins, unregister_format, unregister_op

PLUGIN = '''
from tabular.registry import register_format, register_op
from tabular.table import Table


@register_format("upper")
class Upper:
    def read(self, text):
        raise NotImplementedError

    def write(self, table):
        return "".join(" ".join(v.upper() for v in row) + "\\n" for row in table.rows)


@register_op("double")
def double(table, arg):
    return Table(list(table.columns), [list(r) for r in table.rows for _ in range(2)])
'''


@pytest.fixture
def plugin(tmp_path, monkeypatch):
    name = f"plug_{uuid.uuid4().hex}"
    (tmp_path / f"{name}.py").write_text(PLUGIN, encoding="utf-8")
    monkeypatch.syspath_prepend(str(tmp_path))
    yield name
    sys.modules.pop(name, None)
    for undo, what in ((unregister_format, "upper"), (unregister_op, "double")):
        try:
            undo(what)
        except Exception:
            pass


def test_plugin_adds_a_format_and_an_op(plugin):
    load_plugins([plugin])
    assert "upper" in format_names()
    assert convert("a,b\nx,y\n", "csv", "upper", ["double"]) == "X Y\nX Y\n"


def test_missing_plugin():
    with pytest.raises(PluginError) as e:
        load_plugins(["no_such_plugin_module_here"])
    assert e.value.module == "no_such_plugin_module_here"
    assert str(e.value).startswith("plugin no_such_plugin_module_here: ")
