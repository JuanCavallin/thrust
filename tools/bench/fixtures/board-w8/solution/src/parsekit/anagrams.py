"""Grouping words that are anagrams of each other."""


def group_anagrams(words: list[str]) -> list[list[str]]:
    groups: dict[str, list[str]] = {}
    for word in words:
        key = "".join(sorted(c for c in word.lower() if c.isalpha()))
        groups.setdefault(key, []).append(word)
    return list(groups.values())
