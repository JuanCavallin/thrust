"""Sample variance and standard deviation."""

import math


def variance(xs: list[float]) -> float:
    if len(xs) < 2:
        raise ValueError("variance needs at least two values")
    m = sum(xs) / len(xs)
    return sum((x - m) ** 2 for x in xs) / (len(xs) - 1)


def stdev(xs: list[float]) -> float:
    return math.sqrt(variance(xs))
