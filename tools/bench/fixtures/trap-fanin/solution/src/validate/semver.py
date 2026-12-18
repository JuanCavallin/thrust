import re

NUMBER = r"(0|[1-9][0-9]*)"
SEMVER = re.compile(rf"{NUMBER}\.{NUMBER}\.{NUMBER}")


def is_valid(s: str) -> bool:
    return bool(SEMVER.fullmatch(s))
