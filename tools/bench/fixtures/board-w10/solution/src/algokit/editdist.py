"""Levenshtein edit distance."""


def distance(a: str, b: str) -> int:
    prev = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        cur = [i]
        for j, cb in enumerate(b, 1):
            cur.append(min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (ca != cb)))
        prev = cur
    return prev[-1]


def closest(word: str, candidates: list[str]) -> str | None:
    best = None
    best_d = 0
    for c in candidates:
        d = distance(word, c)
        if best is None or d < best_d:
            best, best_d = c, d
    return best
