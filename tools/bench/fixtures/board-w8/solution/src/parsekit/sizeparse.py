"""Human size strings to byte counts."""

import re

FACTORS = {"": 1, "B": 1, "K": 1024, "KB": 1024, "M": 1024**2, "MB": 1024**2, "G": 1024**3, "GB": 1024**3}


def parse_size(s: str) -> int:
    m = re.fullmatch(r"([0-9]+)([A-Za-z]*)", s)
    if not m or m.group(2).upper() not in FACTORS:
        raise ValueError(f"not a size: {s!r}")
    return int(m.group(1)) * FACTORS[m.group(2).upper()]
