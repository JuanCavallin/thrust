"""tabular command line: convert and formats.

Exit codes: 0 ok, 1 another tabular error, 2 usage, 3 parse, 4 schema, 5 transform,
6 unknown format or op, 7 plugin.
"""

import argparse
import sys

from tabular.convert import convert
from tabular.errors import (ParseError, PluginError, SchemaError, TabularError, TransformError,
                            UnknownFormatError, UnknownOpError)
from tabular.registry import format_names, load_plugins
from tabular.schema import parse_schema

EXIT_CODES = [(ParseError, 3), (SchemaError, 4), (TransformError, 5), (UnknownFormatError, 6),
              (UnknownOpError, 6), (PluginError, 7)]


def _parser():
    p = argparse.ArgumentParser(prog="tabular")
    p.add_argument("--plugin", action="append", default=[], help="a module to import first")
    sub = p.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("convert", help="convert a table between formats")
    c.add_argument("src")
    c.add_argument("dst")
    c.add_argument("file", nargs="?", help="input file, else stdin")
    c.add_argument("--op", action="append", default=[], help="select:a,b rename:a=b filter:c=v sort:c limit:n")
    c.add_argument("--schema", help="a:int,b:str?")
    sub.add_parser("formats", help="list the formats")
    return p


def run(args) -> str:
    load_plugins(args.plugin)
    if args.cmd == "formats":
        return "".join(f"{name}\n" for name in format_names())
    schema = parse_schema(args.schema) if args.schema else None
    if args.file:
        with open(args.file, encoding="utf-8") as f:
            text = f.read()
    else:
        text = sys.stdin.read()
    return convert(text, args.src, args.dst, args.op, schema)


def main(argv=None):
    args = _parser().parse_args(argv)
    try:
        out = run(args)
    except TabularError as e:
        print(f"error: {e}", file=sys.stderr)
        return next((code for cls, code in EXIT_CODES if isinstance(e, cls)), 1)
    sys.stdout.write(out)
    return 0
