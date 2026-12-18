"""Time units, as seconds per unit."""

UNITS = {"ms": 0.001, "s": 1.0, "min": 60.0, "h": 3600.0, "d": 86400.0}


def convert(value: float, src: str, dst: str) -> float:
    if src not in UNITS or dst not in UNITS:
        raise ValueError(f"unknown time unit in {src} -> {dst}")
    return value * UNITS[src] / UNITS[dst]
