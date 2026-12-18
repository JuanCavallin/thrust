"""Sales tax by region."""

from ledger.money import round2

RATES = {"CA": 0.0725, "NY": 0.04, "TX": 0.0625, "OR": 0.0}


def rate_for(region: str) -> float:
    if region not in RATES:
        raise ValueError(f"unknown region {region}")
    return RATES[region]


def tax_for(amount: float, region: str) -> float:
    return round2(amount * rate_for(region))
