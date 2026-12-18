"""Parses tokens into nested tuples: ("num", v), ("neg", x), ("bin", op, left, right)."""


class Parser:
    def __init__(self, tokens: list):
        self.tokens = tokens
        self.i = 0

    def peek(self):
        return self.tokens[self.i] if self.i < len(self.tokens) else None

    def take(self):
        tok = self.peek()
        if tok is None:
            raise ValueError("unexpected end of input")
        self.i += 1
        return tok

    def parse(self):
        node = self.expr()
        if self.peek() is not None:
            raise ValueError(f"unexpected {self.peek()!r}")
        return node

    def expr(self):
        node = self.term()
        while self.peek() in ("+", "-"):
            op = self.take()
            node = ("bin", op, node, self.term())
        return node

    def term(self):
        node = self.factor()
        while self.peek() in ("*", "/"):
            op = self.take()
            node = ("bin", op, node, self.factor())
        return node

    def factor(self):
        tok = self.take()
        if tok == "-":
            return ("neg", self.factor())
        if tok == "(":
            node = self.expr()
            if self.take() != ")":
                raise ValueError("expected )")
            return node
        if isinstance(tok, (int, float)):
            return ("num", tok)
        raise ValueError(f"unexpected {tok!r}")


def parse(tokens: list):
    return Parser(tokens).parse()
