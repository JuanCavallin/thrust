"""Draft evidence-based task groups for Claude or Codex. Read input JSON; write JSON to stdout."""
import argparse
from collections import defaultdict
from graphlib import CycleError, TopologicalSorter
import json
import math
from pathlib import Path

COUPLED = 40
MAX_TASKS = 32


def components(files, test_edits, co_changes):
    """Group overlapping writes and highly coupled paths."""
    scopes = {path: {path, *test_edits.get(path, [])} for path in files}
    neighbors = defaultdict(set)
    for pair in co_changes:
        if pair["degree"] >= COUPLED:
            left, right = pair["a"], pair["b"]
            neighbors[left].add(right)
            neighbors[right].add(left)
    parent = {path: path for path in files}

    def root(path):
        while parent[path] != path:
            parent[path] = parent[parent[path]]
            path = parent[path]
        return path

    owners = {}
    for path in sorted(files):
        for written in sorted(scopes[path]):
            if written in owners:
                parent[root(path)] = root(owners[written])
            owners[written] = path
    for written, path in owners.items():
        for other in neighbors[written] & owners.keys():
            parent[root(path)] = root(owners[other])

    groups = defaultdict(list)
    for path in sorted(files):
        groups[root(path)].append(path)
    return sorted(groups.values())


def repo_path(path):
    if not isinstance(path, str) or not path or path != path.strip():
        raise ValueError("File paths must be nonempty strings without surrounding whitespace")
    if path.startswith("./"):
        path = path[2:]
    parts = path.split("/")
    if any(part in ("", ".", "..") for part in parts) or any(
        character in path for character in "\\:*?[]{}\r\n\0"
    ):
        raise ValueError(f"Expected a literal repository-relative path: {path!r}")
    return path


def scope_path(path):
    return path if "/" in path else "./" + path


def by_file(raw, files):
    result = {}
    for key, values in raw.items():
        path = repo_path(key)
        if path not in files or path in result or not isinstance(values, list):
            raise ValueError("File metadata must map each confirmed path to at most one list")
        result[path] = values
    return result


def dependencies(raw, files):
    result = {path: [] for path in files}
    for path, prerequisites in by_file(raw, files).items():
        result[path] = sorted({repo_path(item) for item in prerequisites})
        if set(result[path]) - files:
            raise ValueError(f"Unconfirmed prerequisite for {path}")
    TopologicalSorter(result).prepare()
    return result


def work_estimates(raw, files):
    """Three-point minutes per confirmed path, in the plan schema's `estimate` shape."""
    result = {}
    for key, value in raw.items():
        path = repo_path(key)
        if path not in files or path in result:
            raise ValueError("Estimates must map each confirmed path to at most one estimate")
        points = [value[name] for name in ("low", "mode", "high")]
        if any(type(point) not in (int, float) or not math.isfinite(point) for point in points) \
                or not 0 <= points[0] <= points[1] <= points[2]:
            raise ValueError(f"Expected 0 <= low <= mode <= high minutes for {path}")
        result[path] = dict(zip(("low", "mode", "high"), points))
    return result


def build_candidate(groups, tests, checks, prerequisites, estimates):
    owners = {path: f"t{i}" for i, group in enumerate(groups, 1) for path in group}
    tasks = []
    graph = {}
    for number, group in enumerate(groups, 1):
        key = f"t{number}"
        writes = set(group).union(*(tests.get(path, []) for path in group))
        depends_on = {
            owners[before]
            for path in group
            for before in prerequisites[path]
            if owners[before] != key
        }
        graph[key] = sorted(depends_on)
        task = {
            "key": key,
            "writeScope": [scope_path(path) for path in sorted(writes)],
            "dependsOnKeys": graph[key],
            "suggestedChecks": sorted({check for path in group for check in checks.get(path, [])}),
        }
        # A partial sum would understate the group, so leave it to Thrust's calibrated priors.
        if all(path in estimates for path in group):
            task["estimate"] = {
                name: sum(estimates[path][name] for path in group) for name in ("low", "mode", "high")
            }
        tasks.append(task)
    TopologicalSorter(graph).prepare()
    return tasks


