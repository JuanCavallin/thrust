"""Invoices: an order with a discount and the tax of its region."""

from dataclasses import dataclass

from ledger.money import fmt, round2
from ledger.orders import Order
from ledger.tax import tax_for


@dataclass(frozen=True)
class Invoice:
    order: Order
    region: str
    subtotal: float
    discount: float
    tax: float
    total: float


def build_invoice(order: Order, region: str, discount: float = 0.0) -> Invoice:
    subtotal = order.subtotal()
    if discount < 0 or discount > subtotal:
        raise ValueError("discount must be between zero and the subtotal")
    taxable = round2(subtotal - discount)
    tax = tax_for(taxable, region)
    return Invoice(order, region, subtotal, discount, tax, round2(taxable + tax))


def render(inv: Invoice) -> str:
    out = [f"Invoice {inv.order.id} ({inv.region})"]
    for line in inv.order.lines:
        out.append(f"  {line.product.name} x{line.qty}: {fmt(line.total)}")
    out.append(f"Subtotal: {fmt(inv.subtotal)}")
    if inv.discount:
        out.append(f"Discount: {fmt(-inv.discount)}")
    out.append(f"Tax: {fmt(inv.tax)}")
    out.append(f"Total: {fmt(inv.total)}")
    return "\n".join(out) + "\n"
