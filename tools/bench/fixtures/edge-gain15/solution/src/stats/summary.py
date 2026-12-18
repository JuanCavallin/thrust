"""One summary dict over all the statistics."""

from stats.center import mean, median
from stats.hist import histogram
from stats.rank import percentile
from stats.spread import stdev


def summarize(xs: list[float], bins: int = 4) -> dict:
    if len(xs) < 2:
        raise ValueError("summarize needs at least two values")
    return {
        "n": len(xs),
        "mean": mean(xs),
        "median": median(xs),
        "stdev": stdev(xs),
        "p90": percentile(xs, 90),
        "min": min(xs),
        "max": max(xs),
        "histogram": histogram(xs, bins),
    }