def draft(data):
    paths = data["confirmedFiles"]
    if not isinstance(paths, list) or not paths:
        raise ValueError("confirmedFiles must be a nonempty list")
    files = {repo_path(path) for path in paths}
    tests = {
        path: sorted({repo_path(test) for test in edits})
        for path, edits in by_file(data.get("testEdits", {}), files).items()
    }
    checks = by_file(data.get("checks", {}), files)
    if any(not isinstance(check, str) or not check.strip()
           for values in checks.values() for check in values):
        raise ValueError("Checks must be nonblank strings")
    prerequisites = dependencies(data.get("dependsOn", {}), files)
    estimates = work_estimates(data.get("estimates", {}), files)
    pairs = [
        {"a": repo_path(pair["a"]), "b": repo_path(pair["b"]), "degree": pair["degree"]}
        for pair in data.get("coChanges", [])
    ]
    if any(type(pair["degree"]) is not int or not 0 <= pair["degree"] <= 100 for pair in pairs):
        raise ValueError("Co-change degrees must be integers from 0 to 100")
    groups = components(files, tests, pairs)
    result = {
        "singleTask": build_candidate([sorted(files)], tests, checks, prerequisites, estimates),
        "parallelCandidate": None,
        "parallelNote": "Only one independent file group was found.",
        "needsAgentReview": ["file coverage", "task intent", "acceptance criteria",
                             "dependencies and interface changes", "estimated runtime and token cost"],
    }
    if len(groups) > MAX_TASKS:
        result["parallelNote"] = "Grouping exceeded the 32-task benchmark schema limit."
    elif len(groups) > 1:
        try:
            result["parallelCandidate"] = build_candidate(groups, tests, checks, prerequisites, estimates)
            result["parallelNote"] = "Compare this candidate with the single task using Thrust."
        except CycleError:
            result["parallelNote"] = (
                "Grouping made a dependency cycle. Use the single-task candidate or review the scopes."
            )
    return result


def preview_plan(tasks, request):
    """Fill the plan shape for scoring. The agent supplies behavioral criteria."""
    planned = []
    for task in tasks:
        task = task.copy()
        checks = task.pop("suggestedChecks")
        task.update(
            title=(f"Update {task['writeScope'][0]}"
                   + (" and related files" if len(task["writeScope"]) > 1 else ""))[:200],
            acceptance=request[:2000],
            workflowId="default",
            criteria=[
                {"id": f"C{i}", "text": f"Verify the requested behavior ({check})."[:500],
                 "test": check}
                for i, check in enumerate(checks[:4], 1)
            ] or [{"id": "C1", "text": "Review the requested behavior and affected paths.",
                   "test": None, "manual": True}],
        )
        planned.append(task)
    return {"request": request[:2000], "tasks": planned}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("evidence", type=Path, help="JSON with confirmedFiles and optional evidence")
    parser.add_argument("--facts", type=Path, help="use co-change evidence from plan score --export-facts")
    parser.add_argument("--plan", choices=("single", "parallel"),
                        help="emit a preview plan for this candidate; requires request in the evidence")
    args = parser.parse_args()

    try:
        data = json.loads(args.evidence.read_text(encoding="utf-8-sig"))
        if args.facts:
            facts = json.loads(args.facts.read_text(encoding="utf-8-sig"))
            data["coChanges"] = [*facts.get("churn", {}).get("pairs", []), *data.get("coChanges", [])]
        result = draft(data)
        if args.plan:
            tasks = result["singleTask" if args.plan == "single" else "parallelCandidate"]
            if tasks is None:
                raise ValueError(result["parallelNote"])
            request = data["request"].strip()
            if not request:
                raise ValueError("request must be nonblank")
            result = preview_plan(tasks, request)
        print(json.dumps(result, indent=2))
    except (KeyError, OSError, TypeError, ValueError, AttributeError, CycleError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
