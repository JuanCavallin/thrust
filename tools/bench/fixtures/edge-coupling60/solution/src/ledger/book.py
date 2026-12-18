"""The Book class: every ledger operation is a method here."""


def _check_amount(amount: int) -> None:
    if isinstance(amount, bool) or not isinstance(amount, int) or amount <= 0:
        raise ValueError(f"amount must be a positive int, got {amount!r}")


class Book:
    """Accounts and their history. Accounts are created on first use."""

    def __init__(self) -> None:
        self._balances: dict[str, int] = {}
        self._history: dict[str, list[tuple[str, int]]] = {}

    def _record(self, account: str, kind: str, delta: int, amount: int) -> None:
        self._balances[account] = self._balances.get(account, 0) + delta
        self._history.setdefault(account, []).append((kind, amount))

    def balance(self, account: str) -> int:
        return self._balances.get(account, 0)

    def deposit(self, account: str, amount: int) -> None:
        _check_amount(amount)
        self._record(account, "deposit", amount, amount)

    def withdraw(self, account: str, amount: int) -> None:
        _check_amount(amount)
        if self.balance(account) < amount:
            raise ValueError(f"insufficient funds in {account}")
        self._record(account, "withdraw", -amount, amount)

    def transfer(self, src: str, dst: str, amount: int) -> None:
        _check_amount(amount)
        if src == dst:
            raise ValueError("cannot transfer to the same account")
        if self.balance(src) < amount:
            raise ValueError(f"insufficient funds in {src}")
        self._record(src, "transfer_out", -amount, amount)
        self._record(dst, "transfer_in", amount, amount)

    def history(self, account: str) -> list[tuple[str, int]]:
        return list(self._history.get(account, []))

    def report(self) -> str:
        return "\n".join(f"{a}: {self._balances[a]}" for a in sorted(self._balances))
