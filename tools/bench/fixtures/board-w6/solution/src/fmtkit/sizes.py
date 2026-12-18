"""Byte counts in binary units."""

UNITS = ["B", "KiB", "MiB", "GiB", "TiB"]


def format_bytes(n: int) -> str:
    if n < 0:
        raise ValueError(f"negative size: {n}")
    if n < 1024:
        return f"{n} B"
    k = 0
    while k + 1 < len(UNITS) and n >= 1024 ** (k + 1):
        k += 1
    return f"{n / 1024 ** k:.1f} {UNITS[k]}"
