"""The interpreter: scopes, operators, calls."""

import sys

from calc import ast
from calc.builtins import BUILTINS
from calc.errors import CalcError
from calc.parser import parse
from calc.values import Builtin, Function, equal, is_num, type_name

MAX_DEPTH = 100


class Scope:
    def __init__(self, parent: "Scope | None" = None, values: dict | None = None):
        self.vars = dict(values or {})
        self.parent = parent

    def find(self, name: str) -> "Scope | None":
        scope = self
        while scope is not None and name not in scope.vars:
            scope = scope.parent
        return scope


def _arith(op, a, b, tok):
    if not (is_num(a) and is_num(b)):
        raise CalcError.at(tok, f"cannot apply {op} to {type_name(a)} and {type_name(b)}")
    if op == "-":
        return a - b
    if op in ("/", "//", "%") and b == 0:
        raise CalcError.at(tok, "division by zero")
    if op == "/":
        return a / b
    if op == "//":
        return a // b
    if op == "%":
        return a % b
    if a == 0 and b < 0:
        raise CalcError.at(tok, "division by zero")
    try:
        result = a ** b
    except OverflowError:
        raise CalcError.at(tok, "number too large") from None
    if isinstance(result, complex):
        raise CalcError.at(tok, "math error")
    return result


def binary(op, a, b, tok):
    if op == "+":
        if (is_num(a) and is_num(b)) or (type_name(a) == type_name(b) and isinstance(a, (str, list))):
            return a + b
        raise CalcError.at(tok, f"cannot add {type_name(a)} and {type_name(b)}")
    if op == "*":
        if is_num(a) and is_num(b):
            return a * b
        for seq, n in ((a, b), (b, a)):
            if isinstance(seq, (str, list)) and type_name(n) == "int":
                return seq * n
        raise CalcError.at(tok, f"cannot multiply {type_name(a)} and {type_name(b)}")
    if op == "==":
        return equal(a, b)
    if op == "!=":
        return not equal(a, b)
    if op in ("<", "<=", ">", ">="):
        if not ((is_num(a) and is_num(b)) or (isinstance(a, str) and isinstance(b, str))):
            raise CalcError.at(tok, f"cannot compare {type_name(a)} and {type_name(b)}")
        return {"<": a < b, "<=": a <= b, ">": a > b, ">=": a >= b}[op]
    return _arith(op, a, b, tok)


class Interpreter:
    """Keeps its global variables and functions across run() calls."""

    def __init__(self):
        self.builtins = Scope(None, BUILTINS)
        self.globals = Scope(self.builtins)
        self.depth = 0

    def run(self, source: str):
        """The value of the last statement of source; None when it has none."""
        stmts = parse(source)
        sys.setrecursionlimit(max(sys.getrecursionlimit(), 20000))
        value = None
        for stmt in stmts:
            value = self.exec(stmt, self.globals)
        return value

    def exec(self, stmt, scope: Scope):
        if isinstance(stmt, ast.Let):
            scope.vars[stmt.name] = value = self.eval(stmt.expr, scope)
            return value
        if isinstance(stmt, ast.Assign):
            target = scope.find(stmt.name)
            if target is None:
                raise CalcError.at(stmt.tok, f"undefined variable {stmt.name}")
            if target is self.builtins:
                raise CalcError.at(stmt.tok, f"cannot assign to builtin {stmt.name}")
            target.vars[stmt.name] = value = self.eval(stmt.expr, scope)
            return value
        if isinstance(stmt, ast.FnDef):
            scope.vars[stmt.name] = fn = Function(stmt.name, stmt.params, stmt.body, scope)
            return fn
        return self.eval(stmt, scope)

    def eval(self, node, scope: Scope):
        return getattr(self, f"eval_{type(node).__name__}")(node, scope)

    def eval_Lit(self, node, scope):
        return node.value

    def eval_Name(self, node, scope):
        found = scope.find(node.name)
        if found is None:
            raise CalcError.at(node.tok, f"undefined variable {node.name}")
        return found.vars[node.name]

    def eval_ListLit(self, node, scope):
        return [self.eval(item, scope) for item in node.items]

    def _bool(self, value, tok):
        if not isinstance(value, bool):
            raise CalcError.at(tok, f"expected bool, got {type_name(value)}")
        return value

    def eval_Unary(self, node, scope):
        value = self.eval(node.operand, scope)
        if node.op == "not":
            return not self._bool(value, node.tok)
        if not is_num(value):
            raise CalcError.at(node.tok, f"cannot negate {type_name(value)}")
        return -value

    def eval_Binary(self, node, scope):
        left = self.eval(node.left, scope)
        if node.op in ("and", "or"):
            if self._bool(left, node.tok) == (node.op == "or"):
                return left
            return self._bool(self.eval(node.right, scope), node.tok)
        return binary(node.op, left, self.eval(node.right, scope), node.tok)

    def eval_If(self, node, scope):
        if self._bool(self.eval(node.cond, scope), node.tok):
            return self.eval(node.then, scope)
        return self.eval(node.other, scope)

    def eval_Index(self, node, scope):
        target = self.eval(node.target, scope)
        index = self.eval(node.index, scope)
        if not isinstance(target, (str, list)):
            raise CalcError.at(node.tok, f"cannot index {type_name(target)}")
        if type_name(index) != "int":
            raise CalcError.at(node.tok, f"index must be int, got {type_name(index)}")
        if not -len(target) <= index < len(target):
            raise CalcError.at(node.tok, "index out of range")
        return target[index]

    def eval_Call(self, node, scope):
        fn = self.eval(node.callee, scope)
        return self.call(fn, [self.eval(a, scope) for a in node.args], node.tok)

    def call(self, fn, args: list, tok):
        if isinstance(fn, Builtin):
            hi = fn.max_args if fn.max_args is not None else len(args)
            if not fn.min_args <= len(args) <= hi:
                raise CalcError.at(tok, f"wrong number of arguments to {fn.name}: expected {fn.min_args}"
                                        f"{'' if fn.max_args == fn.min_args else ' or more' if fn.max_args is None else f' to {fn.max_args}'}"
                                        f", got {len(args)}")
            return fn.fn(self, args, tok)
        if not isinstance(fn, Function):
            raise CalcError.at(tok, f"not callable: {type_name(fn)}")
        if len(args) != len(fn.params):
            raise CalcError.at(tok, f"wrong number of arguments to {fn.name}: expected {len(fn.params)}, got {len(args)}")
        if self.depth >= MAX_DEPTH:
            raise CalcError.at(tok, "recursion too deep")
        self.depth += 1
        try:
            return self.eval(fn.body, Scope(fn.scope, dict(zip(fn.params, args))))
        finally:
            self.depth -= 1


def run(source: str):
    """Runs source in a fresh interpreter; the value of its last statement."""
    return Interpreter().run(source)


def evaluate(text: str):
    """The old single-expression API, kept for compatibility."""
    return run(text)
