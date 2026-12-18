Refactor the `ledger` package in this repo (source in `src/ledger/`, tests in `tests/`, run with
`python -m pytest -q`) so that no amount is ever a float. Standard library only. Today every
amount is a float number of dollars rounded with `round2`, which loses cents (tax on $10.00 in CA
comes out $0.72, splitting $100 three ways sums to $99.99). Replace that with an exact `Money`
type everywhere, keep every other behavior, and update the existing tests to the new API.

1. `ledger/money.py`: `Money(cents: int = 0)`, an immutable amount of integer cents (`.cents`).
   Anything but an `int` (a float, a bool, a str) is a `TypeError`. `Money.parse(text)` accepts
   an optional `-`, an optional `$`, digits with optional `,` thousands groups, and at most two
   decimals (`"12"`, `"12.3"`, `"$1,234.50"`, `"-$3.00"`, surrounding spaces allowed); anything
   else is a `ValueError`. `str(m)` is `"$1,234.50"` / `"-$3.00"`; `m.plain()` is `"1234.50"` /
   `"-3.00"`; `repr` is `Money(123450)`. `+` and `-` with Money, unary `-`, `*` by an `int` (either
   side), ordering and equality with Money, hashable, falsy when zero. Mixing with numbers (`+ 1`,
   `* 1.5`, `< 2`, `sum([...])`) is a `TypeError`; `Money(100) != 1`.
   `m.multiply(rate)` with an `int`, `str` or `Decimal` rate (a float is a `TypeError`), rounded
   half up, away from zero, to the cent. `m.divide(n)` by a positive int, rounded the same way.
   `m.allocate(n)`: `n` parts that sum exactly to `m`, differing by at most one cent, larger parts
   first (`Money(10000).allocate(3)` gives 3334, 3333, 3333 cents; negatives mirror it); `n < 1`
   is a `ValueError`. `Money.from_legacy(value)`: a legacy float or str of dollars via
   `Decimal(str(value))`, rounded half up to the cent (`2.675 -> 268`). `ZERO = Money(0)` and
   `total(iterable) -> Money` (`ZERO` when empty). Remove `round2`, `parse_amount` and `fmt`.
2. `products.py`: `Product.price` is Money (anything else is a `TypeError`); `load_catalog` parses
   prices with `Money.parse` (so `1.999` is an error) and keeps its errors; `dump_catalog` writes
   `plain()`.
3. `inventory.py`: `value_of` and `valuation` return Money (`ZERO` when empty).
4. `orders.py`: `Line.total` and `Order.subtotal()` return Money.
5. `discounts.py`: `percent_off(amount, pct)` with `pct` an int, str or Decimal in 0..100, half
   up; `fixed_off(amount, off)` with Money; `buy_x_get_y` and `apply_coupon` return Money; the
   `TAKE5` coupon is `Money(500)`.
6. `tax.py`: `RATES` and `rate_for` are `Decimal`; `tax_for(amount, region)` is
   `amount.multiply(rate)`.
7. `invoice.py`: every `Invoice` amount is Money; `build_invoice(order, region, discount=ZERO)`
   takes a Money discount (`TypeError` otherwise, `ValueError` when below zero or above the
   subtotal); `render` keeps its exact layout, using `str(money)`.
8. `payments.py`: `Account` takes and returns Money; `is_paid()` when the balance is exactly
   zero; `split_evenly(amount, n)` is `amount.allocate(n)` (so it sums exactly).
9. `reports.py`: `sales_summary` gives Money `gross`, `tax` and `average` (`gross.divide(count)`,
   `ZERO` for no invoices); `revenue_by_product` and `top_products` give Money.
10. `storage.py`: format 2. `invoice_to_dict` writes `"format": 2`, lines with `price_cents`, and
    `discount_cents`, `subtotal_cents`, `tax_cents`, `total_cents`, all ints, no floats.
    `invoice_from_dict`/`loads` read format 2 and still read format 1 files (float `price` and
    `discount` in dollars, via `Money.from_legacy`); the invoice is rebuilt, so its tax and total
    are recomputed.
11. `cli.py`: the same commands and output, amounts parsed with `Money.parse` (a bad amount
    prints `error: ...` and exits 1), shares from the exact split (`split 100 3` prints `$33.34`,
    `$33.33`, `$33.33`).
