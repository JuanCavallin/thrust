"""Orders: lines of a product and a quantity."""

from dataclasses import dataclass

from ledger.money import round2
from ledger.products import Product


@dataclass
class Line:
    product: Product
    qty: int

    @property
    def total(self) -> float:
        return round2(self.product.price * self.qty)


class Order:
    def __init__(self, order_id: str):
        self.id = order_id
        self.lines: list[Line] = []

    def add(self, product: Product, qty: int) -> None:
        if not isinstance(qty, int) or qty < 1:
            raise ValueError("quantity must be a positive integer")
        for line in self.lines:
            if line.product.sku == product.sku:
                line.qty += qty
                return
        self.lines.append(Line(product, qty))

    def remove(self, sku: str) -> None:
        before = len(self.lines)
        self.lines = [line for line in self.lines if line.product.sku != sku]
        if len(self.lines) == before:
            raise ValueError(f"no line for {sku}")

    def subtotal(self) -> float:
        return round2(sum(line.total for line in self.lines))
