from ledger.invoice import build_invoice, render
from ledger.money import fmt, parse_amount
from ledger.orders import Order
from ledger.payments import Account
from ledger.products import load_catalog

CATALOG = "A1,Apple,0.50\nB2,Bread,2.25\n"


def test_parse_and_format():
    assert parse_amount("$1,234.50") == 1234.5
    assert fmt(-3) == "-$3.00"


def test_invoice_total():
    cat = load_catalog(CATALOG)
    order = Order("7")
    order.add(cat["A1"], 4)
    order.add(cat["B2"], 1)
    inv = build_invoice(order, "OR")
    assert inv.total == 4.25
    assert render(inv).endswith("Total: $4.25\n")


def test_account_pays_off():
    cat = load_catalog(CATALOG)
    order = Order("8")
    order.add(cat["B2"], 2)
    acct = Account(build_invoice(order, "OR"))
    acct.pay(4.5)
    assert acct.is_paid()
