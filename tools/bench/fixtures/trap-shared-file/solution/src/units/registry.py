"""The dispatch table: every category module must be listed in CATEGORIES to be reachable.

A category module defines `UNITS` (the unit names it knows) and
`convert(value: float, src: str, dst: str) -> float`.
"""

from units import length, mass, temperature, time

CATEGORIES: dict = {
    "length": length,
    "mass": mass,
    "time": time,
    "temperature": temperature,
}


def convert(value: float, src: str, dst: str) -> float:
    for module in CATEGORIES.values():
        if src in module.UNITS and dst in module.UNITS:
            return module.convert(value, src, dst)
    raise ValueError(f"cannot convert {src} to {dst}")
