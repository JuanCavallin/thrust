from pathlib import Path

from ledger.cli import main


def test_split_sums_exactly(capsys):
    assert main(["split", "100", "3"]) == 0
    assert capsys.readouterr().out == "$33.34\n$33.33\n$33.33\n"


def test_invoice_tax_half_up(catalog_file, capsys):
    assert main(["invoice", catalog_file, "CA", "A1:100", "--id", "7"]) == 0
    out = capsys.readouterr().out
    assert "Tax: $0.73\n" in out and out.endswith("Total: $10.73\n")


def test_value(catalog_file, tmp_path, capsys):
    stock = tmp_path / "stock.csv"
    stock.write_text("A1,3\nD4,2\n", encoding="utf-8")
    assert main(["value", catalog_file, str(stock)]) == 0
    assert capsys.readouterr().out == "Inventory value: $2,469.30\n"


def test_bad_amount_is_an_error(capsys):
    assert main(["split", "1.005", "2"]) == 1
    assert capsys.readouterr().err.startswith("error: ")
