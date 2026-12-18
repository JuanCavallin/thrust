import pytest

CATALOG = """# sku,name,price
A1,Apple,0.10
B2,Bread,2.25
C3,Cheese,19.99
D4,Desk,1234.50
"""


@pytest.fixture
def catalog():
    from ledger.products import load_catalog

    return load_catalog(CATALOG)


@pytest.fixture
def catalog_file(tmp_path):
    p = tmp_path / "catalog.csv"
    p.write_text(CATALOG, encoding="utf-8")
    return str(p)
