Add four unit categories to the `units` Python package in this repo (source in `src/units/`,
tests in `tests/`, run with `python -m pytest -q`). Standard library only. Every "error" is a
`ValueError`.

Each category is a module `src/units/<category>.py` that defines `UNITS` (the unit names it
knows) and `convert(value: float, src: str, dst: str) -> float`, an error when either unit is not
one of its own. Each category must also be reachable through the package-level
`units.convert(value, src, dst)` (see `src/units/registry.py`), which raises an error for units
no category knows or units from two different categories.

1. `length`: `mm`, `cm`, `m`, `km`, `in` (0.0254 m), `ft` (0.3048 m), `mi` (1609.344 m).
2. `mass`: `mg`, `g`, `kg`, `oz` (28.349523125 g), `lb` (453.59237 g).
3. `time`: `ms`, `s`, `min`, `h`, `d`.
4. `temperature`: `C`, `F`, `K`; a value below absolute zero (0 K) is an error.
