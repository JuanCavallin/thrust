"""URL query strings."""

from urllib.parse import unquote_plus


def parse_query(s: str) -> dict[str, list[str]]:
    if s.startswith("?"):
        s = s[1:]
    out: dict[str, list[str]] = {}
    for piece in s.split("&"):
        if not piece:
            continue
        key, _, value = piece.partition("=")
        out.setdefault(unquote_plus(key), []).append(unquote_plus(value))
    return out
