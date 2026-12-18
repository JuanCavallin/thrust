Implement the `cfg` Python package in this repo (source in `src/cfg/`, tests in `tests/`, run
with `python -m pytest -q`). Standard library only. Every "error" below is a `ValueError`.

1. `src/cfg/lines.py`: `split_lines(text: str) -> list[tuple[int, str]]`. Split with
   `text.splitlines()`, number lines from 1, strip each line, and drop blank lines and lines
   starting with `#` or `;`. Returns `(line_number, stripped_line)` pairs.

2. `src/cfg/parse.py`: `parse(text: str) -> dict[str, dict[str, str]]`, built on `split_lines`.
   A line `[name]` opens a section (`name` stripped). Any other line is `key = value`, split at
   the first `=`, both sides stripped. Sections and keys keep their input order. Errors, each
   with a message starting `line N:` (N the line number): an empty section name, a repeated
   section, a line that is neither form, an empty key, a key before any section, a key repeated
   in its section.

3. `src/cfg/interp.py`: `resolve(data) -> dict[str, dict[str, str]]` returns a new dict (the
   input is not changed) in which every `${key}` (same section) and `${section.key}` reference
   in a value is replaced by the referenced value, itself resolved. An unknown reference or a
   reference cycle is an error. `load(text)` is `resolve(parse(text))`.

4. `src/cfg/coerce.py`: `to_bool(s: str) -> bool`: after stripping and lower-casing, `true`,
   `yes`, `on`, `1` are `True`; `false`, `no`, `off`, `0` are `False`; anything else is an error.
   `to_list(s: str) -> list[str]`: split on `,`, strip each part, drop empty parts.

5. `src/cfg/dump.py`: `dumps(data) -> str`: each section as `[name]` then one `key = value` line
   per key, each line ending in `\n`, sections separated by one blank line; `{}` gives `""`.
   `dumps({"a": {"x": "1"}, "b": {}}) == "[a]\nx = 1\n\n[b]\n"`, and `parse(dumps(d)) == d`.
