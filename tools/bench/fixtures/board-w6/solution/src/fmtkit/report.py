"""A ranked listing of file sizes."""

from fmtkit.ordinal import ordinal
from fmtkit.sizes import format_bytes


def size_report(files: dict[str, int]) -> list[str]:
    ranked = sorted(files.items(), key=lambda item: (-item[1], item[0]))
    return [f"{ordinal(i)}: {name} ({format_bytes(size)})" for i, (name, size) in enumerate(ranked, 1)]
