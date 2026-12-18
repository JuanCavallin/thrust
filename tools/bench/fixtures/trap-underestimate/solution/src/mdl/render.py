"""Markdown text to HTML, one block per line."""

from mdl.blocks import parse_blocks
from mdl.inline import escape, render_inline
from mdl.toc import unique_slugs


def to_html(text: str) -> str:
    blocks = parse_blocks(text)
    slugs = iter(unique_slugs([b[2] for b in blocks if b[0] == "heading"]))
    out = []
    for block in blocks:
        kind = block[0]
        if kind == "heading":
            level, title = block[1], block[2]
            out.append(f'<h{level} id="{next(slugs)}">{render_inline(title)}</h{level}>')
        elif kind == "para":
            out.append(f"<p>{render_inline(block[1])}</p>")
        elif kind == "list":
            items = "".join(f"<li>{render_inline(item)}</li>" for item in block[1])
            out.append(f"<ul>{items}</ul>")
        else:
            out.append(f"<pre><code>{escape(block[1])}</code></pre>")
    return "\n".join(out)
