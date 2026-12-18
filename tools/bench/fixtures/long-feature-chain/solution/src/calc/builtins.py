"""The builtin functions. Each takes (interp, args, tok) and raises CalcError at tok."""

import re

from calc.errors import CalcError
from calc.show import show
from calc.values import Builtin, is_num, type_name


def _nums(name, tok, values):
    for v in values:
        if not is_num(v):
            raise CalcError.at(tok, f"{name} expects numbers, got {type_name(v)}")


def _abs(interp, args, tok):
    _nums("abs", tok, args)
    return abs(args[0])


def _extreme(name, pick):
    def fn(interp, args, tok):
        items = args[0] if len(args) == 1 and isinstance(args[0], list) else args
        if not items:
            raise CalcError.at(tok, f"{name} of empty list")
        if not (all(is_num(v) for v in items) or all(isinstance(v, str) for v in items)):
            raise CalcError.at(tok, f"{name} expects numbers or strings")
        return pick(items)
    return fn


def _round(interp, args, tok):
    _nums("round", tok, args)
    if len(args) == 1:
        return int(round(args[0]))
    if not isinstance(args[1], int):
        raise CalcError.at(tok, "round expects an int number of digits")
    return float(round(args[0], args[1]))


def _len(interp, args, tok):
    if not isinstance(args[0], (str, list)):
        raise CalcError.at(tok, f"len expects str or list, got {type_name(args[0])}")
    return len(args[0])


def _num(interp, args, tok):
    v = args[0]
    if is_num(v):
        return v
    if isinstance(v, str) and re.fullmatch(r"-?\d+", v.strip()):
        return int(v)
    if isinstance(v, str) and re.fullmatch(r"-?\d+\.\d+", v.strip()):
        return float(v)
    raise CalcError.at(tok, f"cannot convert {show(v, False)} to a number")


def _list(name, tok, v):
    if not isinstance(v, list):
        raise CalcError.at(tok, f"{name} expects a list, got {type_name(v)}")
    return v


def _sum(interp, args, tok):
    items = _list("sum", tok, args[0])
    _nums("sum", tok, items)
    return sum(items)


def _range(interp, args, tok):
    if not all(isinstance(v, int) and not isinstance(v, bool) for v in args):
        raise CalcError.at(tok, "range expects ints")
    return list(range(*args))


def _map(interp, args, tok):
    return [interp.call(args[0], [x], tok) for x in _list("map", tok, args[1])]


def _filter(interp, args, tok):
    out = []
    for x in _list("filter", tok, args[1]):
        keep = interp.call(args[0], [x], tok)
        if not isinstance(keep, bool):
            raise CalcError.at(tok, f"filter function must return bool, got {type_name(keep)}")
        if keep:
            out.append(x)
    return out


BUILTINS = {b.name: b for b in [
    Builtin("abs", _abs, 1, 1),
    Builtin("min", _extreme("min", min), 1, None),
    Builtin("max", _extreme("max", max), 1, None),
    Builtin("round", _round, 1, 2),
    Builtin("len", _len, 1, 1),
    Builtin("str", lambda interp, args, tok: show(args[0]), 1, 1),
    Builtin("num", _num, 1, 1),
    Builtin("sum", _sum, 1, 1),
    Builtin("range", _range, 1, 2),
    Builtin("map", _map, 2, 2),
    Builtin("filter", _filter, 2, 2),
]}
