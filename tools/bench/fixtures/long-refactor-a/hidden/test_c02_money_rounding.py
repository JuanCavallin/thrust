from decimal import Decimal

import pytest

from ledger.money import ZERO, Money, total


@pytest.mark.parametrize("cents,rate,want", [(1000, "0.0725", 73), (1000, Decimal("0.0625"), 63), (1999, "0.15", 300),
                                             (-1000, "0.0725", -73), (1, "0.5", 1), (3, "0.5", 2), (100, 3, 300)])
def test_multiply_rounds_half_up(cents, rate, want):
    assert Money(cents).multiply(rate) == Money(want)


def test_multiply_refuses_float():
    with pytest.raises(TypeError):
        Money(100).multiply(0.5)


@pytest.mark.parametrize("cents,n,want", [(10000, 3, [3334, 3333, 3333]), (5, 3, [2, 2, 1]), (0, 2, [0, 0]),
                                          (-10, 3, [-4, -3, -3]), (100, 1, [100])])
def test_allocate(cents, n, want):
    parts = Money(cents).allocate(n)
    assert parts == [Money(c) for c in want]
    assert total(parts) == Money(cents)


@pytest.mark.parametrize("n", [0, -1])
def test_allocate_rejects(n):
    with pytest.raises(ValueError):
        Money(100).allocate(n)


@pytest.mark.parametrize("cents,n,want", [(1000, 3, 333), (1001, 2, 501), (-1001, 2, -501), (5, 2, 3)])
def test_divide_rounds_half_up(cents, n, want):
    assert Money(cents).divide(n) == Money(want)


def test_total_and_zero():
    assert total([]) == ZERO == Money(0)
    assert total(Money(10) for _ in range(3)) == Money(30)


@pytest.mark.parametrize("value,cents", [(12.5, 1250), (0.1, 10), (2.675, 268), ("19.99", 1999), (3, 300)])
def test_from_legacy(value, cents):
    assert Money.from_legacy(value) == Money(cents)
