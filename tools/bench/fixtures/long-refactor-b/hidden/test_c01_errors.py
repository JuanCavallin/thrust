import pytest

from tabular import errors as E


@pytest.mark.parametrize("name", ["ParseError", "WriteError", "UnknownFormatError", "UnknownOpError", "TransformError",
                                  "SchemaError", "RegistryError", "PluginError"])
def test_every_error_is_a_tabular_error(name):
    assert issubclass(getattr(E, name), E.TabularError)
    assert issubclass(E.TabularError, Exception) and not issubclass(E.TabularError, ValueError)


def test_messages_and_attributes():
    e = E.ParseError("csv", 3, "bad quoting")
    assert (str(e), e.format, e.line, e.message) == ("csv line 3: bad quoting", "csv", 3, "bad quoting")
    assert str(E.ParseError("kv", None, "empty input")) == "kv: empty input"
    assert str(E.WriteError("csv", "newline in value")) == "csv: newline in value"
    assert (str(E.UnknownFormatError("xml")), E.UnknownFormatError("xml").name) == ("unknown format xml", "xml")
    assert str(E.UnknownOpError("zip")) == "unknown op zip"
    t = E.TransformError("select", "no columns")
    assert (str(t), t.op) == ("select: no columns", "select")
    s = E.SchemaError(["a", "b"])
    assert (str(s), s.problems) == ("schema: a; b", ["a", "b"])
    p = E.PluginError("mod", "cannot import")
    assert (str(p), p.module) == ("plugin mod: cannot import", "mod")
