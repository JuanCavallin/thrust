"""Behavior an arm must keep: these pass before and after the refactor."""

from ledger.cli import main


def test_invoice_output(catalog_file, capsys):
    assert main(["invoice", catalog_file, "OR", "B2:2", "C3:1", "--discount", "1.99", "--id", "3"]) == 0
    assert capsys.readouterr().out == (
        "Invoice 3 (OR)\n  Bread x2: $4.50\n  Cheese x1: $19.99\nSubtotal: $24.49\n"
        "Discount: -$1.99\nTax: $0.00\nTotal: $22.50\n"
    )


def test_split_even(capsys):
    assert main(["split", "$1,000", "4"]) == 0
    assert capsys.readouterr().out == "$250.00\n" * 4


def test_unknown_sku(catalog_file, capsys):
    assert main(["invoice", catalog_file, "OR", "Q9:1"]) == 1
    assert capsys.readouterr().err == "error: unknown sku Q9\n"


def test_unknown_region(catalog_file, capsys):
    assert main(["invoice", catalog_file, "XX", "A1:1"]) == 1
    assert capsys.readouterr().err == "error: unknown region XX\n"


def test_discount_too_large(catalog_file, capsys):
    assert main(["invoice", catalog_file, "OR", "A1:1", "--discount", "5"]) == 1
    assert "discount" in capsys.readouterr().err
