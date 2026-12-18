Refactor the `tabular` package in this repo (source in `src/tabular/`, tests in `tests/`, run with
`python -m pytest -q`). Standard library only. Today everything lives in the god-module
`tabular/core.py`, formats and ops are `if/elif` chains, and every function returns a
`(result, error)` pair. Split it into a package with registries and plugins, and replace the
error pairs with typed exceptions everywhere. Every error message text stays exactly as today.

1. `tabular/errors.py`: `TabularError(Exception)` (not a `ValueError`) and its subclasses:
   `ParseError(fmt, line, message)` with `.format`, `.line`, `.message`, text
   `"<fmt> line <n>: <message>"`, or `"<fmt>: <message>"` when `line` is None (empty input);
   `WriteError(fmt, message)` (`"<fmt>: <message>"`); `UnknownFormatError(name)` and
   `UnknownOpError(name)` with `.name` (`"unknown format x"`, `"unknown op x"`);
   `TransformError(op, message)` with `.op` (`"<op>: <message>"`); `SchemaError(problems)` with
   `.problems`, text `"schema: " + "; ".join(problems)`; `RegistryError`; and
   `PluginError(module, reason)` with `.module`, text `"plugin <module>: <reason>"`.
2. `tabular/table.py`: `Table` (moved, unchanged).
3. `tabular/registry.py`: `register_format(name)` class decorator (a format class has
   `read(self, text) -> Table` and `write(self, table) -> str`), `unregister_format(name)`,
   `get_format(name)` (an instance), `format_names()` (sorted); `register_op(name)` for functions
   `(table, arg) -> Table`, `unregister_op`, `get_op`, `op_names()`. Registering a taken name or
   unregistering an unknown one is a `RegistryError`; an unknown name is `UnknownFormatError` /
   `UnknownOpError`. `load_plugins(modules)` imports each module (which registers what it
   adds); an import failure is a `PluginError`.
4. `tabular/formats/`: one module per format, `csv_format.py`, `tsv_format.py`,
   `jsonl_format.py`, `kv_format.py`, each registering its class; same parsing and writing rules
   as today, raising `ParseError` (with the line number) and `WriteError`. Importing `tabular`
   registers the four built-in formats and the five built-in ops.
5. `tabular/transforms.py`: the ops `select`, `rename`, `filter`, `sort`, `limit` registered in
   the op registry, and `apply_op(table, spec) -> Table`, raising `TransformError` /
   `UnknownOpError`.
6. `tabular/schema.py`: `parse_schema(spec)` (raises `SchemaError([...])`, same texts as today)
   and `check_schema(table, schema) -> None` raising `SchemaError` with the problem list.
7. `tabular/convert.py`: `read(text, fmt)`, `write(table, fmt)` and
   `convert(text, src, dst, ops=(), schema=None) -> str` (schema before ops, as today), through
   the registries; errors propagate as typed exceptions.
8. `tabular/core.py` becomes a thin compatibility shim (no `if/elif` dispatch, no parsing of its
   own) that keeps the old `(result, error)` API: `Table`, `FORMATS`, `read_*`/`write_*` for each
   format, `read`, `write`, `apply_op`, `parse_schema`, `check_schema` (a list of problems) and
   `convert`, with the same results and error strings as before.
9. `tabular/cli.py`: same commands and output; `formats` lists `format_names()` (so plugin
   formats show); a global `--plugin MODULE` (repeatable, before the subcommand) loads plugins.
   Errors print `error: <message>` to stderr with exit codes: parse 3, schema 4, transform 5,
   unknown format or op 6, plugin 7, any other `TabularError` 1 (argparse usage stays 2).
