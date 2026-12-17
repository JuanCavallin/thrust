Implement the `kit` Python package in this repo (source in `src/kit/`, tests in `tests/`, run
with `python -m pytest -q`). Standard library only. Add a test file per module
(`tests/test_<module>.py`). Every "error" below is a `ValueError`.

1. `src/kit/slug.py`: `slugify(text: str) -> str`. Normalize with `unicodedata.normalize("NFKD")`,
   drop non-ASCII characters, lower-case, replace every run of characters other than `a-z0-9`
   with one `-`, and strip `-` from both ends. `slugify("Héllo, Wörld!") == "hello-world"`.

2. `src/kit/roman.py`: `to_roman(n: int) -> str` for 1 to 3999 in standard subtractive form
   (`1994 -> "MCMXCIV"`), an error outside that range. `from_roman(s: str) -> int` accepts only
   the canonical upper-case form: `s` is an error unless `to_roman(value) == s` for some value.

3. `src/kit/wrap.py`: `wrap(text: str, width: int) -> list[str]`. Words are `text.split()`. Greedy:
   a word joins the current line (with one space) while the line stays at most `width` long;
   a word longer than `width` sits alone on its own line, unbroken. No words gives `[]`;
   `width < 1` is an error.

4. `src/kit/csvline.py`: `parse_line(line: str) -> list[str]`. Fields are separated by `,`.
   A field that starts with `"` is quoted: inside it `""` is one `"` and `,` is literal; the
   closing quote must be followed by `,` or the end of the line. Whitespace is kept. Errors: an
   unterminated quote, text after a closing quote, or a `"` inside an unquoted field.
   `parse_line("") == [""]`, `parse_line('a,"b,""c""",') == ["a", 'b,"c"', ""]`.

5. `src/kit/duration.py`: `parse_duration(s: str) -> int` (seconds): one or more parts
   `<digits><unit>` with units `d`, `h`, `m`, `s` (86400, 3600, 60, 1), each unit at most once and
   in that order, no spaces; anything else is an error (`""`, `"1x"`, `"30m1h"`, `"1h1h"`, `"h"`).
   `format_duration(seconds: int) -> str`: the canonical form, largest unit first, zero parts
   left out (`3661 -> "1h1m1s"`), `0 -> "0s"`, negative is an error.

6. `src/kit/bases.py`: `to_base(n: int, base: int) -> str` with digits `0-9a-z`, a leading `-`
   for negatives, `0 -> "0"`. `from_base(s: str, base: int) -> int`: an optional leading `-`, then
   one or more digits below `base`, case-insensitive. `base` outside 2..36 is an error in both;
   so is a bad digit or an empty number.

7. `src/kit/cli.py` with `main(argv: list[str] | None = None) -> int`, and
   `src/kit/__main__.py` running `sys.exit(main())`. Subcommands (argparse):
   - `slug TEXT...`: prints `slugify` of the words joined by one space.
   - `roman X`: prints `to_roman(int(X))` when X is all digits, else `from_roman(X)`.
   - `wrap WIDTH TEXT...`: prints each line of `wrap` of the joined words.
   - `duration X`: prints `format_duration(int(X))` when X is all digits, else `parse_duration(X)`.
   - `base N FROM TO`: prints `to_base(from_base(N, FROM), TO)`.
   `WIDTH`, `FROM` and `TO` are argparse `int` arguments, so a non-integer is a usage error.
   Each result line goes to stdout with a newline; returns 0. A `ValueError` prints
   `error: <message>` to stderr and returns 1. Argparse usage errors exit 2.
