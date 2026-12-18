"""Temperature units C, F and K, through kelvin."""

UNITS = {"C", "F", "K"}

TO_K = {"C": lambda v: v + 273.15, "F": lambda v: (v - 32) * 5 / 9 + 273.15, "K": lambda v: v}
FROM_K = {"C": lambda k: k - 273.15, "F": lambda k: (k - 273.15) * 9 / 5 + 32, "K": lambda k: k}


def convert(value: float, src: str, dst: str) -> float:
    if src not in UNITS or dst not in UNITS:
        raise ValueError(f"unknown temperature unit in {src} -> {dst}")
    kelvin = TO_K[src](value)
    if kelvin < 0:
        raise ValueError("below absolute zero")
    return FROM_K[dst](kelvin)
