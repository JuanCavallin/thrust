Implement the shop in this repo: a pricing API in Python under `api/` and a web client in plain
JavaScript ES modules under `web/`. They meet at the quote JSON contract in `CONTRACT.md`, which
is already written: follow it exactly. Standard library only on both sides (Python 3.10+,
Node 18+, no npm packages). Add tests for each module: Python tests in `api/tests/` (pytest),
JavaScript tests as `web/*.test.mjs` (`node --test "web/*.test.mjs"`). `python check.py` runs both and must pass.

## Python: `api/shop/`

1. `api/shop/catalog.py`: `CATALOG: dict[str, dict]` with exactly these entries, keyed by sku,
   each value `{"name": str, "unit_cents": int}`:
   `A1` Apple 50, `B2` Bread 325, `C3` Cheese 1299, `D4` Dates 899, `E5` Eggs 449.

2. `api/shop/pricing.py`: `quote(cart: dict, catalog: dict, coupon: str | None = None) -> dict`
   returns the quote object of `CONTRACT.md` with `"currency": "USD"`.
   - `cart` is `{"items": [{"sku": str, "qty": int}, ...]}`. Lines keep first-appearance order;
     a repeated sku is one line with the quantities added.
   - `qty` must be an `int` (not a `bool`) and at least 1, else `ValueError("bad qty: <sku>")`.
   - A sku not in `catalog` raises `ValueError("unknown sku: <sku>")`.
   - An empty or missing `items` list raises `ValueError("empty cart")`.
   - Coupons: `None` or `""` gives no discount; `"SAVE10"` is 10% of the subtotal rounded down
     (`subtotal * 10 // 100`); `"FLAT500"` is `min(500, subtotal)`; any other coupon raises
     `ValueError("unknown coupon: <coupon>")`. Coupon codes are case-sensitive.
   - Tax is 8% of `subtotal - discount`, rounded half up to the cent:
     `(taxable * 8 + 50) // 100`.

3. `api/shop/api.py`: `handle(method: str, path: str, body: str | None = None) -> tuple[int, str]`,
   with the response body as `json.dumps(obj, sort_keys=True)`.
   - `GET /catalog`: 200 and the catalog list of `CONTRACT.md` (sorted by sku).
   - `POST /quote`: `body` is a quote request; 200 and `quote(cart, CATALOG, coupon)`.
     Body that is not valid JSON, not an object or has no `cart` object: 400
     `{"error": "bad request"}`. A `ValueError` from `quote`: 400 `{"error": "<its message>"}`.
   - Any other path: 404 `{"error": "not found"}`. A known path with the wrong method: 405
     `{"error": "method not allowed"}`.

## JavaScript: `web/`

4. `web/format.mjs`:
   - `formatCents(cents)`: `"$12.34"`, thousands with commas (`123456789` gives
     `"$1,234,567.89"`), negatives as `"-$1.05"`, zero as `"$0.00"`. Throws `TypeError` when
     `cents` is not an integer.
   - `renderQuote(quote)`: one line per quote line, `"<qty> x <name> @ <unit> = <line>"` with
     the amounts from `formatCents`; then `"Subtotal: <s>"`; then `"Discount: -<d>"` only when
     `discount_cents > 0` (`"Discount: -$1.00"`); then `"Tax: <t>"` and `"Total: <total>"`. Lines
     joined with `"\n"`, no trailing newline.

5. `web/validate.mjs`: `validateQuote(q)` returns an array of error strings, empty when `q`
   meets the contract. In this order:
   - `"not an object"` (and nothing else) when `q` is not a plain object (arrays and null too);
   - `"missing <key>"` for each missing top-level key, in the contract's key order
     (`currency`, `lines`, `subtotal_cents`, `discount_cents`, `tax_cents`, `total_cents`);
   - `"<key> not an integer"` for each present `*_cents` key that is not an integer;
   - for each line `i` (from 0): `"line <i>: line_cents mismatch"` when
     `line_cents !== qty * unit_cents`;
   - `"subtotal_cents mismatch"` when it is not the sum of `line_cents`;
   - `"total_cents mismatch"` when it is not `subtotal - discount + tax`.
   The mismatch checks run only when the values they use are present integers.

6. `web/client.mjs`: `buildQuoteRequest(items, coupon)` takes `items` as an array of
   `{sku, qty}` and returns the quote request JSON string of `CONTRACT.md`
   (`JSON.stringify({cart: {items}, coupon})`, with `coupon` left out when it is `undefined`,
   `null` or `""`; items copied as `{sku, qty}` only). Throws `Error("bad qty: <sku>")` when a
   `qty` is not a positive integer, and `Error("empty cart")` for an empty array.
