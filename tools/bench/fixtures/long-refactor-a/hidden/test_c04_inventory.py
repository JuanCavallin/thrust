import pytest

from ledger.inventory import Inventory
from ledger.money import Money


def test_valuation_is_exact_money(catalog):
    inv = Inventory(catalog)
    inv.add("A1", 3)
    inv.add("C3", 2)
    inv.add("D4", 1)
    assert inv.value_of("A1") == Money(30)
    assert inv.valuation() == Money(30 + 3998 + 123450)


def test_empty_valuation_is_zero(catalog):
    assert Inventory(catalog).valuation() == Money(0)


def test_remove_and_low_stock(catalog):
    inv = Inventory(catalog)
    inv.add("B2", 5)
    inv.remove("B2", 2)
    assert inv.quantity("B2") == 3
    assert inv.value_of("B2") == Money(675)
    assert inv.low_stock(4) == ["A1", "B2", "C3", "D4"]
    with pytest.raises(ValueError):
        inv.remove("B2", 4)
