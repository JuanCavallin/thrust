"""Headline-style title case."""

SMALL = {"a", "an", "and", "as", "at", "but", "by", "for", "in", "of", "on", "or", "the", "to"}


def title_case(text: str) -> str:
    words = text.split()
    out = []
    for i, word in enumerate(words):
        lower = word.lower()
        if lower in SMALL and 0 < i < len(words) - 1:
            out.append(lower)
        else:
            out.append(word[0].upper() + word[1:].lower())
    return " ".join(out)
