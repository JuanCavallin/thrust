"""Invoices as JSON. Format 2 stores integer cents; format 1 (float dollars) is still read."""

import json

from ledger.invoice import Invoice, build_invoice
from ledger.money import Money
from ledger.orders import Order
from ledger.products import Product


def invoice_to_dict(inv: Invoice) -> dict:
    return {
        "format": 2,
        "id": inv.order.id,
        "region": inv.region,
        "lines": [
            {"sku": l.product.sku, "name": l.product.name, "price_cents": l.product.price.cents, "qty": l.qty}
            for l in inv.order.lines
        ],
        "discount_cents": inv.discount.cents,
        "subtotal_cents": inv.subtotal.cents,
        "tax_cents": inv.tax.cents,
        "total_cents": inv.total.cents,
    }


def _amount(d: dict, key: str) -> Money:
    if f"{key}_cents" in d:
        cents = d[f"{key}_cents"]
        if type(cents) is not int:
            raise ValueError(f"{key}_cents must be an integer")
        return Money(cents)
    if key in d:
        return Money.from_legacy(d[key])
    raise ValueError(f"missing {key}")


def invoice_from_dict(d: dict) -> Invoice:
    order = Order(d["id"])
    for l in d["lines"]:
        order.add(Product(l["sku"], l["name"], _amount(l, "price")), int(l["qty"]))
    return build_invoice(order, d["region"], _amount(d, "discount"))


def dumps(inv: Invoice) -> str:
    return json.dumps(invoice_to_dict(inv), sort_keys=True)


def loads(text: str) -> Invoice:
    return invoice_from_dict(json.loads(text))
