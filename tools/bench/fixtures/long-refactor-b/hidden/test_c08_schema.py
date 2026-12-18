import pytest

from tabular.errors import SchemaError
from tabular.schema import check_schema, parse_schema
from tabular.table import Table


def test_parse_schema():
    assert parse_schema("a:int, b:str?") == {"a": ("int", True), "b": ("str", False)}


@pytest.mark.parametrize("spec,msg", [("a", "schema: bad entry 'a'"), ("a:date", "schema: unknown type date")])
def test_parse_schema_errors(spec, msg):
    with pytest.raises(SchemaError) as e:
        parse_schema(spec)
    assert str(e.value) == msg


def test_check_schema():
    t = Table(["a", "b"], [["1", "true"], ["x", ""], ["", "maybe"]])
    assert check_schema(t, {"a": ("str", False)}) is None
    with pytest.raises(SchemaError) as e:
        check_schema(t, {"a": ("int", True), "b": ("bool", False), "c": ("str", True)})
    assert e.value.problems == ["missing column c", "row 2: a: expected int, got 'x'", "row 3: a: required",
                                "row 3: b: expected bool, got 'maybe'"]
