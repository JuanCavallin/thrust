"""Discounts: each function returns the amount taken off, never more than the amount."""

from decimal import Decimal

from ledger.money import ZERO, Money
from ledger.orders import Line, Order

COUPONS = {"SAVE10": ("percent", 10), "HALF": ("percent", 50), "TAKE5": ("fixed", Money(500))}


def percent_off(amount: Money, pct) -> Money:
    if isinstance(pct, float):
        raise TypeError("percent is an int, a str or a Decimal")
    pct = Decimal(pct)
    if not 0 <= pct <= 100:
        raise ValueError("percent must be between 0 and 100")
    return amount.multiply(pct / 100)


def fixed_off(amount: Money, off: Money) -> Money:
    if off < ZERO:
        raise ValueError("a discount cannot be negative")
    return min(off, amount)


def buy_x_get_y(line: Line, x: int, y: int) -> Money:
    """Every x + y units, y are free."""
    if x < 1 or y < 1:
        raise ValueError("x and y must be at least 1")
    free = line.qty // (x + y) * y
    return line.product.price * free


def apply_coupon(order: Order, code: str) -> Money:
    if code not in COUPONS:
        raise ValueError(f"unknown coupon {code}")
    kind, value = COUPONS[code]
    subtotal = order.subtotal()
    if kind == "percent":
        return percent_off(subtotal, value)
    return fixed_off(subtotal, value)
