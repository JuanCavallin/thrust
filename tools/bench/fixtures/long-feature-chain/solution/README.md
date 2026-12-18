# calc

A small expression language: `python -m calc FILE` or `python -m calc -e "1 + 2 * 3"`.
A program is statements separated by newlines or `;`: `let x = ...`, `x = ...`,
`fn f(a, b) = ...` and expressions (numbers, strings, bools, lists, `if ... then ... else ...`,
calls and builtins). Run the tests with `python -m pytest -q`.
