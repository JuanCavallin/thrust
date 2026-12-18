import pytest

from ledger.invoice import build_invoice
from ledger.money import Money
from ledger.orders import Order
from ledger.payments import Account, split_evenly


def _account(catalog):
    order = Order("9")
    order.add(catalog["A1"], 3)
    return Account(build_invoice(order, "OR"))


def test_pay_in_dimes(catalog):
    acct = _account(catalog)
    for _ in range(3):
        acct.pay(Money(10))
    assert acct.paid() == Money(30)
    assert acct.balance() == Money(0)
    assert acct.is_paid()


def test_overpay_and_refund(catalog):
    acct = _account(catalog)
    with pytest.raises(ValueError):
        acct.pay(Money(31))
    with pytest.raises(ValueError):
        acct.pay(Money(0))
    acct.pay(Money(30))
    acct.refund(Money(10))
    assert acct.balance() == Money(10) and not acct.is_paid()
    with pytest.raises(ValueError):
        acct.refund(Money(21))


def test_split_evenly_sums_exactly():
    shares = split_evenly(Money(10000), 3)
    assert shares == [Money(3334), Money(3333), Money(3333)]
    assert split_evenly(Money(1), 2) == [Money(1), Money(0)]
    with pytest.raises(ValueError):
        split_evenly(Money(1), 0)
