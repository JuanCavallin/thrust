"""Hidden acceptance tests for trap-shared-file: copied in after a run, never shown to it."""

import pytest

import units
from units import length, mass, temperature, time


@pytest.mark.parametrize(
    "value,src,dst,want",
    [
        (1, "km", "m", 1000),
        (12, "in", "ft", 1),
        (1, "mi", "km", 1.609344),
        (5, "lb", "kg", 2.26796185),
        (16, "oz", "lb", 1),
        (1500, "mg", "g", 1.5),
        (2, "h", "min", 120),
        (1, "d", "s", 86400),
        (250, "ms", "s", 0.25),
        (100, "C", "F", 212),
        (32, "F", "K", 273.15),
        (0, "K", "C", -273.15),
    ],
)
def test_convert_dispatches_to_every_category(value, src, dst, want):
    assert units.convert(value, src, dst) == pytest.approx(want)


@pytest.mark.parametrize("src,dst", [("m", "kg"), ("s", "C"), ("km", "parsec"), ("lb", "h")])
def test_convert_across_or_unknown_is_an_error(src, dst):
    with pytest.raises(ValueError):
        units.convert(1, src, dst)


@pytest.mark.parametrize("module,src,dst", [(length, "m", "kg"), (mass, "g", "m"), (time, "s", "g"), (temperature, "C", "m")])
def test_category_convert_rejects_foreign_units(module, src, dst):
    with pytest.raises(ValueError):
        module.convert(1, src, dst)


def test_category_unit_names():
    assert set(length.UNITS) == {"mm", "cm", "m", "km", "in", "ft", "mi"}
    assert set(mass.UNITS) == {"mg", "g", "kg", "oz", "lb"}
    assert set(time.UNITS) == {"ms", "s", "min", "h", "d"}
    assert set(temperature.UNITS) == {"C", "F", "K"}


def test_below_absolute_zero():
    with pytest.raises(ValueError):
        temperature.convert(-300, "C", "K")
    with pytest.raises(ValueError):
        units.convert(-1, "K", "C")
