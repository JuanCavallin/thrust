Add six helpers to this Node package (ES modules, Node built-ins only, tests with `node:test`
under `tests/`, run with `node --test`). Each lives in its own module under `src/` and is a
named export.

1. `src/clamp.mjs`: `clamp(x, lo, hi)` returns `x` limited to `[lo, hi]`; throws `RangeError`
   when `lo > hi`.
2. `src/leap.mjs`: `isLeap(year)`: true when divisible by 4 and not by 100, or divisible by 400.
3. `src/digits.mjs`: `digitSum(n)`: the sum of the decimal digits of `|n|`; throws `TypeError`
   when `n` is not an integer.
4. `src/pad.mjs`: `padLeft(s, width, ch = " ")`: `s` left-padded with `ch` to `width`
   characters, unchanged when already at least that long; throws `RangeError` when `ch` is not
   exactly one character.
5. `src/chunk.mjs`: `chunk(items, size)`: consecutive slices of `size` items, the last one
   possibly shorter, `[]` for an empty array; throws `RangeError` unless `size` is an integer
   of at least 1.
6. `src/initials.mjs`: `initials(name)`: the upper-cased first character of each
   whitespace-separated word, joined (`"ada  lovelace"` gives `"AL"`, `""` gives `""`).
