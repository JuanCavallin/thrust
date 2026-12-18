"""Sales reports over a list of invoices."""

from ledger.invoice import Invoice
from ledger.money import ZERO, Money, total


def sales_summary(invoices: list[Invoice]) -> dict:
    count = len(invoices)
    gross = total(inv.total for inv in invoices)
    tax = total(inv.tax for inv in invoices)
    average = gross.divide(count) if count else ZERO
    return {"count": count, "gross": gross, "tax": tax, "average": average}


def revenue_by_product(invoices: list[Invoice]) -> dict[str, Money]:
    out: dict[str, Money] = {}
    for inv in invoices:
        for line in inv.order.lines:
            out[line.product.sku] = out.get(line.product.sku, ZERO) + line.total
    return out


def top_products(invoices: list[Invoice], n: int) -> list[tuple[str, Money]]:
    revenue = revenue_by_product(invoices)
    return sorted(revenue.items(), key=lambda kv: (-kv[1].cents, kv[0]))[:n]
