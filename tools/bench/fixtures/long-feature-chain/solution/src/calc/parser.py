"""Parses a program: statements separated by newlines or `;`.

Precedence, lowest first: if-then-else, or, and, not, comparisons (not chained), + -,
* / // %, unary -, ^ (right-associative, its exponent may be negated), calls and indexing.
"""

from calc import ast
from calc.errors import CalcError
from calc.lexer import Token, tokenize

COMPARISONS = ("==", "!=", "<", "<=", ">", ">=")


def _describe(tok: Token) -> str:
    if tok.kind == "eof":
        return "end of input"
    if tok.kind == "newline":
        return "end of line"
    if tok.kind == "string":
        return "string"
    return f"'{tok.value}'"


class Parser:
    def __init__(self, tokens: list[Token]):
        self.toks = tokens
        self.i = 0

    def peek(self, ahead: int = 0) -> Token:
        return self.toks[min(self.i + ahead, len(self.toks) - 1)]

    def take(self) -> Token:
        tok = self.peek()
        self.i += 1
        return tok

    def at_op(self, *ops) -> bool:
        return self.peek().kind == "op" and self.peek().value in ops

    def at_kw(self, kw: str) -> bool:
        return self.peek().kind == "keyword" and self.peek().value == kw

    def fail(self, tok: Token | None = None):
        tok = tok or self.peek()
        raise CalcError.at(tok, f"unexpected {_describe(tok)}")

    def expect_op(self, op: str) -> Token:
        if not self.at_op(op):
            self.fail()
        return self.take()

    def expect_kw(self, kw: str) -> Token:
        if not self.at_kw(kw):
            self.fail()
        return self.take()

    def expect_name(self) -> Token:
        if self.peek().kind != "name":
            self.fail()
        return self.take()

    def program(self) -> list:
        stmts = []
        while True:
            while self.peek().kind == "newline" or self.at_op(";"):
                self.take()
            if self.peek().kind == "eof":
                return stmts
            stmts.append(self.statement())
            if not (self.peek().kind in ("newline", "eof") or self.at_op(";")):
                self.fail()

    def statement(self):
        if self.at_kw("let"):
            self.take()
            name = self.expect_name()
            self.expect_op("=")
            return ast.Let(name.value, self.expr())
        if self.at_kw("fn"):
            self.take()
            name = self.expect_name()
            self.expect_op("(")
            params: list[str] = []
            while not self.at_op(")"):
                if params:
                    self.expect_op(",")
                p = self.expect_name()
                if p.value in params:
                    raise CalcError.at(p, f"duplicate parameter {p.value}")
                params.append(p.value)
            self.take()
            self.expect_op("=")
            return ast.FnDef(name.value, params, self.expr())
        if self.peek().kind == "name" and self.peek(1).kind == "op" and self.peek(1).value == "=":
            name = self.take()
            self.take()
            return ast.Assign(name.value, self.expr(), name)
        return self.expr()

    def expr(self):
        if self.at_kw("if"):
            tok = self.take()
            cond = self.expr()
            self.expect_kw("then")
            then = self.expr()
            self.expect_kw("else")
            return ast.If(cond, then, self.expr(), tok)
        return self.or_()

    def or_(self):
        node = self.and_()
        while self.at_kw("or"):
            tok = self.take()
            node = ast.Binary("or", node, self.and_(), tok)
        return node

    def and_(self):
        node = self.not_()
        while self.at_kw("and"):
            tok = self.take()
            node = ast.Binary("and", node, self.not_(), tok)
        return node

    def not_(self):
        if self.at_kw("not"):
            tok = self.take()
            return ast.Unary("not", self.not_(), tok)
        return self.comparison()

    def comparison(self):
        node = self.additive()
        if self.at_op(*COMPARISONS):
            tok = self.take()
            node = ast.Binary(tok.value, node, self.additive(), tok)
            if self.at_op(*COMPARISONS):
                raise CalcError.at(self.peek(), "chained comparison")
        return node

    def additive(self):
        node = self.term()
        while self.at_op("+", "-"):
            tok = self.take()
            node = ast.Binary(tok.value, node, self.term(), tok)
        return node

    def term(self):
        node = self.unary()
        while self.at_op("*", "/", "//", "%"):
            tok = self.take()
            node = ast.Binary(tok.value, node, self.unary(), tok)
        return node

    def unary(self):
        if self.at_op("-"):
            tok = self.take()
            return ast.Unary("-", self.unary(), tok)
        return self.power()

    def power(self):
        node = self.postfix()
        if self.at_op("^"):
            tok = self.take()
            return ast.Binary("^", node, self.unary(), tok)
        return node

    def postfix(self):
        node = self.primary()
        while True:
            if self.at_op("("):
                tok = self.take()
                node = ast.Call(node, self.items(")"), tok)
            elif self.at_op("["):
                tok = self.take()
                index = self.expr()
                self.expect_op("]")
                node = ast.Index(node, index, tok)
            else:
                return node

    def items(self, close: str) -> list:
        out = []
        while not self.at_op(close):
            if out:
                self.expect_op(",")
            out.append(self.expr())
        self.take()
        return out

    def primary(self):
        tok = self.peek()
        if tok.kind in ("number", "string"):
            self.take()
            return ast.Lit(tok.value)
        if tok.kind == "keyword" and tok.value in ("true", "false"):
            self.take()
            return ast.Lit(tok.value == "true")
        if tok.kind == "keyword" and tok.value == "if":
            return self.expr()
        if tok.kind == "name":
            self.take()
            return ast.Name(tok.value, tok)
        if self.at_op("("):
            self.take()
            node = self.expr()
            self.expect_op(")")
            return node
        if self.at_op("["):
            self.take()
            return ast.ListLit(self.items("]"), tok)
        self.fail()


def parse(source: str) -> list:
    return Parser(tokenize(source)).program()
