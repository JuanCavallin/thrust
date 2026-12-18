import pytest

from ledger.invoice import build_invoice, render
from ledger.money import Money
from ledger.orders import Order


def _order(catalog):
    order = Order("42")
    order.add(catalog["A1"], 3)
    order.add(catalog["C3"], 1)
    order.add(catalog["D4"], 1)
    return order


def test_fields_are_money(catalog):
    inv = build_invoice(_order(catalog), "CA", Money(1029))
    assert inv.subtotal == Money(125479)
    assert inv.discount == Money(1029)
    assert inv.tax == Money(9023)
    assert inv.total == Money(133473)


def test_default_discount_is_zero(catalog):
    inv = build_invoice(_order(catalog), "OR")
    assert inv.discount == Money(0) and inv.total == inv.subtotal


def test_discount_validation(catalog):
    with pytest.raises(ValueError):
        build_invoice(_order(catalog), "OR", Money(-1))
    with pytest.raises(ValueError):
        build_invoice(_order(catalog), "OR", Money(125480))
    with pytest.raises(TypeError):
        build_invoice(_order(catalog), "OR", 1.0)


def test_render(catalog):
    text = render(build_invoice(_order(catalog), "CA", Money(1029)))
    assert text == (
        "Invoice 42 (CA)\n"
        "  Apple x3: $0.30\n"
        "  Cheese x1: $19.99\n"
        "  Desk x1: $1,234.50\n"
        "Subtotal: $1,254.79\n"
        "Discount: -$10.29\n"
        "Tax: $90.23\n"
        "Total: $1,334.73\n"
    )
