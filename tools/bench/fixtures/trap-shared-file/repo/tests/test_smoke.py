import pytest

import units


def test_unknown_units_are_rejected():
    with pytest.raises(ValueError):
        units.convert(1, "parsec", "furlong")
