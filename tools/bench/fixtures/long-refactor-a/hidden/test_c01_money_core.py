import pytest

from ledger.money import Money


def test_cents_and_equality():
    assert Money(1234).cents == 1234
    assert Money(5) == Money(5) and Money(5) != Money(6)
    assert hash(Money(5)) == hash(Money(5))
    assert Money(0) == Money()


@pytest.mark.parametrize("bad", [1.5, "12", True, None])
def test_constructor_takes_only_int(bad):
    with pytest.raises(TypeError):
        Money(bad)


@pytest.mark.parametrize("text,cents", [("12", 1200), ("12.3", 1230), ("12.30", 1230), ("$1,234.50", 123450),
                                        ("-$3.00", -300), ("-3", -300), (" 0.07 ", 7)])
def test_parse(text, cents):
    assert Money.parse(text) == Money(cents)


@pytest.mark.parametrize("text", ["", "abc", "1.234", "1,23", "$", "--1", "1.2.3"])
def test_parse_rejects(text):
    with pytest.raises(ValueError):
        Money.parse(text)


@pytest.mark.parametrize("cents,text,plain", [(123450, "$1,234.50", "1234.50"), (-300, "-$3.00", "-3.00"),
                                              (7, "$0.07", "0.07"), (0, "$0.00", "0.00"), (-5, "-$0.05", "-0.05")])
def test_str_and_plain(cents, text, plain):
    assert str(Money(cents)) == text
    assert Money(cents).plain() == plain


def test_arithmetic_and_order():
    assert Money(10) + Money(20) == Money(30)
    assert Money(10) - Money(25) == Money(-15)
    assert -Money(4) == Money(-4)
    assert Money(7) * 3 == Money(21) and 3 * Money(7) == Money(21)
    assert Money(1) < Money(2) <= Money(2) and Money(3) > Money(2)
    assert not Money(0) and Money(1)
    assert max(Money(3), Money(9)) == Money(9)


@pytest.mark.parametrize("op", [lambda: Money(1) + 1, lambda: Money(1) + 0.5, lambda: Money(1) * 1.5,
                                lambda: Money(1) < 2, lambda: sum([Money(1), Money(2)])])
def test_mixing_with_numbers_is_a_type_error(op):
    with pytest.raises(TypeError):
        op()


def test_money_is_not_equal_to_numbers():
    assert Money(100) != 1 and Money(100) != 1.0
