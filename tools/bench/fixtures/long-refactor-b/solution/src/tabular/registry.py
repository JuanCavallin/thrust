"""Format and op registries, and plugins that add to them.

A format is a class with `read(self, text) -> Table` and `write(self, table) -> str`, registered
with `@register_format(name)`. An op is a function `(table, arg) -> Table`, registered with
`@register_op(name)`. A plugin is a module that registers formats or ops when imported.
"""

import importlib

from tabular.errors import PluginError, RegistryError, UnknownFormatError, UnknownOpError

_formats: dict[str, type] = {}
_ops: dict = {}


def register_format(name: str):
    def deco(cls):
        if name in _formats:
            raise RegistryError(f"format {name} is already registered")
        cls.name = name
        _formats[name] = cls
        return cls
    return deco


def unregister_format(name: str) -> None:
    if _formats.pop(name, None) is None:
        raise RegistryError(f"format {name} is not registered")


def get_format(name: str):
    if name not in _formats:
        raise UnknownFormatError(name)
    return _formats[name]()


def format_names() -> list[str]:
    return sorted(_formats)


def register_op(name: str):
    def deco(fn):
        if name in _ops:
            raise RegistryError(f"op {name} is already registered")
        _ops[name] = fn
        return fn
    return deco


def unregister_op(name: str) -> None:
    if _ops.pop(name, None) is None:
        raise RegistryError(f"op {name} is not registered")


def get_op(name: str):
    if name not in _ops:
        raise UnknownOpError(name)
    return _ops[name]


def op_names() -> list[str]:
    return sorted(_ops)


def load_plugins(modules) -> None:
    for module in modules:
        try:
            importlib.import_module(module)
        except ImportError as e:
            raise PluginError(module, f"cannot import ({e})") from e
