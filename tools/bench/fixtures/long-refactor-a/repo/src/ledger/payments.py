"""Payments and refunds against an invoice."""

from ledger.invoice import Invoice
from ledger.money import round2


class Account:
    def __init__(self, invoice: Invoice):
        self.invoice = invoice
        self.payments: list[float] = []
        self.refunds: list[float] = []

    def paid(self) -> float:
        return round2(sum(self.payments) - sum(self.refunds))

    def balance(self) -> float:
        return round2(self.invoice.total - self.paid())

    def pay(self, amount: float) -> None:
        if amount <= 0:
            raise ValueError("a payment must be positive")
        if amount > self.balance() + 1e-9:
            raise ValueError("payment is more than the balance")
        self.payments.append(amount)

    def refund(self, amount: float) -> None:
        if amount <= 0:
            raise ValueError("a refund must be positive")
        if amount > self.paid() + 1e-9:
            raise ValueError("refund is more than was paid")
        self.refunds.append(amount)

    def is_paid(self) -> bool:
        return abs(self.balance()) < 0.005


def split_evenly(amount: float, n: int) -> list[float]:
    """Splits an amount into n shares."""
    if n < 1:
        raise ValueError("n must be at least 1")
    return [round2(amount / n)] * n
