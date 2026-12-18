"""Invoices as JSON."""

import json

from ledger.invoice import Invoice, build_invoice
from ledger.orders import Order
from ledger.products import Product


def invoice_to_dict(inv: Invoice) -> dict:
    return {
        "id": inv.order.id,
        "region": inv.region,
        "lines": [
            {"sku": l.product.sku, "name": l.product.name, "price": l.product.price, "qty": l.qty}
            for l in inv.order.lines
        ],
        "discount": inv.discount,
        "subtotal": inv.subtotal,
        "tax": inv.tax,
        "total": inv.total,
    }


def invoice_from_dict(d: dict) -> Invoice:
    order = Order(d["id"])
    for l in d["lines"]:
        order.add(Product(l["sku"], l["name"], float(l["price"])), int(l["qty"]))
    return build_invoice(order, d["region"], float(d["discount"]))


def dumps(inv: Invoice) -> str:
    return json.dumps(invoice_to_dict(inv), sort_keys=True)


def loads(text: str) -> Invoice:
    return invoice_from_dict(json.loads(text))
