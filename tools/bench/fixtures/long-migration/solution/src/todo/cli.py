"""todo command line."""

import argparse
import sys

from todo import service
from todo.export import to_csv
from todo.migrate import upgrade_file
from todo.query import by_tag, open_tasks, sorted_tasks
from todo.report import line, summary
from todo.store import load, save


def _parser():
    p = argparse.ArgumentParser(prog="todo")
    p.add_argument("--file", default="todo.json")
    sub = p.add_subparsers(dest="cmd", required=True)
    a = sub.add_parser("add")
    a.add_argument("title")
    a.add_argument("--due")
    a.add_argument("--tag", action="append", default=[])
    a.add_argument("--priority", default="normal")
    for name in ("done", "reopen", "archive"):
        sub.add_parser(name).add_argument("id", type=int)
    for name in ("tag", "untag"):
        s = sub.add_parser(name)
        s.add_argument("id", type=int)
        s.add_argument("name")
    n = sub.add_parser("note")
    n.add_argument("id", type=int)
    n.add_argument("text")
    pr = sub.add_parser("priority")
    pr.add_argument("id", type=int)
    pr.add_argument("level")
    ls = sub.add_parser("list")
    ls.add_argument("--tag")
    ls.add_argument("--all", action="store_true")
    sub.add_parser("report")
    sub.add_parser("export")
    m = sub.add_parser("migrate", help="upgrade the file to the current version")
    m.add_argument("--no-backup", action="store_true")
    return p


def run(args) -> str:
    if args.cmd == "migrate":
        return "migrated to v2\n" if upgrade_file(args.file, backup=not args.no_backup) else "already v2\n"
    board = load(args.file)
    if args.cmd == "list":
        tasks = by_tag(board, args.tag) if args.tag else board.tasks.values() if args.all else open_tasks(board)
        return "".join(line(t) + "\n" for t in sorted_tasks(tasks))
    if args.cmd == "report":
        return summary(board)
    if args.cmd == "export":
        return to_csv(board)
    if args.cmd == "add":
        task = service.add(board, args.title, args.due, args.tag, args.priority)
        out = f"added #{task.id}\n"
    elif args.cmd in ("done", "reopen", "archive"):
        {"done": service.complete, "reopen": service.reopen, "archive": service.archive}[args.cmd](board, args.id)
        out = ""
    elif args.cmd in ("tag", "untag"):
        getattr(service, args.cmd)(board, args.id, args.name)
        out = ""
    elif args.cmd == "note":
        service.add_note(board, args.id, args.text)
        out = ""
    else:
        service.set_priority(board, args.id, args.level)
        out = ""
    save(args.file, board)
    return out


def main(argv=None) -> int:
    args = _parser().parse_args(argv)
    try:
        out = run(args)
    except ValueError as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    sys.stdout.write(out)
    return 0
