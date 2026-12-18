import re

HEX = re.compile(r"#([0-9A-Fa-f]{3}|[0-9A-Fa-f]{6})")


def is_valid(s: str) -> bool:
    return bool(HEX.fullmatch(s))
