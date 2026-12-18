import pytest

from todo.errors import MigrationError, StoreError, UnsupportedVersionError
from todo.migrate import CURRENT, detect_version


def test_detect(v1):
    assert CURRENT == 2
    assert detect_version(v1) == 1
    assert detect_version({"version": 1, "tasks": []}) == 1
    assert detect_version({"version": 2, "tasks": {}}) == 2


@pytest.mark.parametrize("version", [3, 0, "2", None])
def test_unsupported(version):
    with pytest.raises(UnsupportedVersionError) as e:
        detect_version({"version": version})
    assert e.value.version == version


def test_not_a_dict():
    with pytest.raises(StoreError):
        detect_version([1, 2])


def test_hierarchy():
    assert issubclass(StoreError, ValueError)
    assert issubclass(UnsupportedVersionError, StoreError) and issubclass(MigrationError, StoreError)
    assert str(MigrationError(4, "bad id")) == "task 4: bad id" and MigrationError(4, "x").task_id == 4
    assert str(UnsupportedVersionError(3)) == "unsupported version 3"
