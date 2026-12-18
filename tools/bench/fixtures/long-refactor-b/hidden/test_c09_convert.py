import pytest

from tabular.convert import convert, read, write
from tabular.errors import ParseError, SchemaError, TabularError, TransformError, UnknownFormatError

CSV = "name,age\nAnn,31\nBo,9\nCy,40\n"


def test_convert_returns_text():
    out = convert(CSV, "csv", "kv", ["sort:-age", "limit:2", "select:name"])
    assert out == "name = Cy\n\nname = Ann\n"


def test_read_and_write():
    t = read(CSV, "csv")
    assert write(t, "tsv") == "name\tage\nAnn\t31\nBo\t9\nCy\t40\n"


def test_schema_runs_before_ops():
    with pytest.raises(SchemaError):
        convert(CSV, "csv", "csv", ["select:name"], {"age": ("bool", True)})


@pytest.mark.parametrize("args,cls", [(("x,\"\n", "csv", "kv"), ParseError), ((CSV, "xml", "kv"), UnknownFormatError),
                                      ((CSV, "csv", "xml"), UnknownFormatError), ((CSV, "csv", "kv", ["select:q"]), TransformError)])
def test_typed_errors(args, cls):
    with pytest.raises(cls):
        convert(*args)
    assert issubclass(cls, TabularError)
