"""Stock levels and their value at catalog prices."""

from ledger.money import round2
from ledger.products import Product


class Inventory:
    def __init__(self, catalog: dict[str, Product]):
        self.catalog = catalog
        self._stock: dict[str, int] = {}

    def _check(self, sku: str, qty: int) -> None:
        if sku not in self.catalog:
            raise ValueError(f"unknown sku {sku}")
        if not isinstance(qty, int) or qty < 1:
            raise ValueError("quantity must be a positive integer")

    def add(self, sku: str, qty: int) -> None:
        self._check(sku, qty)
        self._stock[sku] = self.quantity(sku) + qty

    def remove(self, sku: str, qty: int) -> None:
        self._check(sku, qty)
        if qty > self.quantity(sku):
            raise ValueError(f"only {self.quantity(sku)} of {sku} in stock")
        self._stock[sku] = self.quantity(sku) - qty

    def quantity(self, sku: str) -> int:
        return self._stock.get(sku, 0)

    def value_of(self, sku: str) -> float:
        return round2(self.catalog[sku].price * self.quantity(sku))

    def valuation(self) -> float:
        return round2(sum(self.value_of(sku) for sku in self._stock))

    def low_stock(self, threshold: int) -> list[str]:
        return sorted(sku for sku in self.catalog if self.quantity(sku) < threshold)
