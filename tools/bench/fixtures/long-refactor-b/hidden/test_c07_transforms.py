import pytest

from tabular.errors import TransformError, UnknownOpError
from tabular.table import Table
from tabular.transforms import apply_op

T = Table(["n", "s"], [["10", "b"], ["9", "a"], ["10", "c"]])


def test_ops_return_tables():
    assert apply_op(T, "select:s").rows == [["b"], ["a"], ["c"]]
    assert apply_op(T, "rename:n=num").columns == ["num", "s"]
    assert apply_op(T, "filter:n=10").column("s") == ["b", "c"]
    assert apply_op(T, "filter:n!=10").column("s") == ["a"]
    assert apply_op(T, "sort:n").column("s") == ["a", "b", "c"]
    assert apply_op(T, "sort:-s").column("s") == ["c", "b", "a"]
    assert apply_op(T, "limit:2").column("s") == ["b", "a"]


@pytest.mark.parametrize("spec,msg", [("select:", "select: no columns"), ("select:q", "select: no column q"),
                                      ("rename:n", "rename: expected old=new"), ("rename:n=s", "rename: column s exists"),
                                      ("filter:n", "filter: expected col=value or col!=value"),
                                      ("sort:q", "sort: no column q"), ("limit:x", "limit: expected a count")])
def test_transform_errors(spec, msg):
    with pytest.raises(TransformError) as e:
        apply_op(T, spec)
    assert str(e.value) == msg and e.value.op == spec.split(":")[0]


def test_unknown_op():
    with pytest.raises(UnknownOpError):
        apply_op(T, "zip:1")
