"""Clockwise spiral order of a matrix."""


def spiral(m: list[list[int]]) -> list[int]:
    if m and any(len(row) != len(m[0]) for row in m):
        raise ValueError("rows must have equal length")
    out = []
    top, bottom = 0, len(m) - 1
    left, right = 0, (len(m[0]) - 1) if m else -1
    while top <= bottom and left <= right:
        out.extend(m[top][c] for c in range(left, right + 1))
        out.extend(m[r][right] for r in range(top + 1, bottom + 1))
        if top < bottom:
            out.extend(m[bottom][c] for c in range(right - 1, left - 1, -1))
        if left < right:
            out.extend(m[r][left] for r in range(bottom - 1, top, -1))
        top, bottom, left, right = top + 1, bottom - 1, left + 1, right - 1
    return out
