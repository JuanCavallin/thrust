"""Syntax tree nodes. `tok` is the token an error in that node is reported at."""

from dataclasses import dataclass

from calc.lexer import Token


@dataclass
class Lit:
    value: object


@dataclass
class Name:
    name: str
    tok: Token


@dataclass
class ListLit:
    items: list
    tok: Token


@dataclass
class Unary:
    op: str
    operand: object
    tok: Token


@dataclass
class Binary:
    op: str
    left: object
    right: object
    tok: Token


@dataclass
class If:
    cond: object
    then: object
    other: object
    tok: Token


@dataclass
class Call:
    callee: object
    args: list
    tok: Token


@dataclass
class Index:
    target: object
    index: object
    tok: Token


@dataclass
class Let:
    name: str
    expr: object


@dataclass
class Assign:
    name: str
    expr: object
    tok: Token


@dataclass
class FnDef:
    name: str
    params: list
    body: object
