Implement the `Book` class in `src/ledger/book.py` (Python, standard library only, tests in
`tests/`, run with `python -m pytest -q`). Every "error" is a `ValueError`. Accounts are strings,
created on first use; amounts are `int`s (not `bool`) and must be positive, else an error.
A failed operation changes nothing.

1. `deposit(account, amount)`, `withdraw(account, amount)` (an error when the balance is below
   `amount`) and `balance(account) -> int` (0 for an unknown account).
2. `transfer(src, dst, amount)`: moves `amount`; an error when `src == dst` or `src` has less
   than `amount`.
3. `history(account) -> list[tuple[str, int]]`: the account's operations in order as
   `(kind, amount)`, kind one of `"deposit"`, `"withdraw"`, `"transfer_out"` (on `src`),
   `"transfer_in"` (on `dst`); `[]` for an unknown account. Returns a copy.
4. `report() -> str`: one line `"<account>: <balance>"` per account that has any history,
   sorted by account name, joined with `"\n"` (no trailing newline); `""` when there are none.
