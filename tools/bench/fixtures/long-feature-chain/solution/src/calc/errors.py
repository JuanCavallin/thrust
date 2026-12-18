"""The one error type of calc: a message at a 1-based line and column."""


class CalcError(ValueError):
    def __init__(self, message: str, line: int, col: int):
        self.message, self.line, self.col = message, line, col
        super().__init__(f"line {line}, col {col}: {message}")

    @classmethod
    def at(cls, tok, message: str) -> "CalcError":
        return cls(message, tok.line, tok.col)
