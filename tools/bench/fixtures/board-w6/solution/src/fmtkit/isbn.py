"""ISBN-10 and ISBN-13 check digits."""


def _clean(s: str) -> str:
    return s.replace("-", "")


def isbn10_valid(s: str) -> bool:
    s = _clean(s)
    if len(s) != 10 or not s[:9].isdigit() or not (s[9].isdigit() or s[9] == "X"):
        return False
    values = [int(c) for c in s[:9]] + [10 if s[9] == "X" else int(s[9])]
    return sum((10 - i) * v for i, v in enumerate(values)) % 11 == 0


def _isbn13_check(first12: str) -> int:
    total = sum(int(c) * (1 if i % 2 == 0 else 3) for i, c in enumerate(first12))
    return (10 - total % 10) % 10


def isbn13_valid(s: str) -> bool:
    s = _clean(s)
    if len(s) != 13 or not s.isascii() or not s.isdigit():
        return False
    return _isbn13_check(s[:12]) == int(s[12])


def isbn10_to_13(s: str) -> str:
    if not isbn10_valid(s):
        raise ValueError(f"not a valid ISBN-10: {s}")
    first12 = "978" + _clean(s)[:9]
    return first12 + str(_isbn13_check(first12))
