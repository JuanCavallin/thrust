"""Mean and median."""


def _need(xs: list[float]) -> None:
    if not xs:
        raise ValueError("empty data")


def mean(xs: list[float]) -> float:
    _need(xs)
    return sum(xs) / len(xs)


def median(xs: list[float]) -> float:
    _need(xs)
    s = sorted(xs)
    mid = len(s) // 2
    return float(s[mid]) if len(s) % 2 else (s[mid - 1] + s[mid]) / 2
