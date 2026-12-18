"""Splits config text into numbered, meaningful lines."""


def split_lines(text: str) -> list[tuple[int, str]]:
    out = []
    for number, raw in enumerate(text.splitlines(), start=1):
        line = raw.strip()
        if not line or line[0] in "#;":
            continue
        out.append((number, line))
    return out
