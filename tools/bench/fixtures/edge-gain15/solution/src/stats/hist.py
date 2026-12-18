"""Equal-width histograms."""


def histogram(xs: list[float], bins: int) -> list[int]:
    if bins < 1:
        raise ValueError("bins must be at least 1")
    if not xs:
        return [0] * bins
    lo, hi = min(xs), max(xs)
    counts = [0] * bins
    if lo == hi:
        counts[0] = len(xs)
        return counts
    width = (hi - lo) / bins
    for x in xs:
        counts[min(int((x - lo) / width), bins - 1)] += 1
    return counts
