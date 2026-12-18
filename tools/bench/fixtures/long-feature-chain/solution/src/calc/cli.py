"""calc command line: `calc FILE` or `calc -e SOURCE`."""

import argparse
import sys

from calc.errors import CalcError
from calc.interp import run
from calc.show import format_error, show


def main(argv=None) -> int:
    p = argparse.ArgumentParser(prog="calc")
    p.add_argument("file", nargs="?", help="a program file")
    p.add_argument("-e", dest="source", help="a program given inline")
    args = p.parse_args(argv)
    if (args.file is None) == (args.source is None):
        p.error("give a FILE or -e SOURCE")
    source = args.source
    if args.file is not None:
        try:
            with open(args.file, encoding="utf-8") as f:
                source = f.read()
        except OSError as e:
            print(f"error: cannot read {args.file}: {e.strerror}", file=sys.stderr)
            return 1
    try:
        value = run(source)
    except CalcError as e:
        print(format_error(source, e), file=sys.stderr)
        return 1
    if value is not None:
        print(show(value))
    return 0
