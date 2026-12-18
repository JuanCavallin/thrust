from ledger.money import Money
from ledger.orders import Order


def test_line_totals_and_subtotal(catalog):
    order = Order("1")
    order.add(catalog["A1"], 3)
    order.add(catalog["C3"], 3)
    order.add(catalog["A1"], 4)
    assert [line.qty for line in order.lines] == [7, 3]
    assert order.lines[0].total == Money(70)
    assert order.lines[1].total == Money(5997)
    assert order.subtotal() == Money(6067)


def test_empty_and_removed(catalog):
    order = Order("2")
    assert order.subtotal() == Money(0)
    order.add(catalog["B2"], 1)
    order.remove("B2")
    assert order.subtotal() == Money(0)
