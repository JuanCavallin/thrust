"""Sales tax by region."""

from decimal import Decimal

from ledger.money import Money

RATES = {"CA": Decimal("0.0725"), "NY": Decimal("0.04"), "TX": Decimal("0.0625"), "OR": Decimal("0")}


def rate_for(region: str) -> Decimal:
    if region not in RATES:
        raise ValueError(f"unknown region {region}")
    return RATES[region]


def tax_for(amount: Money, region: str) -> Money:
    return amount.multiply(rate_for(region))
