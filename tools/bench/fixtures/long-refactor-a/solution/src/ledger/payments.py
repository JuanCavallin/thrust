"""Payments and refunds against an invoice."""

from ledger.invoice import Invoice
from ledger.money import ZERO, Money, total


class Account:
    def __init__(self, invoice: Invoice):
        self.invoice = invoice
        self.payments: list[Money] = []
        self.refunds: list[Money] = []

    def paid(self) -> Money:
        return total(self.payments) - total(self.refunds)

    def balance(self) -> Money:
        return self.invoice.total - self.paid()

    def pay(self, amount: Money) -> None:
        if amount <= ZERO:
            raise ValueError("a payment must be positive")
        if amount > self.balance():
            raise ValueError("payment is more than the balance")
        self.payments.append(amount)

    def refund(self, amount: Money) -> None:
        if amount <= ZERO:
            raise ValueError("a refund must be positive")
        if amount > self.paid():
            raise ValueError("refund is more than was paid")
        self.refunds.append(amount)

    def is_paid(self) -> bool:
        return self.balance() == ZERO


def split_evenly(amount: Money, n: int) -> list[Money]:
    """Splits an amount into n shares that sum to it exactly, larger shares first."""
    if n < 1:
        raise ValueError("n must be at least 1")
    return amount.allocate(n)
