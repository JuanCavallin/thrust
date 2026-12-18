"""calc command line: evaluates one expression."""

import sys

from calc.evaluator import evaluate


def main(argv=None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if len(argv) != 1:
        print("usage: calc EXPR", file=sys.stderr)
        return 2
    try:
        print(evaluate(argv[0]))
    except ValueError as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    return 0
