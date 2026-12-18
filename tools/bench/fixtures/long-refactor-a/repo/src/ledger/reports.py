"""Sales reports over a list of invoices."""

from ledger.invoice import Invoice
from ledger.money import round2


def sales_summary(invoices: list[Invoice]) -> dict:
    count = len(invoices)
    gross = round2(sum(inv.total for inv in invoices))
    tax = round2(sum(inv.tax for inv in invoices))
    average = round2(gross / count) if count else 0.0
    return {"count": count, "gross": gross, "tax": tax, "average": average}


def revenue_by_product(invoices: list[Invoice]) -> dict[str, float]:
    out: dict[str, float] = {}
    for inv in invoices:
        for line in inv.order.lines:
            out[line.product.sku] = round2(out.get(line.product.sku, 0.0) + line.total)
    return out


def top_products(invoices: list[Invoice], n: int) -> list[tuple[str, float]]:
    revenue = revenue_by_product(invoices)
    return sorted(revenue.items(), key=lambda kv: (-kv[1], kv[0]))[:n]
