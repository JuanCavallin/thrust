"""Greatest common divisor and least common multiple of many numbers."""

from math import gcd


def gcd_all(nums: list[int]) -> int:
    if not nums:
        raise ValueError("gcd_all needs at least one number")
    out = 0
    for n in nums:
        out = gcd(out, n)
    return out


def lcm_all(nums: list[int]) -> int:
    if not nums:
        raise ValueError("lcm_all needs at least one number")
    out = 1
    for n in nums:
        if n == 0:
            return 0
        out = abs(out * n) // gcd(out, n)
    return out
