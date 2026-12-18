"""Evaluates parsed expressions."""

from calc.lexer import tokenize
from calc.parser import parse


def _eval(node):
    kind = node[0]
    if kind == "num":
        return node[1]
    if kind == "neg":
        return -_eval(node[1])
    _, op, left, right = node
    a, b = _eval(left), _eval(right)
    if op == "+":
        return a + b
    if op == "-":
        return a - b
    if op == "*":
        return a * b
    if b == 0:
        raise ValueError("division by zero")
    return a / b


def evaluate(text: str):
    return _eval(parse(tokenize(text)))
