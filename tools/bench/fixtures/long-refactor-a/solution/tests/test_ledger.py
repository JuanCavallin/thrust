from ledger.invoice import build_invoice, render
from ledger.money import Money
from ledger.orders import Order
from ledger.payments import Account
from ledger.products import load_catalog

CATALOG = "A1,Apple,0.50\nB2,Bread,2.25\n"


def test_parse_and_format():
    assert Money.parse("$1,234.50") == Money(123450)
    assert str(Money(-300)) == "-$3.00"


def test_invoice_total():
    cat = load_catalog(CATALOG)
    order = Order("7")
    order.add(cat["A1"], 4)
    order.add(cat["B2"], 1)
    inv = build_invoice(order, "OR")
    assert inv.total == Money(425)
    assert render(inv).endswith("Total: $4.25\n")


def test_account_pays_off():
    cat = load_catalog(CATALOG)
    order = Order("8")
    order.add(cat["B2"], 2)
    acct = Account(build_invoice(order, "OR"))
    acct.pay(Money(450))
    assert acct.is_paid()


def test_split_is_exact():
    assert Money(10000).allocate(3) == [Money(3334), Money(3333), Money(3333)]
