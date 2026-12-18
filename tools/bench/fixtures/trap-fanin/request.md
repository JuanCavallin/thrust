Implement the `validate` Python package in this repo (source in `src/validate/`, tests in
`tests/`, run with `python -m pytest -q`). Standard library only.

Seven validator modules, each with `is_valid(s: str) -> bool` (never raises for a `str`); every
pattern must match the whole string:

1. `email.py`: exactly one `@`; the local part is one or more of `A-Z a-z 0-9 . _ + -`; the domain
   is two or more labels separated by `.`, each label one or more of `A-Z a-z 0-9 -` not starting
   or ending with `-`; the last label is letters only and at least 2 long.
2. `ipv4.py`: four parts separated by `.`, each ASCII digits only, 0 to 255, no leading zero
   (except `0` itself).
3. `hexcolor.py`: `#` followed by exactly 3 or 6 hex digits, either case.
4. `isodate.py`: `YYYY-MM-DD` (4, 2 and 2 digits) naming a real calendar date.
5. `zipcode.py`: 5 digits, optionally `-` and 4 more digits.
6. `phone.py`: E.164: `+`, a digit 1-9, then 7 to 14 more digits.
7. `semver.py`: `MAJOR.MINOR.PATCH`, each a non-negative integer without leading zeros.

Then `check.py`: `check(record: dict[str, str], schema: dict[str, str]) -> dict[str, str]`.
`schema` maps a field name to a validator name: `email`, `ipv4`, `hexcolor`, `date`, `zip`,
`phone`, `semver`. Any other validator name in the schema raises `ValueError` (before checking
anything). The result maps each failing field, in schema order, to `"missing"` (not in the
record) or `"invalid"` (the validator says no); valid fields and fields not in the schema are
left out. `{}` means the record is valid.
