"""tabular command line: convert and formats."""

import argparse
import sys

from tabular.core import FORMATS, convert, parse_schema


def _parser():
    p = argparse.ArgumentParser(prog="tabular")
    sub = p.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("convert", help="convert a table between formats")
    c.add_argument("src")
    c.add_argument("dst")
    c.add_argument("file", nargs="?", help="input file, else stdin")
    c.add_argument("--op", action="append", default=[], help="select:a,b rename:a=b filter:c=v sort:c limit:n")
    c.add_argument("--schema", help="a:int,b:str?")
    sub.add_parser("formats", help="list the formats")
    return p


def main(argv=None):
    args = _parser().parse_args(argv)
    if args.cmd == "formats":
        for name in FORMATS:
            print(name)
        return 0
    schema = None
    if args.schema:
        schema, err = parse_schema(args.schema)
        if err:
            print(f"error: {err}", file=sys.stderr)
            return 1
    if args.file:
        with open(args.file, encoding="utf-8") as f:
            text = f.read()
    else:
        text = sys.stdin.read()
    out, err = convert(text, args.src, args.dst, args.op, schema)
    if err:
        print(f"error: {err}", file=sys.stderr)
        return 1
    sys.stdout.write(out)
    return 0
