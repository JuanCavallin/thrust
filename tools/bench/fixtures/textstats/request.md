Implement the `textstats` Python package in this repo (source in `src/textstats/`, tests in
`tests/`, run with `python -m pytest -q`). Standard library only. Add tests for each module.

1. `src/textstats/tokens.py`: `tokenize(text: str) -> list[str]`. Lower-case the text, then
   return every match of the regex `[a-z0-9]+(?:'[a-z0-9]+)*` in order. Non-ASCII letters are
   separators. `tokenize("Don't STOP, it's 2 late!") == ["don't", "stop", "it's", "2", "late"]`.

2. `src/textstats/freq.py`: `top_words(text: str, n: int, stopwords=None) -> list[tuple[str, int]]`.
   Count the tokens of `tokenize(text)`, leaving out any token in `stopwords` (an iterable of
   strings, compared after lower-casing them). Return the `n` most frequent as `(word, count)`
   tuples, sorted by count descending, then word ascending. `n <= 0` returns `[]`.

3. `src/textstats/readability.py`:
   - `sentences(text: str) -> list[str]`: split on runs of `.`, `!` or `?` (the run stays with
     the sentence before it), strip each piece, drop empty pieces and pieces with no token.
     `sentences("Hi there. How are you?? Fine") == ["Hi there.", "How are you??", "Fine"]`.
   - `syllables(word: str) -> int`: lower-case the word, count the groups of consecutive vowels
     (`aeiouy`); if the word ends in `e` and the count is above 1, subtract 1; the result is at
     least 1. `syllables("make") == 1`, `syllables("table") == 1`, `syllables("rhythm") == 1`.
   - `flesch(text: str) -> dict`: `{"sentences": S, "words": W, "syllables": Y, "flesch": F}`
     where W counts `tokenize(text)`, Y sums `syllables` over those tokens, S is
     `len(sentences(text))`, and `F = round(206.835 - 1.015 * W / S - 84.6 * Y / W, 2)`. When
     `W == 0` or `S == 0`, every value is 0 (`"flesch": 0.0`).

4. `src/textstats/cli.py` with `main(argv: list[str] | None = None) -> int`, and
   `src/textstats/__main__.py` so `python -m textstats` runs it with `sys.exit(main())`.
   Usage: `python -m textstats [--top N] [--readability] [FILE]`.
   - Reads FILE as UTF-8, or standard input when FILE is missing or `-`.
   - `--top N` adds `"top": [[word, count], ...]` from `top_words(text, N)`.
   - `--readability` adds `"readability"`: the `flesch(text)` dict.
   - With neither flag, both are added, with N = 10.
   - Prints `json.dumps(result, sort_keys=True)` and one newline to stdout; returns 0.
   - A FILE that does not exist prints `error: <FILE>: not found` to stderr and returns 2.
   - `N` that is not an integer is an argparse usage error (exit code 2).
