Implement the `stats` Python package in this repo (source in `src/stats/`, tests in `tests/`,
run with `python -m pytest -q`). Standard library only (do not use the `statistics` module).
Every "error" below is a `ValueError`. Inputs are non-empty lists of ints or floats unless
stated.

1. `src/stats/center.py`: `mean(xs)` and `median(xs)` (always a `float`; the mean of the two
   middle values for an even count). Empty input is an error.
2. `src/stats/spread.py`: `variance(xs)` (sample variance, divisor `n - 1`) and
   `stdev(xs)` (its square root). Fewer than two values is an error.
3. `src/stats/rank.py`: `percentile(xs, p)`: sort, take position `(n - 1) * p / 100` and
   interpolate linearly between the values at the floor and the next index
   (`percentile([10, 20, 30, 40], 25) == 17.5`). Empty input or `p` outside `[0, 100]` is an
   error.
4. `src/stats/hist.py`: `histogram(xs, bins) -> list[int]`: `bins` equal-width bins from
   `min(xs)` to `max(xs)`; a value goes to bin `int((x - min) / width)`, the maximum into the
   last bin. All values equal: everything in bin 0. `xs == []` gives `bins` zeros. `bins < 1`
   is an error.
5. `src/stats/summary.py`: `summarize(xs, bins=4) -> dict` with keys `n`, `mean`, `median`,
   `stdev`, `p90` (`percentile(xs, 90)`), `min`, `max`, `histogram` (`histogram(xs, bins)`),
   built on the four modules above. Fewer than two values is an error.
