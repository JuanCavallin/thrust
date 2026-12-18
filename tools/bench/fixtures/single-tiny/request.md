Add five tiny helpers to the `tinykit` Python package in this repo (source in `src/tinykit/`, tests in
`tests/`, run with `python -m pytest -q`). Standard library only. Every "error" below is a `ValueError`.

1. `src/tinykit/clamp.py`: `clamp(x: float, lo: float, hi: float) -> float`: `x` limited to `[lo, hi]`; `lo > hi` is an error. Tests in `tests/test_clamp.py`.

2. `src/tinykit/palindrome.py`: `is_palindrome(s: str) -> bool`: whether the alphanumeric characters of `s` (`str.isalnum`), lower-cased, read the same backwards; `""` is a palindrome. Tests in `tests/test_palindrome.py`.

3. `src/tinykit/vowels.py`: `count_vowels(s: str) -> int`: how many characters of `s` are `a e i o u` in either case (`y` is not a vowel). Tests in `tests/test_vowels.py`.

4. `src/tinykit/chunk.py`: `chunk(items: list, size: int) -> list[list]`: consecutive slices of `size` items, the last one possibly shorter (`[1, 2, 3, 4, 5], 2 -> [[1, 2], [3, 4], [5]]`, `[] -> []`); `size < 1` is an error. Tests in `tests/test_chunk.py`.

5. `src/tinykit/initials.py`: `initials(name: str) -> str`: the first character of each word of `name.split()`, upper-cased and joined (`"ada lovelace" -> "AL"`, `"" -> ""`). Tests in `tests/test_initials.py`.
