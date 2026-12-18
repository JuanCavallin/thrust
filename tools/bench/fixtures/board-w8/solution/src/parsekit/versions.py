"""Dotted numeric version comparison."""


def _parts(v: str) -> list[int]:
    parts = v.split(".")
    if any(not p.isascii() or not p.isdigit() for p in parts):
        raise ValueError(f"not a dotted numeric version: {v!r}")
    return [int(p) for p in parts]


def compare_versions(a: str, b: str) -> int:
    pa, pb = _parts(a), _parts(b)
    width = max(len(pa), len(pb))
    pa += [0] * (width - len(pa))
    pb += [0] * (width - len(pb))
    return (pa > pb) - (pa < pb)
