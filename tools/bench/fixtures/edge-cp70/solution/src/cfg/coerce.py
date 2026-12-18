"""Turns config strings into booleans and lists."""

TRUE = {"true", "yes", "on", "1"}
FALSE = {"false", "no", "off", "0"}


def to_bool(s: str) -> bool:
    word = s.strip().lower()
    if word in TRUE:
        return True
    if word in FALSE:
        return False
    raise ValueError(f"not a boolean: {s!r}")


def to_list(s: str) -> list[str]:
    return [part.strip() for part in s.split(",") if part.strip()]
