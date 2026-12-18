Implement the `fmtkit` Python package in this repo (source in `src/fmtkit/`, tests in `tests/`, run
with `python -m pytest -q`). Standard library only. Add a test file per module
(`tests/test_<module>.py`). Every "error" below is a `ValueError`.

1. `src/fmtkit/sizes.py`: `format_bytes(n: int) -> str`. Below 1024: `"<n> B"` (`0 -> "0 B"`, `1023 -> "1023 B"`). Otherwise pick the largest unit of `KiB`, `MiB`, `GiB`, `TiB` (1024, 1024**2, 1024**3, 1024**4) that is at most `n`, divide, and format with one decimal as `f"{v:.1f} {unit}"` (`1536 -> "1.5 KiB"`, `5 * 1024**5 -> "5120.0 TiB"`). Negative `n` is an error. Tests in `tests/test_sizes.py`.

2. `src/fmtkit/ordinal.py`: `ordinal(n: int) -> str`: `n` followed by its English suffix: `st`, `nd`, `rd` for a last digit of 1, 2, 3, except `th` when the last two digits are 11, 12 or 13; `th` otherwise (`0 -> "0th"`, `21 -> "21st"`, `112 -> "112th"`). Negative `n` is an error. Tests in `tests/test_ordinal.py`.

3. `src/fmtkit/titles.py`: `title_case(text: str) -> str`. Words are `text.split()`, joined back with one space. Each word becomes its first character upper-cased plus the rest lower-cased (`"mcDONALD" -> "Mcdonald"`), except that the small words `a an and as at but by for in of on or the to` (compared case-insensitively) are all lower-case, unless they are the first or the last word. `"the lord of the rings" -> "The Lord of the Rings"`, `"" -> ""`. Tests in `tests/test_titles.py`.

4. `src/fmtkit/isbn.py`: Hyphens are removed before any check. `isbn10_valid(s: str) -> bool`: nine digits then a digit or upper-case `X` (worth 10), with sum of `(10 - i) * digit_i` over positions `i = 0..9` divisible by 11 (`"0-306-40615-2"` is valid). `isbn13_valid(s: str) -> bool`: thirteen digits whose sum, weighting positions alternately 1 and 3 starting with 1, is divisible by 10. Both return False for any other input, never raise. `isbn10_to_13(s: str) -> str`: `"978"` plus the first nine ISBN-10 digits plus the recomputed ISBN-13 check digit, no hyphens (`"0-306-40615-2" -> "9780306406157"`); an invalid ISBN-10 is an error. Tests in `tests/test_isbn.py`.

5. `src/fmtkit/matrix.py`: Matrices are lists of rows (lists of numbers). A matrix is `[]` (empty) or has one or more rows, all of the same non-zero length; anything else is an error. `transpose(m)`: rows become columns, `transpose([]) == []`. `matmul(a, b)`: the matrix product; an empty operand or `len(a[0]) != len(b)` is an error. `matmul([[1, 2], [3, 4]], [[5, 6], [7, 8]]) == [[19, 22], [43, 50]]`. Tests in `tests/test_matrix.py`.

6. `src/fmtkit/temperature.py`: `convert(value: float, from_unit: str, to_unit: str) -> float` between `"C"`, `"F"` and `"K"` (K = C + 273.15, F = C * 9 / 5 + 32). Any other unit is an error, as is a value below absolute zero (0 K, -273.15 C, -459.67 F). `convert(100, "C", "F") == 212` (up to float rounding). Tests in `tests/test_temperature.py`.

7. `src/fmtkit/report.py`: `size_report(files: dict[str, int]) -> list[str]`: one line per file, largest size first, ties by name ascending, each `"<ordinal(rank)>: <name> (<format_bytes(size)>)"` with ranks from 1 (`{"a": 2048, "b": 12}` -> `["1st: a (2.0 KiB)", "2nd: b (12 B)"]`); `{}` gives `[]`. Uses `fmtkit.ordinal.ordinal` and `fmtkit.sizes.format_bytes`. (Builds on `sizes`, `ordinal`.) Tests in `tests/test_report.py`.
