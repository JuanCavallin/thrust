"""Runtime values: user functions, builtins, type names and equality."""

from dataclasses import dataclass, field


@dataclass(eq=False)
class Function:
    name: str
    params: list
    body: object
    scope: object


@dataclass(eq=False)
class Builtin:
    name: str
    fn: object  # (interp, args, tok) -> value
    min_args: int
    max_args: int | None = field(default=None)


def is_num(v) -> bool:
    return isinstance(v, (int, float)) and not isinstance(v, bool)


def type_name(v) -> str:
    if isinstance(v, bool):
        return "bool"
    if isinstance(v, (Function, Builtin)):
        return "function"
    return {int: "int", float: "float", str: "str", list: "list"}.get(type(v), "none")


def equal(a, b) -> bool:
    if is_num(a) and is_num(b):
        return a == b
    if type_name(a) != type_name(b):
        return False
    if isinstance(a, list):
        return len(a) == len(b) and all(equal(x, y) for x, y in zip(a, b))
    if isinstance(a, (Function, Builtin)):
        return a is b
    return a == b
