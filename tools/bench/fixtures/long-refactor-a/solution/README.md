# ledger

A small shop ledger: a product catalog, stock, orders, discounts, sales tax, invoices, payments,
reports, JSON storage and a CLI. Run the tests with `python -m pytest -q`.

Every amount is a `ledger.money.Money`: an exact number of integer cents. Floats are refused.
