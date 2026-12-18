"""Amount helpers. Every amount in ledger is a float number of dollars."""


def round2(x: float) -> float:
    """Rounds dollars to cents."""
    return round(x, 2)


def parse_amount(text: str) -> float:
    """Parses "12.30", "$1,234.50", "-3" or "-$3.00" into dollars."""
    t = text.strip().replace(",", "")
    neg = t.startswith("-")
    if neg:
        t = t[1:]
    if t.startswith("$"):
        t = t[1:]
    try:
        value = float(t)
    except ValueError:
        raise ValueError(f"bad amount: {text!r}") from None
    return -value if neg else value


def fmt(x: float) -> str:
    """Formats dollars as "$1,234.50", a negative amount as "-$3.00"."""
    sign = "-" if x < 0 else ""
    return f"{sign}${abs(x):,.2f}"
