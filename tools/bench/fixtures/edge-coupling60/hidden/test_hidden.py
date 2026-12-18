"""Hidden acceptance tests for edge-coupling60: copied in after a run, never shown to it."""

import pytest

from ledger.book import Book


def test_deposit_withdraw_balance():
    b = Book()
    b.deposit("alice", 100)
    b.withdraw("alice", 30)
    assert b.balance("alice") == 70
    assert b.balance("nobody") == 0


@pytest.mark.parametrize("amount", [0, -5, 1.5, "10", True])
def test_bad_amounts(amount):
    b = Book()
    with pytest.raises(ValueError):
        b.deposit("a", amount)


def test_overdraw_rejected_and_unchanged():
    b = Book()
    b.deposit("a", 10)
    with pytest.raises(ValueError):
        b.withdraw("a", 11)
    assert b.balance("a") == 10
    assert b.history("a") == [("deposit", 10)]


def test_transfer_moves_money():
    b = Book()
    b.deposit("a", 50)
    b.transfer("a", "b", 20)
    assert (b.balance("a"), b.balance("b")) == (30, 20)


def test_transfer_insufficient_is_atomic():
    b = Book()
    b.deposit("a", 5)
    with pytest.raises(ValueError):
        b.transfer("a", "b", 6)
    assert (b.balance("a"), b.balance("b")) == (5, 0)
    assert b.history("b") == []


def test_transfer_to_self_rejected():
    b = Book()
    b.deposit("a", 5)
    with pytest.raises(ValueError):
        b.transfer("a", "a", 1)


def test_transfer_bad_amount():
    b = Book()
    b.deposit("a", 5)
    with pytest.raises(ValueError):
        b.transfer("a", "b", 0)


def test_history_in_order_with_kinds():
    b = Book()
    b.deposit("a", 40)
    b.withdraw("a", 10)
    b.transfer("a", "b", 5)
    b.transfer("b", "a", 2)
    assert b.history("a") == [("deposit", 40), ("withdraw", 10), ("transfer_out", 5), ("transfer_in", 2)]
    assert b.history("b") == [("transfer_in", 5), ("transfer_out", 2)]
    assert b.history("zed") == []


def test_history_is_a_copy():
    b = Book()
    b.deposit("a", 1)
    b.history("a").append(("deposit", 99))
    assert b.history("a") == [("deposit", 1)]


def test_report_sorted_lines():
    b = Book()
    b.deposit("carol", 7)
    b.deposit("alice", 3)
    b.transfer("carol", "bob", 7)
    assert b.report() == "alice: 3\nbob: 7\ncarol: 0"


def test_report_empty():
    assert Book().report() == ""
