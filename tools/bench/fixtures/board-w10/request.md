Implement the `algokit` Python package in this repo (source in `src/algokit/`, tests in `tests/`,
run with `python -m pytest -q`). Standard library only. Add a test file per module
(`tests/test_<module>.py`). Every "error" below is a `ValueError`.

1. `src/algokit/primes.py`: `primes_upto(n: int) -> list[int]`: every prime `p <= n` in ascending order, `[]` for `n < 2` (`10 -> [2, 3, 5, 7]`). `is_prime(n: int) -> bool`: False for every `n < 2`. Never raises. Tests in `tests/test_primes.py`.

2. `src/algokit/divisors.py`: `gcd_all(nums: list[int]) -> int` and `lcm_all(nums: list[int]) -> int` over one or more integers; an empty list is an error. Results are never negative (`[-4, 6]` gives 2 and 12). `gcd_all([0, 0]) == 0`, `gcd_all([0, 5]) == 5`; `lcm_all` is 0 when any number is 0. Tests in `tests/test_divisors.py`.

3. `src/algokit/ratio.py`: `simplify(num: int, den: int) -> str`: the fraction in lowest terms as `"<num>/<den>"` with a positive denominator and the sign, if any, on the numerator (`(3, -6) -> "-1/2"`, `(6, 8) -> "3/4"`); just `"<num>"` when the denominator reduces to 1 (`(4, 2) -> "2"`, `(0, -7) -> "0"`). A zero denominator is an error. Tests in `tests/test_ratio.py`.

4. `src/algokit/rotsearch.py`: `search_rotated(a: list[int], x: int) -> int`: `a` is a list of distinct integers sorted ascending and then rotated by some amount (`[4, 5, 6, 7, 0, 1, 2]`); returns the index of `x` in `a`, or `-1` when absent (`x = 0 -> 4`, `x = 3 -> -1`, `[] -> -1`), in O(log n) comparisons (binary search). Never raises. Tests in `tests/test_rotsearch.py`.

5. `src/algokit/editdist.py`: `distance(a: str, b: str) -> int`: the Levenshtein distance (single-character inserts, deletes and substitutions, each costing 1; `("kitten", "sitting") -> 3`). `closest(word: str, candidates: list[str]) -> str | None`: the candidate at the smallest distance from `word`, the earliest in the list on a tie, `None` for no candidates. Tests in `tests/test_editdist.py`.

6. `src/algokit/flatten.py`: `flatten(obj: dict) -> dict`: nested dicts become one dict whose keys are the key paths joined with `.` (`{"a": {"b": 1}, "e": 3} -> {"a.b": 1, "e": 3}`); any non-dict value, and an empty dict, is a leaf kept as is (`{"a": {}} -> {"a": {}}`). A key that is not a non-empty string without `.` is an error. `unflatten(flat: dict) -> dict` is the inverse (split keys on `.`); a key that is both a leaf and a prefix of another key (`{"a": 1, "a.b": 2}`, in either order) is an error. `unflatten(flatten(d)) == d`. Tests in `tests/test_flatten.py`.

7. `src/algokit/runs.py`: `longest_run(nums: list[int]) -> tuple[int, int]`: `(start, length)` of the longest contiguous strictly increasing run, the earliest on a tie (`[5, 1, 2, 2, 3, 4, 5] -> (3, 4)`, `[1, 2, 1, 2] -> (0, 2)`, `[3, 2, 1] -> (0, 1)`); `[] -> (0, 0)`. Never raises. Tests in `tests/test_runs.py`.

8. `src/algokit/spiral.py`: `spiral(m: list[list[int]]) -> list[int]`: the elements in clockwise spiral order from the top-left, going right first (`[[1, 2, 3], [4, 5, 6], [7, 8, 9]] -> [1, 2, 3, 6, 9, 8, 7, 4, 5]`); works for any rectangle, including one row or one column; `[] -> []`. Rows of unequal length are an error. Tests in `tests/test_spiral.py`.

9. `src/algokit/toposort.py`: `toposort(deps: dict[str, list[str]]) -> list[str]`: `deps[n]` lists the nodes that must come before `n`; nodes that only appear in those lists are nodes too. Returns every node once, each after all of its prerequisites; whenever several nodes are ready, the alphabetically smallest comes next (`{"b": ["a"], "c": ["a"], "d": ["c", "b"]} -> ["a", "b", "c", "d"]`, `{"x": [], "a": ["z"]} -> ["x", "z", "a"]`). A cycle (including a self-dependency) is an error. Tests in `tests/test_toposort.py`.

10. `src/algokit/numwords.py`: `to_words(n: int) -> str`: `n` from 0 to 999999 in lower-case English words separated by single spaces, without "and": `0 -> "zero"`, `21 -> "twenty-one"` (tens and units joined by a hyphen), `305 -> "three hundred five"`, `1000 -> "one thousand"`, `12345 -> "twelve thousand three hundred forty-five"`. Out of range is an error. Tests in `tests/test_numwords.py`.
