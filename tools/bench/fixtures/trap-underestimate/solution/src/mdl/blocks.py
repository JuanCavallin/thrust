"""Splits Markdown text into heading, paragraph, list and code blocks."""

import re

HEADING = re.compile(r"(#{1,6}) (.*)")


def parse_blocks(text: str) -> list[tuple]:
    blocks: list[tuple] = []
    para: list[str] = []
    items: list[str] = []

    def flush() -> None:
        if para:
            blocks.append(("para", " ".join(para)))
            para.clear()
        if items:
            blocks.append(("list", list(items)))
            items.clear()

    lines = text.split("\n")
    i = 0
    while i < len(lines):
        line = lines[i].rstrip()
        i += 1
        heading = HEADING.fullmatch(line)
        if line == "```":
            flush()
            body = []
            while i < len(lines) and lines[i].rstrip() != "```":
                body.append(lines[i])
                i += 1
            if i == len(lines):
                raise ValueError("unterminated code fence")
            i += 1
            blocks.append(("code", "\n".join(body)))
        elif heading:
            flush()
            blocks.append(("heading", len(heading.group(1)), heading.group(2).strip()))
        elif line.startswith("- "):
            if para:
                flush()
            items.append(line[2:].strip())
        elif not line.strip():
            flush()
        else:
            if items:
                flush()
            para.append(line.strip())
    flush()
    return blocks
