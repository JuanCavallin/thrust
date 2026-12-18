"""Products and the catalog file: one `sku,name,price` per line, `#` starts a comment."""

from dataclasses import dataclass

from ledger.money import ZERO, Money


@dataclass(frozen=True)
class Product:
    sku: str
    name: str
    price: Money

    def __post_init__(self):
        if not isinstance(self.price, Money):
            raise TypeError("a price is Money")


def load_catalog(text: str) -> dict[str, Product]:
    catalog: dict[str, Product] = {}
    for n, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = [p.strip() for p in line.split(",")]
        if len(parts) != 3:
            raise ValueError(f"line {n}: expected sku,name,price")
        sku, name, price = parts
        if sku in catalog:
            raise ValueError(f"line {n}: duplicate sku {sku}")
        amount = Money.parse(price)
        if amount < ZERO:
            raise ValueError(f"line {n}: negative price")
        catalog[sku] = Product(sku, name, amount)
    return catalog


def dump_catalog(catalog: dict[str, Product]) -> str:
    return "".join(f"{p.sku},{p.name},{p.price.plain()}\n" for p in catalog.values())
