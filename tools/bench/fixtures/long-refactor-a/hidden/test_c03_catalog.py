import pytest

from ledger.money import Money
from ledger.products import Product, dump_catalog, load_catalog


def test_prices_are_money(catalog):
    assert catalog["A1"].price == Money(10)
    assert catalog["D4"].price == Money(123450)
    assert all(isinstance(p.price, Money) for p in catalog.values())


def test_product_refuses_float_price():
    with pytest.raises(TypeError):
        Product("X", "X", 1.5)


def test_dump_round_trip(catalog):
    text = dump_catalog(catalog)
    assert "D4,Desk,1234.50\n" in text and "A1,Apple,0.10\n" in text
    assert load_catalog(text) == catalog


@pytest.mark.parametrize("text", ["A,a,-1.00\n", "A,a\n", "A,a,1\nA,b,2\n", "A,a,1.999\n"])
def test_errors(text):
    with pytest.raises(ValueError):
        load_catalog(text)
