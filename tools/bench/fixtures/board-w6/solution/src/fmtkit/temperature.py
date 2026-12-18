"""Temperature conversion between Celsius, Fahrenheit and Kelvin."""


def _to_kelvin(value: float, unit: str) -> float:
    if unit == "C":
        return value + 273.15
    if unit == "F":
        return (value - 32) * 5 / 9 + 273.15
    if unit == "K":
        return value
    raise ValueError(f"unknown unit: {unit}")


def convert(value: float, from_unit: str, to_unit: str) -> float:
    kelvin = _to_kelvin(value, from_unit)
    if to_unit not in ("C", "F", "K"):
        raise ValueError(f"unknown unit: {to_unit}")
    if kelvin < -1e-9:
        raise ValueError(f"below absolute zero: {value} {from_unit}")
    if to_unit == "C":
        return kelvin - 273.15
    if to_unit == "F":
        return (kelvin - 273.15) * 9 / 5 + 32
    return kelvin
