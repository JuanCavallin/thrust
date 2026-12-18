"""Money: an exact amount of dollars held as integer cents. Floats are refused."""

import re
from decimal import ROUND_HALF_UP, Decimal
from functools import total_ordering

_AMOUNT = re.compile(r"(-)?\$?(\d{1,3}(?:,\d{3})+|\d+)(?:\.(\d{1,2}))?")


def _half_up(value: Decimal) -> int:
    return int(value.quantize(Decimal(1), rounding=ROUND_HALF_UP))


def _rate(rate) -> Decimal:
    if isinstance(rate, Decimal):
        return rate
    if isinstance(rate, bool) or not isinstance(rate, (int, str)):
        raise TypeError("a rate is an int, a str or a Decimal, never a float")
    return Decimal(rate)


@total_ordering
class Money:
    __slots__ = ("_cents",)

    def __init__(self, cents: int = 0):
        if type(cents) is not int:
            raise TypeError("Money takes integer cents")
        self._cents = cents

    @property
    def cents(self) -> int:
        return self._cents

    @classmethod
    def parse(cls, text: str) -> "Money":
        """Parses "12", "12.3", "12.30", "$1,234.50" or "-$3.00"."""
        m = _AMOUNT.fullmatch(text.strip())
        if not m:
            raise ValueError(f"bad amount: {text!r}")
        sign, whole, frac = m.groups()
        cents = int(whole.replace(",", "")) * 100 + int((frac or "0").ljust(2, "0"))
        return cls(-cents if sign else cents)

    @classmethod
    def from_legacy(cls, value) -> "Money":
        """A legacy float or str of dollars, rounded half up to the cent."""
        return cls(_half_up(Decimal(str(value)) * 100))

    def multiply(self, rate) -> "Money":
        """This amount times rate, rounded half up (away from zero) to the cent."""
        return Money(_half_up(Decimal(self._cents) * _rate(rate)))

    def divide(self, n: int) -> "Money":
        if type(n) is not int or n < 1:
            raise ValueError("n must be a positive integer")
        return Money(_half_up(Decimal(self._cents) / n))

    def allocate(self, n: int) -> list["Money"]:
        """n parts that sum to this amount, differing by at most one cent, larger parts first."""
        if type(n) is not int or n < 1:
            raise ValueError("n must be a positive integer")
        base, rest = divmod(abs(self._cents), n)
        sign = -1 if self._cents < 0 else 1
        return [Money(sign * (base + (1 if i < rest else 0))) for i in range(n)]

    def plain(self) -> str:
        """"1234.50", "-3.00": no dollar sign, no separators."""
        sign = "-" if self._cents < 0 else ""
        whole, frac = divmod(abs(self._cents), 100)
        return f"{sign}{whole}.{frac:02d}"

    def __str__(self) -> str:
        sign = "-" if self._cents < 0 else ""
        whole, frac = divmod(abs(self._cents), 100)
        return f"{sign}${whole:,}.{frac:02d}"

    def __repr__(self) -> str:
        return f"Money({self._cents})"

    def __add__(self, other):
        if not isinstance(other, Money):
            return NotImplemented
        return Money(self._cents + other._cents)

    def __sub__(self, other):
        if not isinstance(other, Money):
            return NotImplemented
        return Money(self._cents - other._cents)

    def __neg__(self) -> "Money":
        return Money(-self._cents)

    def __mul__(self, n):
        if type(n) is not int:
            return NotImplemented
        return Money(self._cents * n)

    __rmul__ = __mul__

    def __eq__(self, other):
        if not isinstance(other, Money):
            return NotImplemented
        return self._cents == other._cents

    def __lt__(self, other):
        if not isinstance(other, Money):
            return NotImplemented
        return self._cents < other._cents

    def __hash__(self) -> int:
        return hash(("Money", self._cents))

    def __bool__(self) -> bool:
        return self._cents != 0


ZERO = Money(0)


def total(amounts) -> Money:
    """The sum of an iterable of Money; ZERO when empty."""
    out = ZERO
    for a in amounts:
        out = out + a
    return out
