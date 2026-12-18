from decimal import Decimal

import pytest

from ledger.discounts import apply_coupon, buy_x_get_y, fixed_off, percent_off
from ledger.money import Money
from ledger.orders import Order


@pytest.mark.parametrize("cents,pct,want", [(1999, 15, 300), (1000, "7.5", 75), (333, Decimal("50"), 167), (500, 0, 0),
                                            (500, 100, 500)])
def test_percent_off(cents, pct, want):
    assert percent_off(Money(cents), pct) == Money(want)


def test_percent_off_range():
    with pytest.raises(ValueError):
        percent_off(Money(100), 101)


def test_fixed_off_caps_at_amount():
    assert fixed_off(Money(300), Money(500)) == Money(300)
    assert fixed_off(Money(900), Money(500)) == Money(500)
    with pytest.raises(ValueError):
        fixed_off(Money(900), Money(-1))


def test_buy_x_get_y(catalog):
    order = Order("1")
    order.add(catalog["C3"], 7)
    assert buy_x_get_y(order.lines[0], 2, 1) == Money(3998)


def test_coupons(catalog):
    order = Order("1")
    order.add(catalog["C3"], 1)
    order.add(catalog["A1"], 3)
    assert apply_coupon(order, "SAVE10") == Money(203)
    assert apply_coupon(order, "HALF") == Money(1015)
    assert apply_coupon(order, "TAKE5") == Money(500)
    with pytest.raises(ValueError):
        apply_coupon(order, "NOPE")
