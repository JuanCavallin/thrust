"""Invoices: an order with a discount and the tax of its region."""

from dataclasses import dataclass

from ledger.money import ZERO, Money
from ledger.orders import Order
from ledger.tax import tax_for


@dataclass(frozen=True)
class Invoice:
    order: Order
    region: str
    subtotal: Money
    discount: Money
    tax: Money
    total: Money


def build_invoice(order: Order, region: str, discount: Money = ZERO) -> Invoice:
    if not isinstance(discount, Money):
        raise TypeError("a discount is Money")
    subtotal = order.subtotal()
    if discount < ZERO or discount > subtotal:
        raise ValueError("discount must be between zero and the subtotal")
    taxable = subtotal - discount
    tax = tax_for(taxable, region)
    return Invoice(order, region, subtotal, discount, tax, taxable + tax)


def render(inv: Invoice) -> str:
    out = [f"Invoice {inv.order.id} ({inv.region})"]
    for line in inv.order.lines:
        out.append(f"  {line.product.name} x{line.qty}: {line.total}")
    out.append(f"Subtotal: {inv.subtotal}")
    if inv.discount:
        out.append(f"Discount: {-inv.discount}")
    out.append(f"Tax: {inv.tax}")
    out.append(f"Total: {inv.total}")
    return "\n".join(out) + "\n"
