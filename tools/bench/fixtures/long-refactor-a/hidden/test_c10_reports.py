from ledger.invoice import build_invoice
from ledger.money import Money
from ledger.orders import Order
from ledger.reports import revenue_by_product, sales_summary, top_products


def _invoices(catalog):
    a = Order("1")
    a.add(catalog["A1"], 1)
    b = Order("2")
    b.add(catalog["A1"], 1)
    b.add(catalog["B2"], 2)
    c = Order("3")
    c.add(catalog["C3"], 1)
    return [build_invoice(o, "OR") for o in (a, b, c)]


def test_summary(catalog):
    s = sales_summary(_invoices(catalog))
    assert s == {"count": 3, "gross": Money(2469), "tax": Money(0), "average": Money(823)}


def test_average_half_up(catalog):
    a = Order("1")
    a.add(catalog["A1"], 1)
    b = Order("2")
    b.add(catalog["B2"], 1)
    s = sales_summary([build_invoice(a, "OR"), build_invoice(b, "OR")])
    assert s["average"] == Money(118)


def test_empty_summary():
    assert sales_summary([]) == {"count": 0, "gross": Money(0), "tax": Money(0), "average": Money(0)}


def test_revenue_and_top(catalog):
    invs = _invoices(catalog)
    assert revenue_by_product(invs) == {"A1": Money(20), "B2": Money(450), "C3": Money(1999)}
    assert top_products(invs, 2) == [("C3", Money(1999)), ("B2", Money(450))]
