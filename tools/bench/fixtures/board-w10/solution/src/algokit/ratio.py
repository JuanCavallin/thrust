"""Fractions in lowest terms, as text."""

from math import gcd


def simplify(num: int, den: int) -> str:
    if den == 0:
        raise ValueError("zero denominator")
    if den < 0:
        num, den = -num, -den
    g = gcd(num, den)
    num, den = num // g, den // g
    return str(num) if den == 1 else f"{num}/{den}"
