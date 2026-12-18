def clamp(x: float, lo: float, hi: float) -> float:
    if lo > hi:
        raise ValueError(f"lo {lo} is above hi {hi}")
    return min(max(x, lo), hi)
