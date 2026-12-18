import re

E164 = re.compile(r"\+[1-9][0-9]{7,14}")


def is_valid(s: str) -> bool:
    return bool(E164.fullmatch(s))
