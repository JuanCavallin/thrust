"""English ordinal suffixes."""


def ordinal(n: int) -> str:
    if n < 0:
        raise ValueError(f"negative number: {n}")
    if n % 100 in (11, 12, 13):
        suffix = "th"
    else:
        suffix = {1: "st", 2: "nd", 3: "rd"}.get(n % 10, "th")
    return f"{n}{suffix}"
