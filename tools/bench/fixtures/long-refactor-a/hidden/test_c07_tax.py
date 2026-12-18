from decimal import Decimal

import pytest

from ledger.money import Money
from ledger.tax import rate_for, tax_for


def test_rates_are_decimal():
    assert rate_for("CA") == Decimal("0.0725")
    assert isinstance(rate_for("OR"), Decimal)


@pytest.mark.parametrize("cents,region,want", [(1000, "CA", 73), (1000, "TX", 63), (1999, "NY", 80), (12345, "OR", 0),
                                               (20000, "CA", 1450)])
def test_tax_rounds_half_up(cents, region, want):
    assert tax_for(Money(cents), region) == Money(want)


def test_unknown_region():
    with pytest.raises(ValueError):
        tax_for(Money(100), "ZZ")
