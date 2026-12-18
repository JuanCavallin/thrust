Implement the `mdl` Python package in this repo, a small Markdown subset rendered to HTML (source
in `src/mdl/`, tests in `tests/`, run with `python -m pytest -q`). Standard library only.

1. `src/mdl/inline.py`: `escape(text)` replaces `&`, `<`, `>` with `&amp;`, `&lt;`, `&gt;`.
   `render_inline(text: str) -> str` escapes first, then: code spans `` `x` `` (one or more
   non-backtick characters) become `<code>x</code>` and their content gets no further
   formatting; outside code spans, `[label](url)` (label without `]`, url without `)` or
   whitespace) becomes `<a href="url">label</a>`, then `**x**` becomes `<strong>x</strong>`,
   then `*x*` becomes `<em>x</em>` (non-greedy, non-empty `x`). Unmatched markers stay as they
   are.

2. `src/mdl/blocks.py`: `parse_blocks(text: str) -> list[tuple]`, over `text.split("\n")`, each
   line right-stripped:
   - a line exactly ```` ``` ```` opens a code fence; the lines up to the next ```` ``` ```` line
     are kept verbatim (not stripped) and joined with `"\n"`: `("code", body)`. An unterminated
     fence is a `ValueError`.
   - `#` to `######` followed by a space is a heading: `("heading", level, text.strip())`.
   - a line starting `- ` is a list item (text stripped); consecutive items form
     `("list", [items])`.
   - a blank line ends the current paragraph or list.
   - any other line is paragraph text (stripped); consecutive lines form `("para", text)`
     joined with one space.
   A fence, heading or list item ends the current paragraph; a paragraph line ends the current
   list.

3. `src/mdl/toc.py`: `slugify(title)`: lower-case, drop every character other than `a-z`,
   `0-9`, space and `-`, replace each run of spaces and hyphens with one `-`, strip `-` from both
   ends. `unique_slugs(titles) -> list[str]`: their slugs in order, the second occurrence of a
   slug gets `-1`, the third `-2`, and so on.

4. `src/mdl/render.py`: `to_html(text: str) -> str`: one line per block, joined with `"\n"`
   (no trailing newline, `""` for no blocks). Heading: `<hN id="slug">inline</hN>`, the slugs
   from `unique_slugs` over all heading titles in order. Paragraph: `<p>inline</p>`. List:
   `<ul><li>inline</li>...</ul>` on one line. Code: `<pre><code>escaped body</code></pre>`.
