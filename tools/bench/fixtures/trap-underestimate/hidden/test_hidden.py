"""Hidden acceptance tests for trap-underestimate: copied in after a run, never shown to it."""

import pytest

from mdl.blocks import parse_blocks
from mdl.inline import render_inline
from mdl.render import to_html
from mdl.toc import slugify, unique_slugs


@pytest.mark.parametrize(
    "text,want",
    [
        ("plain", "plain"),
        ("a < b & c > d", "a &lt; b &amp; c &gt; d"),
        ("**bold** and *em*", "<strong>bold</strong> and <em>em</em>"),
        ("see [docs](http://x.org/a?b=1)", 'see <a href="http://x.org/a?b=1">docs</a>'),
        ("`a *b* <c>`", "<code>a *b* &lt;c&gt;</code>"),
        ("*x* `*y*` *z*", "<em>x</em> <code>*y*</code> <em>z</em>"),
        ("2 * 3 = 6 and [x](a b)", "2 * 3 = 6 and [x](a b)"),
        ("[**go**](u)", '<a href="u"><strong>go</strong></a>'),
    ],
)
def test_render_inline(text, want):
    assert render_inline(text) == want


def test_blocks_headings_paras_lists():
    text = "# Title\nfirst line\n  second line\n\n- one\n-  two\n## Sub  \ntext"
    assert parse_blocks(text) == [
        ("heading", 1, "Title"),
        ("para", "first line second line"),
        ("list", ["one", "two"]),
        ("heading", 2, "Sub"),
        ("para", "text"),
    ]


def test_blocks_paragraph_then_list_then_paragraph():
    assert parse_blocks("para\n- item\nafter") == [("para", "para"), ("list", ["item"]), ("para", "after")]


def test_blocks_not_headings():
    assert parse_blocks("#nospace\n####### seven") == [("para", "#nospace ####### seven")]


def test_blocks_code_fence_verbatim():
    text = "intro\n```\n# not a heading\n  - kept  \n```\nend"
    assert parse_blocks(text) == [("para", "intro"), ("code", "# not a heading\n  - kept  "), ("para", "end")]


def test_blocks_unterminated_fence():
    with pytest.raises(ValueError):
        parse_blocks("```\ncode")


def test_blocks_empty():
    assert parse_blocks("") == []
    assert parse_blocks("\n\n") == []


@pytest.mark.parametrize(
    "title,want",
    [("Hello, World!", "hello-world"), ("  A -- B  ", "a-b"), ("Step 2: Install", "step-2-install"), ("???", "")],
)
def test_slugify(title, want):
    assert slugify(title) == want


def test_unique_slugs():
    assert unique_slugs(["Intro", "Usage", "Intro", "intro!", "Usage"]) == ["intro", "usage", "intro-1", "intro-2", "usage-1"]


def test_to_html_document():
    text = "# Intro\nHello *world*.\n\n- a & b\n- `c`\n\n```\n<raw>\n```\n## Intro"
    assert to_html(text) == "\n".join(
        [
            '<h1 id="intro">Intro</h1>',
            "<p>Hello <em>world</em>.</p>",
            "<ul><li>a &amp; b</li><li><code>c</code></li></ul>",
            "<pre><code>&lt;raw&gt;</code></pre>",
            '<h2 id="intro-1">Intro</h2>',
        ]
    )


def test_to_html_heading_inline_and_empty():
    assert to_html("### **Big** news") == '<h3 id="big-news"><strong>Big</strong> news</h3>'
    assert to_html("") == ""
