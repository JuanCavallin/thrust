"""Length units, as metres per unit."""

UNITS = {"mm": 0.001, "cm": 0.01, "m": 1.0, "km": 1000.0, "in": 0.0254, "ft": 0.3048, "mi": 1609.344}


def convert(value: float, src: str, dst: str) -> float:
    if src not in UNITS or dst not in UNITS:
        raise ValueError(f"unknown length unit in {src} -> {dst}")
    return value * UNITS[src] / UNITS[dst]
