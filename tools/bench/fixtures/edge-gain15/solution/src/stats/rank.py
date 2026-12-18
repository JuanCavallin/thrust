"""Percentiles by linear interpolation between closest ranks."""


def percentile(xs: list[float], p: float) -> float:
    if not xs:
        raise ValueError("empty data")
    if not 0 <= p <= 100:
        raise ValueError("p must be in [0, 100]")
    s = sorted(xs)
    pos = (len(s) - 1) * p / 100
    lo = int(pos)
    hi = min(lo + 1, len(s) - 1)
    return s[lo] + (s[hi] - s[lo]) * (pos - lo)
