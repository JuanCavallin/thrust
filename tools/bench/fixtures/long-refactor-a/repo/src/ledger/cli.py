"""ledger command line: invoice, split, value."""

import argparse
import sys
from pathlib import Path

from ledger.inventory import Inventory
from ledger.invoice import build_invoice, render
from ledger.money import fmt, parse_amount
from ledger.orders import Order
from ledger.payments import split_evenly
from ledger.products import load_catalog


def _parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="ledger")
    sub = p.add_subparsers(dest="cmd", required=True)
    inv = sub.add_parser("invoice", help="print an invoice")
    inv.add_argument("catalog")
    inv.add_argument("region")
    inv.add_argument("items", nargs="+", help="SKU:QTY")
    inv.add_argument("--discount", default="0")
    inv.add_argument("--id", default="1")
    sp = sub.add_parser("split", help="split an amount into equal shares")
    sp.add_argument("amount")
    sp.add_argument("n", type=int)
    val = sub.add_parser("value", help="value a stock file (sku,qty lines)")
    val.add_argument("catalog")
    val.add_argument("stock")
    return p


def _item(text: str) -> tuple[str, int]:
    sku, sep, qty = text.partition(":")
    if not sep or not qty.isdigit():
        raise ValueError(f"bad item {text!r}, expected SKU:QTY")
    return sku, int(qty)


def run(args: argparse.Namespace) -> list[str]:
    if args.cmd == "split":
        return [fmt(share) for share in split_evenly(parse_amount(args.amount), args.n)]
    catalog = load_catalog(Path(args.catalog).read_text(encoding="utf-8"))
    if args.cmd == "invoice":
        order = Order(args.id)
        for text in args.items:
            sku, qty = _item(text)
            if sku not in catalog:
                raise ValueError(f"unknown sku {sku}")
            order.add(catalog[sku], qty)
        return render(build_invoice(order, args.region, parse_amount(args.discount))).splitlines()
    inv = Inventory(catalog)
    for raw in Path(args.stock).read_text(encoding="utf-8").splitlines():
        if raw.strip():
            sku, qty = raw.split(",")
            inv.add(sku.strip(), int(qty))
    return [f"Inventory value: {fmt(inv.valuation())}"]


def main(argv: list[str] | None = None) -> int:
    args = _parser().parse_args(argv)
    try:
        lines = run(args)
    except ValueError as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    for line in lines:
        print(line)
    return 0
