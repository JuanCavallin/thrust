"""Matrices as lists of rows."""


def _shape(m: list[list[float]]) -> tuple[int, int]:
    if not m:
        return 0, 0
    width = len(m[0])
    if width == 0 or any(len(row) != width for row in m):
        raise ValueError("rows must be non-empty and of equal length")
    return len(m), width


def transpose(m: list[list[float]]) -> list[list[float]]:
    rows, cols = _shape(m)
    return [[m[r][c] for r in range(rows)] for c in range(cols)]


def matmul(a: list[list[float]], b: list[list[float]]) -> list[list[float]]:
    ar, ac = _shape(a)
    br, bc = _shape(b)
    if ar == 0 or br == 0 or ac != br:
        raise ValueError(f"cannot multiply {ar}x{ac} by {br}x{bc}")
    return [[sum(a[i][k] * b[k][j] for k in range(ac)) for j in range(bc)] for i in range(ar)]
