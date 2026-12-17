# Quote contract

All money is integer cents. A **quote** is a JSON object with exactly these keys:

```json
{
  "currency": "USD",
  "lines": [
    {"sku": "A1", "name": "Apple", "qty": 3, "unit_cents": 50, "line_cents": 150}
  ],
  "subtotal_cents": 150,
  "discount_cents": 0,
  "tax_cents": 12,
  "total_cents": 162
}
```

- `lines` keeps the order in which each sku first appears in the cart; a sku listed twice is one
  line with the quantities added.
- `line_cents = qty * unit_cents`; `subtotal_cents` is the sum of `line_cents`.
- `total_cents = subtotal_cents - discount_cents + tax_cents`.

A **quote request** (what the web client sends) is a JSON object:

```json
{"cart": {"items": [{"sku": "A1", "qty": 3}]}, "coupon": "SAVE10"}
```

`coupon` is left out when there is none. An **error** response body is `{"error": "<message>"}`.

The catalog (`GET /catalog`) is a JSON list of `{"sku", "name", "unit_cents"}` sorted by sku.
