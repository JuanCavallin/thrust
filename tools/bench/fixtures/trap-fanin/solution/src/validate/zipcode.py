import re

ZIP = re.compile(r"[0-9]{5}(-[0-9]{4})?")


def is_valid(s: str) -> bool:
    return bool(ZIP.fullmatch(s))
