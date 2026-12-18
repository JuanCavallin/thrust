"""Hex colour strings."""

import re


def parse_hex(s: str) -> tuple[int, int, int]:
    if re.fullmatch(r"#[0-9a-fA-F]{3}", s):
        return tuple(int(c * 2, 16) for c in s[1:])
    if re.fullmatch(r"#[0-9a-fA-F]{6}", s):
        return tuple(int(s[i : i + 2], 16) for i in (1, 3, 5))
    raise ValueError(f"not a hex colour: {s!r}")


def to_hex(r: int, g: int, b: int) -> str:
    for c in (r, g, b):
        if not 0 <= c <= 255:
            raise ValueError(f"channel out of range: {c}")
    return f"#{r:02x}{g:02x}{b:02x}"
