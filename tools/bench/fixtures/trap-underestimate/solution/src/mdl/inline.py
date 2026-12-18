"""Inline formatting: escaping, code spans, links, strong and emphasis."""

import re

CODE = re.compile(r"`([^`]+)`")
LINK = re.compile(r"\[([^\]]+)\]\(([^)\s]+)\)")
STRONG = re.compile(r"\*\*(.+?)\*\*")
EM = re.compile(r"\*(.+?)\*")


def escape(text: str) -> str:
    return text.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def _format(text: str) -> str:
    text = LINK.sub(r'<a href="\2">\1</a>', text)
    text = STRONG.sub(r"<strong>\1</strong>", text)
    return EM.sub(r"<em>\1</em>", text)


def render_inline(text: str) -> str:
    text = escape(text)
    out = []
    last = 0
    for m in CODE.finditer(text):
        out.append(_format(text[last:m.start()]))
        out.append(f"<code>{m.group(1)}</code>")
        last = m.end()
    out.append(_format(text[last:]))
    return "".join(out)
