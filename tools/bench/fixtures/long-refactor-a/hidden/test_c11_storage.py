import json

from ledger.invoice import build_invoice
from ledger.money import Money
from ledger.orders import Order
from ledger.storage import dumps, invoice_to_dict, loads


def _invoice(catalog):
    order = Order("5")
    order.add(catalog["A1"], 3)
    order.add(catalog["C3"], 2)
    return build_invoice(order, "CA", Money(99))


def test_format_2_stores_cents(catalog):
    d = invoice_to_dict(_invoice(catalog))
    assert d["format"] == 2
    assert d["lines"][0] == {"sku": "A1", "name": "Apple", "price_cents": 10, "qty": 3}
    assert (d["discount_cents"], d["subtotal_cents"], d["tax_cents"], d["total_cents"]) == (99, 4028, 285, 4214)
    assert not any(isinstance(v, float) for v in d.values())


def test_round_trip(catalog):
    inv = _invoice(catalog)
    back = loads(dumps(inv))
    assert (back.subtotal, back.discount, back.tax, back.total) == (inv.subtotal, inv.discount, inv.tax, inv.total)
    assert json.loads(dumps(inv)) == invoice_to_dict(inv)


def test_reads_format_1_floats():
    legacy = {"id": "old", "region": "TX", "discount": 0.1,
              "lines": [{"sku": "A1", "name": "Apple", "price": 0.1, "qty": 3}, {"sku": "Z", "name": "Z", "price": 2.675, "qty": 1}],
              "subtotal": 2.98, "tax": 0.18, "total": 3.06}
    inv = loads(json.dumps(legacy))
    assert inv.order.lines[1].product.price == Money(268)
    assert inv.subtotal == Money(298) and inv.discount == Money(10)
    assert inv.tax == Money(18) and inv.total == Money(306)
