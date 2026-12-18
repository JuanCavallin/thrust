"""Heading slugs, unique within a document."""

import re


def slugify(title: str) -> str:
    kept = re.sub(r"[^a-z0-9 -]", "", title.lower())
    return re.sub(r"[ -]+", "-", kept).strip("-")


def unique_slugs(titles: list[str]) -> list[str]:
    seen: dict[str, int] = {}
    out = []
    for title in titles:
        slug = slugify(title)
        n = seen.get(slug, 0)
        out.append(slug if n == 0 else f"{slug}-{n}")
        seen[slug] = n + 1
    return out
