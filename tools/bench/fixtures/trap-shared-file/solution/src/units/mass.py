"""Mass units, as grams per unit."""

UNITS = {"mg": 0.001, "g": 1.0, "kg": 1000.0, "oz": 28.349523125, "lb": 453.59237}


def convert(value: float, src: str, dst: str) -> float:
    if src not in UNITS or dst not in UNITS:
        raise ValueError(f"unknown mass unit in {src} -> {dst}")
    return value * UNITS[src] / UNITS[dst]
